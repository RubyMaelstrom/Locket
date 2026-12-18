//! Opaque ARGB8888 is both the cache format in memory and the wl_shm format.
use crate::geometry::Size;
use rf_image::RgbaImage;

#[inline]
pub fn rgb(r: u32, g: u32, b: u32) -> u32 {
    0xff00_0000 | r << 16 | g << 8 | b
}

#[inline]
pub fn lerp(a: u32, b: u32, t: u32) -> u32 {
    // Independent 8.8 fixed point channels. t ranges from 0 to 256.
    let rb = ((a & 0xff00ff) * (256 - t) + (b & 0xff00ff) * t + 0x800080) >> 8;
    let g = ((a & 0xff00) * (256 - t) + (b & 0xff00) * t + 0x8000) >> 8;
    0xff00_0000 | (rb & 0xff00ff) | (g & 0xff00)
}

#[inline]
pub fn shade(p: u32, v: u32) -> u32 {
    let rb = ((p & 0xff00ff) * v + 0x800080) >> 8;
    let g = ((p & 0xff00) * v + 0x8000) >> 8;
    0xff00_0000 | (rb & 0xff00ff) | (g & 0xff00)
}

#[derive(Debug)]
pub struct Raster {
    pub size: Size,
    pub data: Vec<u32>,
}

