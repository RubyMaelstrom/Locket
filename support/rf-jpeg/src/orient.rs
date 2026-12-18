//! Applying an EXIF orientation to a decoded image.

use crate::Image;

/// Rotates/flips `img` so that it displays upright for EXIF orientation `o`.
pub(crate) fn apply(img: Image, o: u8) -> Image {
    if !(2..=8).contains(&o) {
        return img;
    }
    let (w, h) = (img.width as usize, img.height as usize);
    let src = img.pixels.as_chunks::<4>().0;
    match o {
        // Same dimensions: mirror and/or reverse the row order.
        2..=4 => {
            let mut out = img.pixels.clone();
            for (y, row) in out.as_chunks_mut::<4>().0.chunks_exact_mut(w).enumerate() {
                let sy = if o == 2 { y } else { h - 1 - y };
                row.copy_from_slice(&src[sy * w..(sy + 1) * w]);
                if o != 4 {
                    row.reverse();
                }
            }
            Image { pixels: out, ..img }
        }
        // Swapped dimensions. Output (x, y) reads source (sx(y), sy(x)); walk in tiles
        // so both images are accessed cache-friendly.
        _ => {
            let (ow, oh) = (h, w);
            let sx = |y: usize| if matches!(o, 5 | 6) { y } else { w - 1 - y };
            let sy = |x: usize| if matches!(o, 5 | 8) { x } else { h - 1 - x };
            let mut out = vec![[0u8; 4]; ow * oh];
            const TILE: usize = 32;
            for ty in (0..oh).step_by(TILE) {
                for tx in (0..ow).step_by(TILE) {
                    for y in ty..(ty + TILE).min(oh) {
                        let col = sx(y);
                        let dst = &mut out[y * ow..(y + 1) * ow];
                        for x in tx..(tx + TILE).min(ow) {
                            dst[x] = src[sy(x) * w + col];
                        }
                    }
                }
            }
            Image {
                width: ow as u32,
                height: oh as u32,
                pixels: out.into_flattened(),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A 3x2 image whose pixels are numbered 0..6 in their red channel.
    fn numbered() -> Image {
        let pixels = (0..6u8).flat_map(|i| [i, 0, 0, 255]).collect();
        Image {
            width: 3,
            height: 2,
            pixels,
        }
    }

    fn reds(img: &Image) -> Vec<u8> {
        img.pixels.chunks(4).map(|p| p[0]).collect()
    }

    #[test]
    fn all_orientations() {
        // Source:  0 1 2
        //          3 4 5
        let cases: [(u8, (u32, u32), [u8; 6]); 8] = [
            (1, (3, 2), [0, 1, 2, 3, 4, 5]),
            (2, (3, 2), [2, 1, 0, 5, 4, 3]),
            (3, (3, 2), [5, 4, 3, 2, 1, 0]),
            (4, (3, 2), [3, 4, 5, 0, 1, 2]),
            (5, (2, 3), [0, 3, 1, 4, 2, 5]),
            (6, (2, 3), [3, 0, 4, 1, 5, 2]),
            (7, (2, 3), [5, 2, 4, 1, 3, 0]),
            (8, (2, 3), [2, 5, 1, 4, 0, 3]),
        ];
        for (o, (w, h), expected) in cases {
            let out = apply(numbered(), o);
            assert_eq!((out.width, out.height), (w, h), "orientation {o}");
            assert_eq!(reds(&out), expected, "orientation {o}");
        }
    }
}
