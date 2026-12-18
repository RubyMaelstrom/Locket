//! Chroma upsampling and color conversion to RGBA, matching libjpeg-turbo's defaults.

use crate::decoder::{Component, Frame};
use crate::{Error, Image};

/// The color space of the decoded components.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ColorSpace {
    Gray,
    YCbCr,
    Rgb,
    /// Adobe-style CMYK, stored inverted (0 = full ink).
    Cmyk,
    /// Adobe YCCK: inverted CMY encoded as YCbCr, plus K.
    Ycck,
}

/// How a component is brought up to output resolution.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Upsample {
    /// Already at output resolution.
    None,
    /// Horizontal 2x triangle filter.
    Fancy2x1,
    /// Vertical 2x triangle filter.
    Fancy1x2,
    /// 2x2 triangle filter.
    Fancy2x2,
    /// Plain sample replication by integral factors.
    Replicate { h: usize, v: usize },
}

impl Upsample {
    /// libjpeg-turbo's choice (jdsample.c): triangle filters for 2x factors unless the
    /// image is decoded at 1/8 scale, replication otherwise.
    fn choose(frame: &Frame, comp: &Component) -> Upsample {
        let h = frame.hmax * frame.min_size / (comp.h * comp.bs);
        let v = frame.vmax * frame.min_size / (comp.v * comp.bs);
        let fancy = frame.min_size > 1;
        match (h, v) {
            (1, 1) => Upsample::None,
            (2, 1) if fancy && comp.dw > 2 => Upsample::Fancy2x1,
            (1, 2) if fancy => Upsample::Fancy1x2,
            (2, 2) if fancy && comp.dw > 2 => Upsample::Fancy2x2,
            _ => Upsample::Replicate { h, v },
        }
    }
}

/// Produces output row `y` of a component (at least `width` samples) in `buf`, or
/// borrows it straight from the plane when no upsampling is needed.
fn component_row<'b>(
    comp: &'b Component,
    up: Upsample,
    y: usize,
    width: usize,
    scratch: &'b mut Scratch,
) -> &'b [u8] {
    let Scratch { out: buf, sums } = scratch;
    let stride = comp.stride();
    let row = |r: usize| &comp.plane[r * stride..r * stride + comp.dw];
    // The neighbouring input row for vertical triangle filtering: above for even output
    // rows, below for odd ones, replicating the edge rows.
    let neighbours = |y: usize| {
        let near = y / 2;
        let far = if y.is_multiple_of(2) {
            near.saturating_sub(1)
        } else {
            (near + 1).min(comp.dh - 1)
        };
        (row(near), row(far))
    };
    match up {
        Upsample::None => &comp.plane[y * stride..y * stride + width],
        Upsample::Fancy2x1 => {
            fancy_h2(row(y), buf);
            &buf[..width]
        }
        Upsample::Fancy1x2 => {
            let (near, far) = neighbours(y);
            let bias = if y.is_multiple_of(2) { 1 } else { 2 };
            for ((o, &n), &f) in buf.iter_mut().zip(near).zip(far) {
                *o = ((n as u16 * 3 + f as u16 + bias) >> 2) as u8;
            }
            &buf[..width]
        }
        Upsample::Fancy2x2 => {
            let (near, far) = neighbours(y);
            fancy_h2v2(near, far, sums, buf);
            &buf[..width]
        }
        Upsample::Replicate { h, v } => {
            let input = row(y / v);
            for (chunk, &s) in buf[..width].chunks_mut(h).zip(input) {
                chunk.fill(s);
            }
            &buf[..width]
        }
    }
}

/// Per-component working memory for producing upsampled rows.
struct Scratch {
    out: Vec<u8>,
    sums: Vec<u16>,
}

