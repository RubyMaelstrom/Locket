//! Colour bitmap glyphs from the `CBLC` (locations) and `CBDT` (data)
//! tables, as used by Noto Color Emoji. Only PNG payloads (image formats
//! 17, 18 and 19) are supported; decoding them is up to the caller.

use crate::ColorBitmap;
use crate::reader::{i8_at, u8_at, u16_at, u32_at};

/// Size of a BitmapSize record in `CBLC`.
const BITMAP_SIZE_LEN: usize = 48;

/// Finds the PNG for `gid` in the strike that best fits `ppem`: the smallest
/// strike at least that large, else the largest one available.
pub(crate) fn lookup<'a>(
    cblc: &[u8],
    cbdt: &'a [u8],
    gid: u16,
    ppem: u16,
) -> Option<ColorBitmap<'a>> {
    let sizes = u32_at(cblc, 4)? as usize;
    let mut best: Option<((bool, i32), usize)> = None;
    for i in 0..sizes.min(256) {
        let rec = 8 + BITMAP_SIZE_LEN * i;
        let (Some(start), Some(end), Some(strike_ppem)) = (
            u16_at(cblc, rec + 40),
            u16_at(cblc, rec + 42),
            u8_at(cblc, rec + 45),
        ) else {
            break;
        };
        if gid < start || gid > end {
            continue;
        }
        let p = strike_ppem as i32;
        // Sort key: strikes that are large enough come first (smallest of
        // them), then the rest from largest down.
        let key = if p >= ppem as i32 {
            (false, p)
        } else {
            (true, -p)
        };
        if best.is_none_or(|(k, _)| key < k) {
            best = Some((key, rec));
        }
    }
    let (_, rec) = best?;
    let strike_ppem = u8_at(cblc, rec + 45)? as u16;
    let array = u32_at(cblc, rec)? as usize;
    let subtables = u32_at(cblc, rec + 8)? as usize;
    for j in 0..subtables.min(4096) {
        let entry = array + 8 * j;
        let first = u16_at(cblc, entry)?;
        let last = u16_at(cblc, entry + 2)?;
        if gid < first || gid > last {
            continue;
        }
        let st = array + u32_at(cblc, entry + 4)? as usize;
        return glyph_in_subtable(cblc, cbdt, st, first, gid, strike_ppem);
    }
    None
}

fn glyph_in_subtable<'a>(
    cblc: &[u8],
    cbdt: &'a [u8],
    st: usize,
    first: u16,
    gid: u16,
    ppem: u16,
) -> Option<ColorBitmap<'a>> {
    let index_format = u16_at(cblc, st)?;
    let image_format = u16_at(cblc, st + 2)?;
    let image_data = u32_at(cblc, st + 4)? as usize;
    let k = (gid - first) as usize;
    // (offset into CBDT, length, position of shared big metrics in CBLC)
    let (off, len, shared_metrics) = match index_format {
        1 => {
            let a = u32_at(cblc, st + 8 + 4 * k)? as usize;
            let b = u32_at(cblc, st + 8 + 4 * (k + 1))? as usize;
            (image_data + a, b.checked_sub(a)?, None)
        }
        2 => {
            let size = u32_at(cblc, st + 8)? as usize;
            (image_data + size.checked_mul(k)?, size, Some(st + 12))
        }
        3 => {
            let a = u16_at(cblc, st + 8 + 2 * k)? as usize;
            let b = u16_at(cblc, st + 8 + 2 * (k + 1))? as usize;
            (image_data + a, b.checked_sub(a)?, None)
        }
        4 => {
            let n = u32_at(cblc, st + 8)? as usize;
            let (mut lo, mut hi) = (0usize, n);
            let mut found = None;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = u16_at(cblc, st + 12 + 4 * mid)?;
                if g < gid {
                    lo = mid + 1;
                } else if g > gid {
                    hi = mid;
                } else {
                    found = Some(mid);
                    break;
                }
            }
            let i = found?;
            let a = u16_at(cblc, st + 12 + 4 * i + 2)? as usize;
            let b = u16_at(cblc, st + 12 + 4 * (i + 1) + 2)? as usize;
            (image_data + a, b.checked_sub(a)?, None)
        }
        5 => {
            let size = u32_at(cblc, st + 8)? as usize;
            let n = u32_at(cblc, st + 20)? as usize;
            let (mut lo, mut hi) = (0usize, n);
            let mut found = None;
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = u16_at(cblc, st + 24 + 2 * mid)?;
                if g < gid {
                    lo = mid + 1;
                } else if g > gid {
                    hi = mid;
                } else {
                    found = Some(mid);
                    break;
                }
            }
            (image_data + size.checked_mul(found?)?, size, Some(st + 12))
        }
        _ => return None,
    };
    let data = cbdt.get(off..off.checked_add(len)?)?;
    // Small metrics: height, width, bearingX, bearingY, advance.
    // Big metrics: height, width, horiBearingX, horiBearingY, horiAdvance, (vertical…).
    let (height, width, bx, by, advance, png_at) = match image_format {
        17 => (
            u8_at(data, 0)?,
            u8_at(data, 1)?,
            i8_at(data, 2)?,
            i8_at(data, 3)?,
            u8_at(data, 4)?,
            5,
        ),
        18 => (
            u8_at(data, 0)?,
            u8_at(data, 1)?,
            i8_at(data, 2)?,
            i8_at(data, 3)?,
            u8_at(data, 4)?,
            8,
        ),
        19 => {
            let m = shared_metrics?;
            (
                u8_at(cblc, m)?,
                u8_at(cblc, m + 1)?,
                i8_at(cblc, m + 2)?,
                i8_at(cblc, m + 3)?,
                u8_at(cblc, m + 4)?,
                0,
            )
        }
        _ => return None,
    };
    let png_len = u32_at(data, png_at)? as usize;
    let png = data.get(png_at + 4..(png_at + 4).checked_add(png_len)?)?;
    Some(ColorBitmap {
        png,
        width: width as u16,
        height: height as u16,
        bearing_x: bx as i16,
        bearing_y: by as i16,
        advance: advance as u16,
        ppem,
    })
}