impl Raster {
    pub fn new(size: Size, color: u32) -> Self {
        Self {
            size,
            data: vec![color; size.pixels()],
        }
    }
    pub fn from_rgba(img: &RgbaImage) -> Self {
        let size = Size::new(img.width, img.height);
        let mut data: Vec<u32> = img
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| u32::from_le_bytes([b, g, r, a]))
            .collect();
        // The checker belongs to the picture plane. Even wholly transparent
        // pixels must never reveal a print or a click target underneath.
        if data.iter().any(|&p| p < 0xff000000) {
            for (y, row) in data.chunks_exact_mut(size.w as usize).enumerate() {
                for (x, p) in row.iter_mut().enumerate() {
                    let a = *p >> 24;
                    if a < 255 {
                        let paper = if ((x ^ y) & 8) == 0 {
                            0x29272f
                        } else {
                            0x36343c
                        };
                        *p = lerp(paper, *p, a + (a >> 7));
                    }
                }
            }
        }
        Self { size, data }
    }

    pub fn png(&self) -> Vec<u8> {
        let pixels = self
            .data
            .iter()
            .map(|p| {
                let [b, g, r, _] = p.to_le_bytes();
                [r, g, b, 255]
            })
            .collect::<Vec<_>>()
            .into_flattened();
        rf_image::png::encode_rgba_with_level(
            &RgbaImage {
                width: self.size.w,
                height: self.size.h,
                pixels,
            },
            &[],
            1,
        )
    }

    /// Bilinear sampling with clamped edges. Coordinates refer to pixel centres.
    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> u32 {
        let w = self.size.w as usize;
        let h = self.size.h as usize;
        let x = x.clamp(0., (w - 1) as f32);
        let y = y.clamp(0., (h - 1) as f32);
        let (ix, iy) = (x as usize, y as usize);
        let k = iy * w + ix;
        let k1 = k + usize::from(ix + 1 < w);
        let dy = if iy + 1 < h { w } else { 0 };
        let u = ((x - ix as f32) * 256.) as u32;
        let v = ((y - iy as f32) * 256.) as u32;
        lerp(
            lerp(self.data[k], self.data[k1], u),
            lerp(self.data[k + dy], self.data[k1 + dy], u),
            v,
        )
    }

    pub fn blit_fit(&self, dest: &mut [u32], view: Size, rect: crate::geometry::Rect) {
        let stride = view.w as usize;
        let x0 = rect.x as usize;
        let w = rect.w as usize;
        if self.size == rect.size() {
            if rect.w == view.w {
                let off = rect.y as usize * stride;
                dest[off..off + self.data.len()].copy_from_slice(&self.data);
            } else {
                for (dst, src) in dest
                    .chunks_exact_mut(stride)
                    .skip(rect.y as usize)
                    .zip(self.data.chunks_exact(w))
                {
                    dst[x0..x0 + w].copy_from_slice(src);
                }
            }
        } else {
            // A transient preview or a live resize. Precompute the horizontal
            // coordinates once and reuse the two most recent scaled rows.
            let axis = |src: u32, dst: u32| {
                let step = src as f32 / dst as f32;
                (0..dst).map(move |i| {
                    let a = ((i as f32 + 0.5) * step - 0.5).clamp(0., (src - 1) as f32);
                    let j = a as usize;
                    (
                        j,
                        (j + 1).min(src as usize - 1),
                        ((a - j as f32) * 256.) as u32,
                    )
                })
            };
            let columns: Vec<_> = axis(self.size.w, rect.w).collect();
            let mut cache = [vec![0; w], vec![0; w]];
            let mut prev = [usize::MAX; 2];
            let sw = self.size.w as usize;
            for ((y0, y1, t), out) in
                axis(self.size.h, rect.h).zip(dest.chunks_exact_mut(stride).skip(rect.y as usize))
            {
                for y in [y0, y1] {
                    let row = y % 2;
                    if prev[row] == y {
                        continue;
                    }
                    let src = &self.data[y * sw..][..sw];
                    for (&(a, b, k), dst) in columns.iter().zip(&mut cache[row]) {
                        *dst = lerp(src[a], src[b], k);
                    }
                    prev[row] = y;
                }
                let (a, b) = (&cache[y0 % 2], &cache[y1 % 2]);
                for ((d, &next), &last) in out[x0..x0 + w].iter_mut().zip(b).zip(a) {
                    *d = lerp(last, next, t);
                }
            }
        }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Ink {
    pub accent: u32,
    pub key: u32,
}

pub fn accent(img: &RgbaImage, sides: bool) -> Ink {
    let w = img.width as usize;
    let h = img.height as usize;
    let p = img.pixels.as_chunks::<4>().0;
    // The strongest chromatic family represents each edge. Averaging the
    // whole photo turns opposing hues into mud. Weight the very edge most.
    let mut family = [[0f32; 4]; 12];
    let mut light = 0.;
    let mut opacity = 0.;
    for side in 0..2 {
        let (depth, len) = if sides { (w, h) } else { (h, w) };
        for strip in 0..6 {
            let d = depth * strip / 90;
            let i = if side == 0 { d } else { depth - 1 - d };
            for k in 0..96 {
                let j = len * (2 * k + 1) / 192;
                let [r, g, b, a] = p[if sides { j * w + i } else { i * w + j }].map(f32::from);
                let wt = (6 - strip) as f32 * (a / 255.);
                light += wt * (0.213 * r + 0.715 * g + 0.072 * b);
                opacity += wt;
                let v = r.max(g).max(b);
                let c = v - r.min(g).min(b);
                if c < 14. {
                    continue;
                }
                let angle = if v == r {
                    (g - b) / c
                } else if v == g {
                    2. + (b - r) / c
                } else {
                    4. + (r - g) / c
                };
                let slot = ((angle * 2. + 12.5) as usize) % 12;
                let amount = wt * c;
                for (out, channel) in family[slot].iter_mut().zip([r, g, b, 1.]) {
                    *out += amount * channel;
                }
            }
        }
    }
    let bright = opacity > 80. && light > opacity * 142.;
    let [r, g, b, m] = *family.iter().max_by(|a, b| a[3].total_cmp(&b[3])).unwrap();
    let accent = if opacity < 80. || m < opacity * 4. {
        if bright { 0xff352e40 } else { 0xfff0dfcd }
    } else {
        let max = r.max(g).max(b);
        let span = (max - r.min(g).min(b)).max(1.);
        let (base, range) = if bright { (21., 98.) } else { (155., 99.) };
        let comp = |v: f32| (base + range * (max - v) / span).round() as u32;
        rgb(comp(r), comp(g), comp(b))
    };
    Ink {
        accent,
        key: if bright { 0xfff4ece3 } else { 0xff100d16 },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn no_color_on_the_foreground() {
        let im = RgbaImage {
            width: 2,
            height: 1,
            pixels: vec![0, 8, 255, 255, 255, 10, 20, 0],
        };
        let raster = Raster::from_rgba(&im);
        assert_eq!(raster.data, [0xff0008ff, 0xff29272f]);
        assert_eq!(raster.sample(-100., 5.), 0xff0008ff);
        assert_eq!(lerp(0x123456, 0xffaa00, 256), 0xffffaa00);
        assert_eq!(shade(0xffffff, 256), 0xffffffff);
    }
    #[test]
    fn only_use_facing_edges() {
        let mut im = RgbaImage::new(100, 100).unwrap();
        for x in 0..100 {
            for y in 0..100 {
                let i = 4 * (x + y * 100);
                let rgba = if !(8..92).contains(&x) {
                    [220, 0, 0, 255]
                } else {
                    [0, 45, 245, 255]
                };
                im.pixels[i..i + 4].copy_from_slice(&rgba);
            }
        }
        let a = accent(&im, true).accent;
        assert!(a & 255 > (a >> 16) & 255);
        let b = accent(&im, false).accent;
        assert!(b & 255 < (b >> 16) & 255);
        for gray in [0, 250] {
            let uniform = RgbaImage {
                width: 3,
                height: 1,
                pixels: [gray, gray, gray, 255].repeat(3),
            };
            let brightness = accent(&uniform, false).accent & 255;
            assert!((gray == 0 && brightness > 185) || (gray > 200 && brightness < 90));
        }
    }
}