/// Horizontal triangle filter: each output sample is 3/4 of the nearer input sample
/// plus 1/4 of the further one, with libjpeg's alternating rounding. `input.len() > 2`.
fn fancy_h2(input: &[u8], out: &mut [u8]) {
    let n = input.len();
    out[0] = input[0];
    out[1] = ((input[0] as u16 * 3 + input[1] as u16 + 2) >> 2) as u8;
    for (w, o) in input.windows(3).zip(out[2..].as_chunks_mut::<2>().0) {
        let v = w[1] as u16 * 3;
        o[0] = ((v + w[0] as u16 + 1) >> 2) as u8;
        o[1] = ((v + w[2] as u16 + 2) >> 2) as u8;
    }
    out[2 * n - 2] = ((input[n - 1] as u16 * 3 + input[n - 2] as u16 + 1) >> 2) as u8;
    out[2 * n - 1] = input[n - 1];
}

/// 2x2 triangle filter (9/16, 3/16, 3/16, 1/16 weights) from the nearer and further
/// input rows. `near.len() > 2`.
fn fancy_h2v2(near: &[u8], far: &[u8], sums: &mut Vec<u16>, out: &mut [u8]) {
    let n = near.len();
    sums.clear();
    sums.extend(near.iter().zip(far).map(|(&a, &b)| a as u16 * 3 + b as u16));
    out[0] = ((sums[0] * 4 + 8) >> 4) as u8;
    out[1] = ((sums[0] * 3 + sums[1] + 7) >> 4) as u8;
    for (w, o) in sums.windows(3).zip(out[2..].as_chunks_mut::<2>().0) {
        let v = w[1] * 3;
        o[0] = ((v + w[0] + 8) >> 4) as u8;
        o[1] = ((v + w[2] + 7) >> 4) as u8;
    }
    out[2 * n - 2] = ((sums[n - 1] * 3 + sums[n - 2] + 8) >> 4) as u8;
    out[2 * n - 1] = ((sums[n - 1] * 4 + 7) >> 4) as u8;
}

// YCbCr → RGB in 16-bit fixed point, exactly as libjpeg's jdcolor.c tables compute
// it: R = Y + round(1.402 Cr'), G = Y + ((-0.34414 Cb' - 0.71414 Cr' + 1/2) >> 16),
// B = Y + round(1.772 Cb'), with Cb' = Cb - 128 and Cr' = Cr - 128. Arithmetic
// instead of table lookups lets the loops below vectorize.
const FIX_1_40200: i32 = 91881;
const FIX_1_77200: i32 = 116130;
const FIX_0_71414: i32 = 46802;
const FIX_0_34414: i32 = 22554;
const ONE_HALF: i32 = 1 << 15;

#[inline(always)]
fn clamp(v: i32) -> u8 {
    v.clamp(0, 255) as u8
}

#[inline(always)]
fn ycc_to_rgb(y: u8, cb: u8, cr: u8) -> [u8; 3] {
    let y = y as i32;
    let (cb, cr) = (cb as i32 - 128, cr as i32 - 128);
    [
        clamp(y + ((FIX_1_40200 * cr + ONE_HALF) >> 16)),
        clamp(y + ((-FIX_0_34414 * cb - FIX_0_71414 * cr + ONE_HALF) >> 16)),
        clamp(y + ((FIX_1_77200 * cb + ONE_HALF) >> 16)),
    ]
}

/// `a * b / 255`, rounded.
#[inline(always)]
fn mul255(a: u8, b: u8) -> u8 {
    let p = a as u32 * b as u32 + 128;
    ((p + (p >> 8)) >> 8) as u8
}

