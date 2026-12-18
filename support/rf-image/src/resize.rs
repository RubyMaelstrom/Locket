//! High-quality resampling in premultiplied alpha, so transparent edges do
//! not halo. Big reductions first average whole blocks of pixels (cheap, and
//! every input pixel counts), then a separable Mitchell–Netravali filter does
//! the remaining factor; enlargement is bilinear.

use crate::RgbaImage;

/// Resizes to exactly `width` × `height` (each at least 1).
pub fn resize(img: &RgbaImage, width: u32, height: u32) -> RgbaImage {
    let (out_w, out_h) = (width.max(1) as usize, height.max(1) as usize);
    let (in_w, in_h) = (img.width as usize, img.height as usize);
    if in_w == 0 || in_h == 0 || img.pixels.len() != in_w * in_h * 4 {
        return RgbaImage {
            width: out_w as u32,
            height: out_h as u32,
            pixels: vec![0; out_w * out_h * 4],
        };
    }
    if (in_w, in_h) == (out_w, out_h) {
        return img.clone();
    }
    let premul = !img.is_opaque();
    let kx = box_factor(in_w, out_w);
    let ky = box_factor(in_h, out_h);
    let pixels = if kx > 1 || ky > 1 {
        let shrunk = box_shrink(img, kx, ky, premul);
        resample(&shrunk, out_w, out_h, premul)
    } else if !premul && in_w.min(in_h) >= 8 && in_w <= 2 * out_w && in_h <= 2 * out_h {
        let ax = Axis::new(in_w, out_w);
        let ay = Axis::new(in_h, out_h);
        match ax.max_count.max(ay.max_count) {
            1..=2 => fixed_resize::<2>(img, out_w, out_h, &ax, &ay),
            3..=6 => fixed_resize::<6>(img, out_w, out_h, &ax, &ay),
            7..=8 => fixed_resize::<8>(img, out_w, out_h, &ax, &ay),
            _ => resample(&U8Rows { img, premul }, out_w, out_h, premul),
        }
    } else {
        resample(&U8Rows { img, premul }, out_w, out_h, premul)
    };
    RgbaImage {
        width: out_w as u32,
        height: out_h as u32,
        pixels,
    }
}

/// Scales down (never up) to fit within `max_width` × `max_height`, keeping
/// the aspect ratio.
pub fn resize_to_fit(img: &RgbaImage, max_width: u32, max_height: u32) -> RgbaImage {
    let (w, h) = (img.width, img.height);
    if w <= max_width && h <= max_height {
        return img.clone();
    }
    let s = (f64::from(max_width) / f64::from(w)).min(f64::from(max_height) / f64::from(h));
    let nw = ((f64::from(w) * s).round() as u32).clamp(1, max_width.max(1));
    let nh = ((f64::from(h) * s).round() as u32).clamp(1, max_height.max(1));
    resize(img, nw, nh)
}

/// Integer pre-shrink factor: big enough to do most of a large reduction,
/// leaving the filter a factor between 2 and 4.
fn box_factor(input: usize, output: usize) -> usize {
    let scale = input as f64 / output as f64;
    if scale >= 4.0 {
        ((scale / 2.0).floor() as usize).clamp(1, 256)
    } else {
        1
    }
}

/// Rows of premultiplied (or, for opaque images, plain) f32 RGBA on a 0–255 scale.
trait Rows {
    fn width(&self) -> usize;
    fn height(&self) -> usize;
    fn row(&self, y: usize, out: &mut [f32]);
}

struct U8Rows<'a> {
    img: &'a RgbaImage,
    premul: bool,
}

impl Rows for U8Rows<'_> {
    fn width(&self) -> usize {
        self.img.width as usize
    }

    fn height(&self) -> usize {
        self.img.height as usize
    }

    fn row(&self, y: usize, out: &mut [f32]) {
        let w = self.width();
        let src = &self.img.pixels[y * w * 4..(y + 1) * w * 4];
        if self.premul {
            for (o, p) in out
                .as_chunks_mut::<4>()
                .0
                .iter_mut()
                .zip(src.as_chunks::<4>().0)
            {
                let a = f32::from(p[3]);
                let f = a / 255.0;
                o.copy_from_slice(&[
                    f32::from(p[0]) * f,
                    f32::from(p[1]) * f,
                    f32::from(p[2]) * f,
                    a,
                ]);
            }
        } else {
            for (o, &p) in out.iter_mut().zip(src) {
                *o = f32::from(p);
            }
        }
    }
}

struct F32Image {
    width: usize,
    height: usize,
    data: Vec<f32>,
}

impl Rows for F32Image {
    fn width(&self) -> usize {
        self.width
    }

    fn height(&self) -> usize {
        self.height
    }

