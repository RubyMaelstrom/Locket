//! Baseline and progressive JPEG decoding with EXIF support.
//!
//! A self-contained decoder for the JPEG files people actually have: baseline and
//! extended sequential Huffman JPEGs, progressive JPEGs (spectral selection and
//! successive approximation), any integral chroma subsampling, and grayscale, YCbCr,
//! RGB, CMYK and YCCK color. Decoding can be scaled by 1/2, 1/4 or 1/8 in the DCT
//! domain, which makes thumbnails of large photos cheap, and the EXIF orientation can
//! be applied to the result.
//!
//! The arithmetic follows libjpeg-turbo's defaults (accurate integer IDCT, "fancy"
//! triangle-filter chroma upsampling, the same YCbCr tables, chroma scaled by IDCT
//! rather than upsampling when decoding at reduced size), so pixels match what other
//! viewers show.
//!
//! Damaged files decode as far as possible: whatever follows a truncation point stays
//! mid-gray in sequential files or keeps the quality of the scans received so far in
//! progressive ones, and restart markers resynchronize decoding after corrupt data.

#![forbid(unsafe_code)]

mod color;
mod decoder;
mod entropy;
mod exif;
mod huffman;
mod idct;
mod orient;

pub use exif::orientation;

use std::fmt;

/// A decoded image: 8-bit RGBA, row-major, with alpha always 255.
#[derive(Clone, PartialEq, Eq)]
pub struct Image {
    pub width: u32,
    pub height: u32,
    pub pixels: Vec<u8>,
}

impl fmt::Debug for Image {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Image")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("pixels", &format_args!("[{} bytes]", self.pixels.len()))
            .finish()
    }
}

/// Header information, available without decoding any pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Info {
    /// Width as stored in the file, before EXIF orientation is applied.
    pub width: u32,
    /// Height as stored in the file, before EXIF orientation is applied.
    pub height: u32,
    /// Number of color components: 1 (gray), 3 (YCbCr or RGB) or 4 (CMYK or YCCK).
    pub components: u8,
    pub progressive: bool,
    /// EXIF orientation, 1..=8; 1 (upright) when absent or invalid.
    pub orientation: u8,
}

/// Commonly displayed EXIF metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Exif {
    /// Orientation tag, 1..=8.
    pub orientation: Option<u8>,
    /// Camera manufacturer.
    pub make: Option<String>,
    /// Camera model.
    pub model: Option<String>,
    /// When the photo was taken, as written by the camera ("YYYY:MM:DD HH:MM:SS").
    /// Falls back to the file's DateTime tag when DateTimeOriginal is missing.
    pub date_time_original: Option<String>,
    /// Exposure time in seconds, as a fraction.
    pub exposure_time: Option<(u32, u32)>,
    /// Aperture f-number, as a fraction.
    pub f_number: Option<(u32, u32)>,
    pub iso: Option<u32>,
    /// Focal length in millimetres, as a fraction.
    pub focal_length: Option<(u32, u32)>,
    pub lens_model: Option<String>,
    /// Latitude and longitude in decimal degrees (south and west are negative).
    pub gps: Option<(f64, f64)>,
}

/// Why a JPEG could not be decoded.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Error {
    /// Caller superseded a decode between scans.
    Cancelled,
    /// The data ends before any image data.
    Truncated,
    /// The data is not a well-formed JPEG.
    Invalid(&'static str),
    /// A valid JPEG using a feature this decoder does not implement.
    Unsupported(&'static str),
    /// The image is too large to decode.
    TooLarge,
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Error::Cancelled => f.write_str("JPEG request superseded"),
            Error::Truncated => f.write_str("JPEG data is truncated"),
            Error::Invalid(why) => write!(f, "invalid JPEG: {why}"),
            Error::Unsupported(what) => write!(f, "unsupported JPEG: {what}"),
            Error::TooLarge => f.write_str("JPEG image is too large"),
        }
    }
}

impl std::error::Error for Error {}

/// Decoding options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Options {
    /// Output scale denominator: 1, 2, 4 or 8. Other values round down to one of these.
    pub scale_denom: u8,
    /// Rotate/flip the result according to the EXIF orientation tag.
    pub apply_orientation: bool,
}

impl Default for Options {
    fn default() -> Self {
        Options {
            scale_denom: 1,
            apply_orientation: true,
        }
    }
}

/// Reads the image dimensions, component count, progressiveness and EXIF orientation
/// without decoding any pixels. The dimensions are as stored, before orientation.
pub fn info(data: &[u8]) -> Result<Info, Error> {
    decoder::read_info(data)
}

/// Extracts EXIF metadata, if the file has any.
pub fn exif(data: &[u8]) -> Option<Exif> {
    exif::parse(decoder::find_exif(data)?)
}

/// Decodes a JPEG into RGBA.
///
/// With `scale_denom > 1` the output is `ceil(width / denom)` by `ceil(height / denom)`
/// (before orientation), produced directly by reduced-size inverse DCTs.
pub fn decode(data: &[u8], opts: &Options) -> Result<Image, Error> {
    decode_streaming(data, opts, None, &|| false)
}

/// As decode, with optional early upright pixels and a cancellation point
/// before every scan and the final colour conversion.
pub fn decode_streaming(
    data: &[u8],
    opts: &Options,
    preview: Option<&mut dyn FnMut(Image)>,
    cancelled: &dyn Fn() -> bool,
) -> Result<Image, Error> {
    let denom = match opts.scale_denom {
        0 | 1 => 1,
        2 | 3 => 2,
        4..=7 => 4,
        _ => 8,
    };
    let (image, orientation) = decoder::decode(data, denom, preview, cancelled)?;
    Ok(if opts.apply_orientation {
        orient::apply(image, orientation)
    } else {
        image
    })
}

/// Decodes at the smallest DCT scale whose output (after EXIF orientation) is still at
/// least `target_w` by `target_h`, applying the orientation. Images smaller than the
/// target are decoded at full size.
pub fn decode_for_size(data: &[u8], target_w: u32, target_h: u32) -> Result<Image, Error> {
    let info = info(data)?;
    let (w, h) = if info.orientation >= 5 {
        (info.height, info.width)
    } else {
        (info.width, info.height)
    };
    let mut denom = 8u32;
    while denom > 1 && (w.div_ceil(denom) < target_w || h.div_ceil(denom) < target_h) {
        denom /= 2;
    }
    decode(
        data,
        &Options {
            scale_denom: denom as u8,
            apply_orientation: true,
        },
    )
}

/// Borrow the optional JPEG thumbnail in EXIF IFD1.
pub fn preview(data: &[u8]) -> Option<&[u8]> {
    exif::preview(decoder::find_exif(data)?)
}
