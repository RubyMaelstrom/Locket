//! Image I/O and all expensive resampling take place on decode workers.
use crate::{
    geometry::Size,
    pixels::{Ink, Raster, accent},
    video, webp,
};
use rf_image::RgbaImage;
use std::{
    fs::File,
    io::Read,
    os::unix::fs::OpenOptionsExt,
    path::Path,
    time::{Duration, Instant},
};

pub const THUMB: u32 = 448;
pub const FILE_LIMIT: usize = 96 << 20;
pub const MAX_SCRATCH: usize = 512 << 20;
pub const CANCELLED: &str = "Request superseded";

/// Only full-size posters carry a playback source. The tabletop and the disk
/// cache always hold a single still.
#[derive(Debug, Default)]
pub enum Motion {
    #[default]
    Still,
    Gif(Vec<u8>),
    Video(video::Info),
}

#[derive(Debug)]
pub struct Picture {
    pub original: Size,
    pub motion: Motion,
    pub identity: (u64, u64),
    pub raster: Raster,
    pub sides: Ink,
    pub bands: Ink,
}

impl Picture {
    pub fn new(img: &RgbaImage, original: Size) -> Self {
        Self {
            original,
            motion: Motion::Still,
            identity: (0, 0),
            raster: Raster::from_rgba(img),
            sides: accent(img, true),
            bands: accent(img, false),
        }
    }
    pub fn bytes(&self) -> usize {
        self.raster.data.len() * 4
            + match &self.motion {
                Motion::Gif(data) => data.capacity(),
                _ => 0,
            }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Timing {
    pub read: Duration,
    pub decode: Duration,
    pub scale: Duration,
    pub hit: Option<&'static str>,
}

#[derive(Copy, Clone)]
enum Format {
    Jpeg(bool),
    Png,
    Webp,
    Gif(bool),
}

pub fn open(path: &Path) -> Result<File, String> {
    // O_NONBLOCK prevents accidentally waiting on a named pipe.
    let file = File::options()
        .read(true)
        .custom_flags(0x800)
        .open(path)
        .map_err(|e| e.to_string())?;
    let metadata = file.metadata().map_err(|e| e.to_string())?;
    if !metadata.is_file() {
        return Err("Expected a regular file".into());
    }
    Ok(file)
}

pub struct Source {
    bytes: Vec<u8>,
    original: Size,
    stored: Size,
    orientation: u8,
    format: Format,
}

fn transpose(s: Size, o: u8) -> Size {
    if o >= 5 { Size::new(s.h, s.w) } else { s }
}

/// PNG chunks have a big-endian size and a CRC. RIFF chunks have a
/// little-endian size and even alignment. Both may carry the same TIFF IFD.
fn orientation(bytes: &[u8], png: bool) -> u8 {
    let mut at = if png { 8 } else { 12 };
    while let Some(header) = bytes.get(at..at + 8) {
        let len = if png {
            u32::from_be_bytes(header[..4].try_into().unwrap())
        } else {
            u32::from_le_bytes(header[4..].try_into().unwrap())
        } as usize;
        let Some(data) = bytes.get(at + 8..at + 8 + len) else {
            break;
        };
        if (png && &header[4..] == b"eXIf") || (!png && &header[..4] == b"EXIF") {
            let tiff = data.strip_prefix(b"Exif\0\0").unwrap_or(data);
            return rf_jpeg::orientation(tiff).unwrap_or(1);
        }
        at += 8 + len + if png { 4 } else { len & 1 };
    }
    1
}

fn error(e: impl std::fmt::Display) -> String {
    e.to_string()
}

impl Source {
    pub fn read(file: File) -> Result<Self, String> {
        let len = file.metadata().map_err(error)?.len();
        if len > FILE_LIMIT as u64 {
            return Err("File exceeds the 96 MiB input limit".into());
        }
        let mut bytes = Vec::with_capacity(len as usize);
        file.take(FILE_LIMIT as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(error)?;
        if bytes.len() > FILE_LIMIT {
            return Err("File grew beyond the input limit".into());
        }
        Self::parse(bytes)
    }

    fn parse(bytes: Vec<u8>) -> Result<Self, String> {
        let (format, stored, o) = if bytes.starts_with(b"\xff\xd8") {
            let info = rf_jpeg::info(&bytes).map_err(error)?;
            (
                Format::Jpeg(info.progressive),
                Size::new(info.width, info.height),
                info.orientation,
            )
        } else if bytes.starts_with(&rf_image::png::SIGNATURE) {
            let hdr = rf_image::png::header(&bytes).map_err(error)?;
            (
                Format::Png,
                Size::new(hdr.width, hdr.height),
                orientation(&bytes, true),
            )
        } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
            let info = rf_image::gif::info(&bytes).map_err(error)?;
            (
                Format::Gif(info.frame_count > Some(1)),
                Size::new(info.width, info.height),
                1,
            )
        } else if bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(b"WEBP") {
            (
                Format::Webp,
                webp::size(&bytes)?,
                orientation(&bytes, false),
            )
        } else {
            return Err("Expected a JPEG, PNG, GIF, WebP or supported video".into());
        };
        if stored.w.max(stored.h) > 131072 || stored.pixels() > 1 << 27 {
            return Err("Image exceeds the dimension limit".into());
        }
        Ok(Self {
            bytes,
            format,
            stored,
            original: transpose(stored, o),
            orientation: o,
        })
    }

    fn target(&self, view: Option<Size>) -> Size {
        match view {
            Some(view) => view.fit(self.original).size(),
            None if self.original.w.max(self.original.h) <= THUMB => self.original,
            None => Size::new(THUMB, THUMB).fit(self.original).size(),
        }
    }
    fn denominator(&self, target: Size) -> u32 {
        [8, 4, 2]
            .into_iter()
            .find(|&k| {
                self.original.w.div_ceil(k) >= target.w && self.original.h.div_ceil(k) >= target.h
            })
            .unwrap_or(1)
    }

    /// A conservative working-set reservation, separate from file, display
    /// and LRU budgets. Progressive scans retain DCT coefficients even at
    /// reduced scales. PNG may inflate to 16-bit RGBA before expansion.
    pub fn scratch(&self, view: Option<Size>) -> Result<usize, String> {
        let target = self.target(view);
        let source = self.stored.pixels();
        let out = target.pixels();
        let work = match self.format {
            Format::Jpeg(progressive) => {
                let k = self.denominator(target);
                let plane = self.stored.w.div_ceil(k) as usize * self.stored.h.div_ceil(k) as usize;
                (if progressive { source * 8 } else { 0 }) + plane * 8
            }
            Format::Png => source * 13 + self.bytes.len(),
            Format::Webp => source * 10,
            Format::Gif(_) => source * 10 + self.bytes.len() * 2,
        };
        let need =
            work.max(out * 8) + self.original.w.max(self.original.h) as usize * 96 + (2 << 20);
        if need > MAX_SCRATCH {
            Err("Image exceeds the 512 MiB decode budget".into())
        } else {
            Ok(need)
        }
    }

    pub fn embedded(&self) -> Option<Picture> {
        if !matches!(self.format, Format::Jpeg(_)) {
            return None;
        }
        let bytes = rf_jpeg::preview(&self.bytes)?;
        let info = rf_jpeg::info(bytes).ok()?;
        if info.width.max(info.height) > 1024 {
            return None;
        }
        let image = rf_jpeg::decode(
            bytes,
            &rf_jpeg::Options {
                scale_denom: 1,
                apply_orientation: false,
            },
        )
        .ok()?;
        let raw = RgbaImage {
            width: image.width,
            height: image.height,
            pixels: image.pixels,
        };
        let upright = rf_image::apply_orientation(raw, self.orientation);
        // Some cameras store a cropped thumbnail or an unrelated cover.
        let ratio = (upright.width as f64 * self.original.h as f64)
            / (upright.height as f64 * self.original.w as f64);
        (0.98..1.02)
            .contains(&ratio)
            .then(|| Picture::new(&upright, self.original))
    }

    pub fn decode(
        self,
        view: Option<Size>,
        timing: &mut Timing,
        mut preview: Option<&mut dyn FnMut(Picture)>,
        stale: impl Fn() -> bool,
    ) -> Result<Picture, String> {
        let target = self.target(view);
        let start = Instant::now();
        let img = match self.format {
            Format::Jpeg(_) => {
                let opts = rf_jpeg::Options {
                    scale_denom: self.denominator(target) as u8,
                    apply_orientation: true,
                };
                let early = preview.is_some()
                    && self.original.pixels() >= 800_000
                    && target.pixels() >= 180_000;
                let mut send = |image: rf_jpeg::Image| {
                    if let Some(f) = preview.as_deref_mut() {
                        let raw = RgbaImage {
                            width: image.width,
                            height: image.height,
                            pixels: image.pixels,
                        };
                        f(Picture::new(&raw, self.original));
                    }
                };
                let img = rf_jpeg::decode_streaming(
                    &self.bytes,
                    &opts,
                    if early { Some(&mut send) } else { None },
                    &stale,
                )
                .map_err(|e| {
                    if e == rf_jpeg::Error::Cancelled {
                        CANCELLED.into()
                    } else {
                        error(e)
                    }
                })?;
                RgbaImage {
                    width: img.width,
                    height: img.height,
                    pixels: img.pixels,
                }
            }
            Format::Gif(_) => rf_image::gif::decode(&self.bytes).map_err(error)?,
            Format::Png => {
                let raw = rf_image::png::decode(&self.bytes).map_err(error)?;
                rf_image::apply_orientation(raw, self.orientation)
            }
            Format::Webp => {
                let cropped = transpose(target, self.orientation);
                let output = if cropped.w <= self.stored.w && cropped.h <= self.stored.h {
                    cropped
                } else {
                    self.stored
                };
                let raw = webp::decode(&self.bytes, self.stored, output)?;
                rf_image::apply_orientation(raw, self.orientation)
            }
        };
        timing.decode = start.elapsed();
        let animated = view.is_some() && matches!(self.format, Format::Gif(true));
        let gif = animated.then_some(self.bytes);
        if stale() {
            return Err(CANCELLED.into());
        }
        let start = Instant::now();
        let img = if target == Size::new(img.width, img.height) {
            img
        } else {
            rf_image::resize(&img, target.w, target.h)
        };
        let mut picture = Picture::new(&img, self.original);
        if let Some(bytes) = gif {
            picture.motion = Motion::Gif(bytes);
        }
        timing.scale = start.elapsed();
        Ok(picture)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn malformed_inputs() {
        for data in [
            b"broken" as &[u8],
            b"\xff\xd8",
            b"RIFF0000WEBP",
            &rf_image::png::SIGNATURE,
        ] {
            assert!(Source::parse(data.to_vec()).is_err());
        }
    }
    #[test]
    fn png_and_webp_exif() {
        let tiff = b"II*\0\x08\0\0\0\x01\0\x12\x01\x03\0\x01\0\0\0\x06\0\0\0\0\0\0\0";
        let webp = [
            b"RIFF0000WEBPEXIF" as &[u8],
            &(tiff.len() as u32).to_le_bytes(),
            tiff,
        ]
        .concat();
        assert_eq!(orientation(&webp, false), 6);
        let png = [
            &rf_image::png::SIGNATURE[..],
            &(tiff.len() as u32).to_be_bytes(),
            b"eXIf",
            tiff,
        ]
        .concat();
        assert_eq!(orientation(&png, true), 6);
        assert_eq!(orientation(&png[..19], true), 1);
        let mut bytes = rf_image::png::encode_rgba(&RgbaImage::new(3, 4).unwrap(), &[]);
        bytes.splice(33..33, png[8..].iter().copied().chain([0; 4]));
        let source = Source::parse(bytes).unwrap();
        let image = source
            .decode(None, &mut Timing::default(), None, || false)
            .unwrap();
        assert_eq!(image.original, Size::new(4, 3));
        assert_eq!(image.raster.size, image.original);
    }
}