fn convert_row(cs: ColorSpace, rows: &[&[u8]], out: &mut [u8]) {
    let px = out.as_chunks_mut::<4>().0;
    let n = px.len();
    // Equal-length slices let the compiler drop bounds checks and vectorize.
    let row = |i: usize| &rows[i][..n];
    match cs {
        ColorSpace::Gray => {
            let g = row(0);
            for i in 0..n {
                px[i] = [g[i], g[i], g[i], 255];
            }
        }
        ColorSpace::YCbCr => {
            let (y, cb, cr) = (row(0), row(1), row(2));
            for i in 0..n {
                let [r, g, b] = ycc_to_rgb(y[i], cb[i], cr[i]);
                px[i] = [r, g, b, 255];
            }
        }
        ColorSpace::Rgb => {
            let (r, g, b) = (row(0), row(1), row(2));
            for i in 0..n {
                px[i] = [r[i], g[i], b[i], 255];
            }
        }
        ColorSpace::Cmyk => {
            let (c, m, y, k) = (row(0), row(1), row(2), row(3));
            for i in 0..n {
                px[i] = [
                    mul255(c[i], k[i]),
                    mul255(m[i], k[i]),
                    mul255(y[i], k[i]),
                    255,
                ];
            }
        }
        ColorSpace::Ycck => {
            let (y, cb, cr, k) = (row(0), row(1), row(2), row(3));
            for i in 0..n {
                // YCbCr decodes to the complement of the inverted CMY values.
                let [r, g, b] = ycc_to_rgb(y[i], cb[i], cr[i]);
                px[i] = [
                    mul255(255 - r, k[i]),
                    mul255(255 - g, k[i]),
                    mul255(255 - b, k[i]),
                    255,
                ];
            }
        }
    }
}

/// Upsamples and color-converts the decoded planes into the final image.
pub(crate) fn assemble(frame: &Frame, cs: ColorSpace) -> Result<Image, Error> {
    let (w, h) = (frame.out_w, frame.out_h);
    let mut pixels = crate::decoder::alloc(w * h * 4, 0u8)?;
    let ups: Vec<Upsample> = frame
        .comps
        .iter()
        .map(|c| Upsample::choose(frame, c))
        .collect();
    let mut scratch: Vec<Scratch> = frame
        .comps
        .iter()
        .map(|c| Scratch {
            out: vec![0u8; (c.dw * 2).max(w) + 8],
            sums: Vec::with_capacity(c.dw),
        })
        .collect();

    for (y, out) in pixels.chunks_exact_mut(w * 4).enumerate() {
        let mut rows: [&[u8]; 4] = [&[]; 4];
        for (i, ((comp, &up), s)) in frame
            .comps
            .iter()
            .zip(&ups)
            .zip(scratch.iter_mut())
            .enumerate()
        {
            rows[i] = component_row(comp, up, y, w, s);
        }
        convert_row(cs, &rows[..frame.comps.len()], out);
    }
    Ok(Image {
        width: w as u32,
        height: h as u32,
        pixels,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ycc_tables_match_libjpeg_spot_values() {
        // Neutral chroma leaves luma untouched.
        assert_eq!(ycc_to_rgb(100, 128, 128), [100, 100, 100]);
        // Saturated values clamp.
        assert_eq!(ycc_to_rgb(255, 255, 255)[0], 255);
        assert_eq!(ycc_to_rgb(0, 0, 0)[2], 0);
        // Pure red as encoded by libjpeg: Y=76, Cb=85, Cr=255.
        let [r, g, b] = ycc_to_rgb(76, 85, 255);
        assert!(r >= 253 && g <= 2 && b <= 2, "{r} {g} {b}");
    }

    #[test]
    fn mul255_rounds() {
        for a in 0..=255u8 {
            for b in [0u8, 1, 127, 128, 254, 255] {
                let exact = (a as f64 * b as f64 / 255.0).round() as u8;
                assert_eq!(mul255(a, b), exact, "{a} {b}");
            }
        }
    }

    #[test]
    fn fancy_filters_preserve_flat_rows() {
        let input = [77u8; 9];
        let mut out = [0u8; 18];
        fancy_h2(&input, &mut out);
        assert!(out.iter().all(|&v| v == 77));
        fancy_h2v2(&input, &input, &mut Vec::new(), &mut out);
        assert!(out.iter().all(|&v| v == 77));
    }
}