    fn row(&self, y: usize, out: &mut [f32]) {
        out.copy_from_slice(&self.data[y * self.width * 4..(y + 1) * self.width * 4]);
    }
}

/// Averages `kx` × `ky` blocks (partial blocks at the edges average what they have).
fn box_shrink(img: &RgbaImage, kx: usize, ky: usize, premul: bool) -> F32Image {
    let (w, h) = (img.width as usize, img.height as usize);
    let (ow, oh) = (w.div_ceil(kx), h.div_ceil(ky));
    let mut data = vec![0f32; ow * oh * 4];
    let mut acc = vec![0u32; w * 4];
    for oy in 0..oh {
        acc.fill(0);
        let (y0, y1) = (oy * ky, (oy * ky + ky).min(h));
        for y in y0..y1 {
            let row = &img.pixels[y * w * 4..(y + 1) * w * 4];
            if premul {
                for (a, p) in acc
                    .as_chunks_mut::<4>()
                    .0
                    .iter_mut()
                    .zip(row.as_chunks::<4>().0)
                {
                    let al = u32::from(p[3]);
                    a[0] += u32::from(p[0]) * al;
                    a[1] += u32::from(p[1]) * al;
                    a[2] += u32::from(p[2]) * al;
                    a[3] += al;
                }
            } else {
                for (a, &p) in acc.iter_mut().zip(row) {
                    *a += u32::from(p);
                }
            }
        }
        let rows = (y1 - y0) as f64;
        for ox in 0..ow {
            let (x0, x1) = (ox * kx, (ox * kx + kx).min(w));
            let mut s = [0u64; 4];
            for a in acc[x0 * 4..x1 * 4].as_chunks::<4>().0 {
                for c in 0..4 {
                    s[c] += u64::from(a[c]);
                }
            }
            let n = rows * (x1 - x0) as f64;
            // Premultiplied sums carry an extra factor of 255.
            let color = if premul { n * 255.0 } else { n };
            let o = &mut data[(oy * ow + ox) * 4..][..4];
            for c in 0..3 {
                o[c] = (s[c] as f64 / color) as f32;
            }
            o[3] = (s[3] as f64 / n) as f32;
        }
    }
    F32Image {
        width: ow,
        height: oh,
        data,
    }
}

fn mitchell(x: f64) -> f64 {
    const B: f64 = 1.0 / 3.0;
    const C: f64 = 1.0 / 3.0;
    let x = x.abs();
    if x < 1.0 {
        ((12.0 - 9.0 * B - 6.0 * C) * x * x * x
            + (-18.0 + 12.0 * B + 6.0 * C) * x * x
            + (6.0 - 2.0 * B))
            / 6.0
    } else if x < 2.0 {
        ((-B - 6.0 * C) * x * x * x
            + (6.0 * B + 30.0 * C) * x * x
            + (-12.0 * B - 48.0 * C) * x
            + (8.0 * B + 24.0 * C))
            / 6.0
    } else {
        0.0
    }
}

fn triangle(x: f64) -> f64 {
    (1.0 - x.abs()).max(0.0)
}

/// Per-output-pixel filter taps along one axis.
struct Axis {
    start: Vec<usize>,
    offset: Vec<usize>,
    count: Vec<usize>,
    weights: Vec<f32>,
    max_count: usize,
}

impl Axis {
    fn new(input: usize, output: usize) -> Axis {
        let scale = input as f64 / output as f64;
        let (filter, support, fscale): (fn(f64) -> f64, f64, f64) = if scale > 1.0 {
            (mitchell, 2.0 * scale, scale)
        } else {
            (triangle, 1.0, 1.0)
        };
        let mut axis = Axis {
            start: vec![],
            offset: vec![],
            count: vec![],
            weights: vec![],
            max_count: 1,
        };
        let mut taps = Vec::new();
        for i in 0..output {
            let center = (i as f64 + 0.5) * scale;
            let lo = (center - support).floor() as isize;
            let hi = (center + support).ceil() as isize;
            let first = lo.max(0) as usize;
            let last = (hi.min(input as isize - 1)).max(0) as usize;
            taps.clear();
            taps.resize(last - first + 1, 0.0f64);
            let mut total = 0.0;
            for j in lo..=hi {
                let w = filter((j as f64 + 0.5 - center) / fscale);
                if w == 0.0 {
                    continue;
                }
                // Edge pixels absorb the taps that fall outside the image.
                let jj = j.clamp(0, input as isize - 1) as usize;
                taps[jj - first] += w;
                total += w;
            }
            if total.abs() < 1e-12 {
                let nearest = (center.floor() as usize).min(input - 1);
                taps.iter_mut().for_each(|t| *t = 0.0);
                taps[nearest - first] = 1.0;
                total = 1.0;
            }
            let lead = taps.iter().position(|&t| t != 0.0).unwrap_or(0);
            let trail = taps.iter().rposition(|&t| t != 0.0).unwrap_or(0);
            axis.start.push(first + lead);
            axis.offset.push(axis.weights.len());
            axis.count.push(trail + 1 - lead);
            axis.weights
                .extend(taps[lead..=trail].iter().map(|&t| (t / total) as f32));
            axis.max_count = axis.max_count.max(trail + 1 - lead);
        }
        axis
    }

