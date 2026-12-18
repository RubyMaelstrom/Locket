//! PNG and GIF codecs and RGBA resampling, adapted from RubyFile.

use std::fmt;

pub mod gif;
pub mod png;
pub mod resize;
pub mod zlib;

pub use resize::{resize, resize_to_fit};

/// The largest image, in pixels, that any decoder will allocate (2^28).
pub const MAX_PIXELS: u64 = 1 << 28;

/// Straight (non-premultiplied) RGBA8 pixels, row-major, `width * height * 4` bytes.
#[derive(Clone, PartialEq, Eq)]
pub struct RgbaImage {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl RgbaImage {
    /// A fully transparent image.
    pub fn new(width: u32, height: u32) -> Result<RgbaImage, ImageError> {
        let n = pixel_count(width, height)?;
        Ok(RgbaImage {
            width,
            height,
            pixels: vec![0; n * 4],
        })
    }

    /// Wraps an existing pixel buffer, checking its length against the dimensions.
    pub fn from_pixels(width: u32, height: u32, pixels: Vec<u8>) -> Result<RgbaImage, ImageError> {
        if pixels.len() as u64 != u64::from(width) * u64::from(height) * 4 {
            return Err(ImageError::Invalid(
                "pixel buffer does not match the dimensions",
            ));
        }
        Ok(RgbaImage {
            width,
            height,
            pixels,
        })
    }

    /// True when no pixel is even slightly transparent.
    pub fn is_opaque(&self) -> bool {
        self.pixels.as_chunks::<4>().0.iter().all(|p| p[3] == 255)
    }
}

impl fmt::Debug for RgbaImage {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "RgbaImage({}x{})", self.width, self.height)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ImageError {
    /// The data ends before the image does.
    Truncated,
    /// The data violates the format.
    Invalid(&'static str),
    /// Valid, but uses a feature (or format) this crate does not decode.
    Unsupported(&'static str),
    /// The image exceeds [`MAX_PIXELS`] or another safety limit.
    TooLarge,
}

impl fmt::Display for ImageError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            ImageError::Truncated => f.write_str("image data is truncated"),
            ImageError::Invalid(why) => write!(f, "invalid image: {why}"),
            ImageError::Unsupported(what) => write!(f, "unsupported image: {what}"),
            ImageError::TooLarge => f.write_str("image is too large"),
        }
    }
}

impl std::error::Error for ImageError {}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Format {
    Png,
    Gif,
}

/// What can be learned from an image's header without decoding pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ImageInfo {
    /// Stored dimensions; for JPEG these come before any EXIF rotation.
    pub width: u32,
    pub height: u32,
    pub format: Format,
    pub frame_count: Option<u32>,
    pub has_alpha: bool,
}

/// Rotates/mirrors an image so an EXIF `orientation` (1–8) displays upright.
/// Unknown orientations leave the image untouched.
pub fn apply_orientation(img: RgbaImage, orientation: u8) -> RgbaImage {
    let (w, h) = (img.width as usize, img.height as usize);
    if !(2..=8).contains(&orientation) || img.pixels.len() != w * h * 4 {
        return img;
    }
    let (ow, oh) = if orientation >= 5 { (h, w) } else { (w, h) };
    let src = &img.pixels;
    let mut out = vec![0u8; src.len()];
    // Tiles keep the transposing orientations cache-friendly.
    const TILE: usize = 32;
    for ty in (0..oh).step_by(TILE) {
        for tx in (0..ow).step_by(TILE) {
            for y in ty..(ty + TILE).min(oh) {
                for x in tx..(tx + TILE).min(ow) {
                    let (sx, sy) = match orientation {
                        2 => (w - 1 - x, y),
                        3 => (w - 1 - x, h - 1 - y),
                        4 => (x, h - 1 - y),
                        5 => (y, x),
                        6 => (y, h - 1 - x),
                        7 => (w - 1 - y, h - 1 - x),
                        _ => (w - 1 - y, x),
                    };
                    let s = (sy * w + sx) * 4;
                    let d = (y * ow + x) * 4;
                    out[d..d + 4].copy_from_slice(&src[s..s + 4]);
                }
            }
        }
    }
    RgbaImage {
        width: ow as u32,
        height: oh as u32,
        pixels: out,
    }
}

/// Checks dimensions and returns the pixel count.
pub(crate) fn pixel_count(width: u32, height: u32) -> Result<usize, ImageError> {
    if width == 0 || height == 0 {
        return Err(ImageError::Invalid("zero image dimension"));
    }
    let n = u64::from(width) * u64::from(height);
    if n > MAX_PIXELS {
        return Err(ImageError::TooLarge);
    }
    Ok(n as usize)
}

pub(crate) fn be16(d: &[u8], i: usize) -> Option<u16> {
    Some(u16::from_be_bytes(
        d.get(i..i.checked_add(2)?)?.try_into().ok()?,
    ))
}

pub(crate) fn be32(d: &[u8], i: usize) -> Option<u32> {
    Some(u32::from_be_bytes(
        d.get(i..i.checked_add(4)?)?.try_into().ok()?,
    ))
}