    fn taps(&self, i: usize) -> (usize, &[f32]) {
        (
            self.start[i],
            &self.weights[self.offset[i]..self.offset[i] + self.count[i]],
        )
    }
}

// Most display-sized JPEG decodes (including scaled IDCTs) are between
// 1x and 2x the target. Freeze the tap count once instead of interpreting
// a variable-length kernel at every pixel. This keeps four RGBA lanes in
// registers and lets LLVM vectorize both passes without architecture code.
#[derive(Clone, Copy)]
struct Kernel<const N: usize> {
    base: usize,
    weights: [f32; N],
}

impl Axis {
    fn fixed<const N: usize>(&self, input: usize) -> Vec<Kernel<N>> {
        (0..self.start.len())
            .map(|i| {
                let (first, weights) = self.taps(i);
                let base = first.min(input - N);
                let mut k = Kernel {
                    base,
                    weights: [0.; N],
                };
                k.weights[first - base..first - base + weights.len()].copy_from_slice(weights);
                k
            })
            .collect()
    }
}

fn fixed_resize<const N: usize>(
    img: &RgbaImage,
    width: usize,
    height: usize,
    ax: &Axis,
    ay: &Axis,
) -> Vec<u8> {
    let stride = img.width as usize;
    let x = ax.fixed::<N>(stride);
    let y = ay.fixed::<N>(img.height as usize);
    let src = img.pixels.as_chunks::<4>().0;
    let mut expanded = vec![[0f32; 4]; stride];
    let mut ring = vec![[0f32; 4]; width * N];
    let mut last = [usize::MAX; N];
    let mut result = vec![[0u8; 4]; width * height];
    for (ky, out) in y.iter().zip(result.chunks_exact_mut(width)) {
        for k in 0..N {
            let line = ky.base + k;
            let slot = line % N;
            if last[slot] == line {
                continue;
            }
            last[slot] = line;
            let row = &src[line * stride..(line + 1) * stride];
            for (pixel, wide) in row.iter().zip(&mut expanded) {
                *wide = pixel.map(f32::from);
            }
            let dest = &mut ring[slot * width..(slot + 1) * width];
            for (kx, dst) in x.iter().zip(dest) {
                let samples = &expanded[kx.base..kx.base + N];
                let mut acc = [0f32; 4];
                for t in 0..N {
                    for (a, &v) in acc.iter_mut().zip(&samples[t]) {
                        *a += kx.weights[t] * v;
                    }
                }
                *dst = acc;
            }
        }
        let rows: [&[[f32; 4]]; N] = std::array::from_fn(|t| {
            let offset = (ky.base + t) % N * width;
            &ring[offset..offset + width]
        });
        for (i, d) in out.iter_mut().enumerate() {
            let mut acc = [0f32; 4];
            for t in 0..N {
                for (a, &v) in acc.iter_mut().zip(&rows[t][i]) {
                    *a += ky.weights[t] * v;
                }
            }
            *d = acc.map(|v| v.round() as u8);
        }
    }
    result.into_flattened()
}

/// Separable resampling. Horizontally filtered rows are cached in a ring just
/// large enough for the vertical filter, so memory stays small.
fn resample(src: &dyn Rows, out_w: usize, out_h: usize, premul: bool) -> Vec<u8> {
    let ax = Axis::new(src.width(), out_w);
    let ay = Axis::new(src.height(), out_h);
    let ring_len = ay.max_count;
    let row_len = out_w * 4;
    let mut ring = vec![0f32; ring_len * row_len];
    let mut ring_row = vec![usize::MAX; ring_len];
    let mut line = vec![0f32; src.width() * 4];
    let mut acc = vec![0f32; row_len];
    let mut out = vec![0u8; out_w * out_h * 4];
    for oy in 0..out_h {
        let (sy, wy) = ay.taps(oy);
        for k in 0..wy.len() {
            let y = sy + k;
            let slot = y % ring_len;
            if ring_row[slot] != y {
                src.row(y, &mut line);
                horizontal(&line, &ax, &mut ring[slot * row_len..(slot + 1) * row_len]);
                ring_row[slot] = y;
            }
        }
        acc.fill(0.0);
        for (k, &w) in wy.iter().enumerate() {
            let slot = (sy + k) % ring_len;
            for (a, &r) in acc
                .iter_mut()
                .zip(&ring[slot * row_len..(slot + 1) * row_len])
            {
                *a += w * r;
            }
        }
        let dst = &mut out[oy * row_len..(oy + 1) * row_len];
        for (d, a) in dst
            .as_chunks_mut::<4>()
            .0
            .iter_mut()
            .zip(acc.as_chunks::<4>().0)
        {
            let alpha = a[3].clamp(0.0, 255.0);
            if premul {
                if alpha < 0.5 {
                    d.copy_from_slice(&[0, 0, 0, 0]);
                    continue;
                }
                let inv = 255.0 / alpha;
                for c in 0..3 {
                    d[c] = (a[c] * inv).clamp(0.0, 255.0).round() as u8;
                }
            } else {
                for c in 0..3 {
                    d[c] = a[c].clamp(0.0, 255.0).round() as u8;
                }
            }
            d[3] = alpha.round() as u8;
        }
    }
    out
}

fn horizontal(src: &[f32], ax: &Axis, dst: &mut [f32]) {
    for (ox, d) in dst.as_chunks_mut::<4>().0.iter_mut().enumerate() {
        let (sx, w) = ax.taps(ox);
        let mut s = [0f32; 4];
        for (k, &wk) in w.iter().enumerate() {
            let p = &src[(sx + k) * 4..(sx + k) * 4 + 4];
            s[0] += wk * p[0];
            s[1] += wk * p[1];
            s[2] += wk * p[2];
            s[3] += wk * p[3];
        }
        d.copy_from_slice(&s);
    }
}

#[cfg(test)]
#[allow(clippy::chunks_exact_to_as_chunks, clippy::manual_is_multiple_of)]
mod tests {
    use super::*;

    fn solid(w: u32, h: u32, p: [u8; 4]) -> RgbaImage {
        RgbaImage::from_pixels(w, h, p.repeat((w * h) as usize)).unwrap()
    }

    #[test]
    fn fixed_taps_match_generic_rgba_filter() {
        for (w, h, a, b) in [
            (43, 64, 30, 45),
            (10, 10, 13, 13),
            (13, 17, 7, 9),
            (44, 44, 22, 22),
            (32, 32, 31, 31),
            (8, 8, 4, 8),
        ] {
            let mut image = RgbaImage::new(w, h).unwrap();
            for (i, pixel) in image.pixels.as_chunks_mut::<4>().0.iter_mut().enumerate() {
                *pixel = ((i as u32).wrapping_mul(0x8a24764d) | 0xff000000).to_le_bytes();
            }
            let reference = resample(
                &U8Rows {
                    img: &image,
                    premul: false,
                },
                a as usize,
                b as usize,
                false,
            );
            let optimized = resize(&image, a, b);
            assert_eq!(optimized.pixels, reference);
        }
    }

    #[test]
    fn solid_stays_solid() {
        for (w, h, ow, oh) in [
            (4000, 3000, 256, 192),
            (37, 11, 5, 3),
            (3, 2, 17, 9),
            (100, 1, 7, 13),
        ] {
            let out = resize(&solid(w, h, [200, 100, 50, 255]), ow, oh);
            assert_eq!((out.width, out.height), (ow, oh));
            assert!(
                out.pixels.chunks_exact(4).all(|p| p == [200, 100, 50, 255]),
                "{w}x{h} -> {ow}x{oh}"
            );
        }
    }

    #[test]
    fn transparent_pixels_do_not_bleed_color() {
        // Left half transparent red, right half opaque green: no red may appear.
        let mut img = solid(64, 8, [0, 255, 0, 255]);
        for y in 0..8 {
            for x in 0..32 {
                let i = (y * 64 + x) * 4;
                img.pixels[i..i + 4].copy_from_slice(&[255, 0, 0, 0]);
            }
        }
        let out = resize(&img, 13, 3);
        for p in out.pixels.chunks_exact(4) {
            if p[3] > 0 {
                assert!(p[0] <= 1 && p[1] >= 250, "{p:?}");
            }
        }
    }

    #[test]
    fn fit_keeps_aspect_and_never_enlarges() {
        let img = solid(4000, 3000, [1, 2, 3, 255]);
        let t = resize_to_fit(&img, 256, 256);
        assert_eq!((t.width, t.height), (256, 192));
        let small = solid(10, 20, [1, 2, 3, 255]);
        assert_eq!(resize_to_fit(&small, 256, 256), small);
    }

    #[test]
    fn checkerboard_averages_to_gray() {
        let mut img = solid(512, 512, [0, 0, 0, 255]);
        for (i, p) in img.pixels.chunks_exact_mut(4).enumerate() {
            if (i % 512 + i / 512) % 2 == 0 {
                p.copy_from_slice(&[255, 255, 255, 255]);
            }
        }
        let out = resize(&img, 32, 32);
        assert!(
            out.pixels
                .chunks_exact(4)
                .all(|p| (126..=129).contains(&p[0]))
        );
    }
}
