//! GIF decoding: the first frame alone, or a whole animation composited the
//! way browsers show it (disposal methods, transparency, frame delays).
//!
//! Partially downloaded GIFs are common, so truncated files decode as far as
//! the data goes; only a file without one readable frame is an error.

use crate::{Format, ImageError, ImageInfo, RgbaImage, pixel_count};

fn le16(data: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(data.get(at..at + 2)?.try_into().ok()?))
}

#[derive(Clone, Copy, Default)]
struct Control {
    disposal: u8,
    delay_cs: u16,
    transparent: Option<u8>,
}

struct Frame {
    left: usize,
    top: usize,
    width: usize,
    height: usize,
    interlaced: bool,
    palette: Option<Vec<[u8; 3]>>,
    min_code: u8,
    data: Vec<u8>,
    /// False when the data ran out before the image's terminator.
    complete: bool,
    control: Control,
}

struct Parser<'a> {
    data: &'a [u8],
    pos: usize,
    width: usize,
    height: usize,
    global: Option<Vec<[u8; 3]>>,
}

fn read_palette(data: &[u8], pos: &mut usize, packed: u8) -> Result<Vec<[u8; 3]>, ImageError> {
    let n = 2usize << (packed & 7);
    let bytes = data.get(*pos..*pos + n * 3).ok_or(ImageError::Truncated)?;
    *pos += n * 3;
    Ok(bytes
        .as_chunks::<3>()
        .0
        .iter()
        .map(|c| [c[0], c[1], c[2]])
        .collect())
}

impl<'a> Parser<'a> {
    fn new(data: &'a [u8]) -> Result<Parser<'a>, ImageError> {
        if !(data.starts_with(b"GIF87a") || data.starts_with(b"GIF89a")) {
            return Err(if data.len() < 6 {
                ImageError::Truncated
            } else {
                ImageError::Invalid("not a GIF")
            });
        }
        if data.len() < 13 {
            return Err(ImageError::Truncated);
        }
        let packed = data[10];
        let mut pos = 13;
        let global = if packed & 0x80 != 0 {
            Some(read_palette(data, &mut pos, packed)?)
        } else {
            None
        };
        Ok(Parser {
            data,
            pos,
            width: usize::from(le16(data, 6).unwrap_or(0)),
            height: usize::from(le16(data, 8).unwrap_or(0)),
            global,
        })
    }

    /// Concatenated data sub-blocks; the flag is false when the data ended
    /// before the zero-length terminator.
    fn sub_blocks(&mut self, keep: bool) -> (Vec<u8>, bool) {
        let mut out = Vec::new();
        loop {
            let Some(&n) = self.data.get(self.pos) else {
                return (out, false);
            };
            self.pos += 1;
            if n == 0 {
                return (out, true);
            }
            let end = self.pos + usize::from(n);
            let Some(block) = self.data.get(self.pos..end) else {
                if keep {
                    out.extend_from_slice(&self.data[self.pos..]);
                }
                self.pos = self.data.len();
                return (out, false);
            };
            if keep {
                out.extend_from_slice(block);
            }
            self.pos = end;
        }
    }

    /// Reads through the next image. `Ok(None)` at the trailer or end of data.
    fn next_frame(&mut self, keep_data: bool) -> Result<Option<Frame>, ImageError> {
        let mut control = Control::default();
        loop {
            let Some(&block) = self.data.get(self.pos) else {
                return Ok(None);
            };
            self.pos += 1;
            match block {
                0x3B => return Ok(None),
                0x21 => {
                    let Some(&label) = self.data.get(self.pos) else {
                        return Ok(None);
                    };
                    self.pos += 1;
                    let (body, complete) = self.sub_blocks(label == 0xF9);
                    if label == 0xF9 && body.len() >= 4 {
                        control = Control {
                            disposal: (body[0] >> 2) & 7,
                            delay_cs: le16(&body, 1).unwrap_or(0),
                            transparent: (body[0] & 1 != 0).then_some(body[3]),
                        };
                    }
                    if !complete {
                        return Ok(None);
                    }
                }
                0x2C => return self.read_image(control, keep_data).map(Some),
                // Stray padding between blocks shows up in the wild.
                0x00 => {}
                _ => return Err(ImageError::Invalid("unknown GIF block")),
            }
        }
    }

    fn read_image(&mut self, control: Control, keep_data: bool) -> Result<Frame, ImageError> {
        let d = self
            .data
            .get(self.pos..self.pos + 9)
            .ok_or(ImageError::Truncated)?;
        let field = |i| usize::from(le16(d, i).unwrap_or(0));
        let (left, top, width, height, packed) = (field(0), field(2), field(4), field(6), d[8]);
        self.pos += 9;
        let palette = if packed & 0x80 != 0 {
            Some(read_palette(self.data, &mut self.pos, packed)?)
        } else {
            None
        };
        let &min_code = self.data.get(self.pos).ok_or(ImageError::Truncated)?;
        self.pos += 1;
        let (data, complete) = self.sub_blocks(keep_data);
        Ok(Frame {
            left,
            top,
            width,
            height,
            interlaced: packed & 0x40 != 0,
            palette,
            min_code,
            data,
            complete,
            control,
        })
    }

    /// The logical screen, grown to fit the first frame as browsers do (some
    /// files declare a screen smaller than their frames, or none at all).
    fn canvas_size(&self, first: &Frame) -> (u32, u32) {
        let w = self.width.max(first.left + first.width).max(1);
        let h = self.height.max(first.top + first.height).max(1);
        (
            w.min(u16::MAX as usize * 2) as u32,
            h.min(u16::MAX as usize * 2) as u32,
        )
    }
}

static GRAY_PALETTE: [[u8; 3]; 256] = {
    let mut p = [[0u8; 3]; 256];
    let mut i = 0;
    while i < 256 {
        p[i] = [i as u8; 3];
        i += 1;
    }
    p
};

/// Decodes LZW data into `out`, returning how many pixels were produced.
fn lzw_decode(data: &[u8], min_code: u8, out: &mut [u8]) -> usize {
    if !(1..=8).contains(&min_code) {
        return 0;
    }
    let clear = 1usize << min_code;
    let end = clear + 1;
    let mut prefix = [0u16; 4096];
    let mut suffix = [0u8; 4096];
    let mut first = [0u8; 4096];
    let mut length = [0u16; 4096];
    for i in 0..clear {
        suffix[i] = i as u8;
        first[i] = i as u8;
        length[i] = 1;
    }
    let mut size = u32::from(min_code) + 1;
    let mut next = clear + 2;
    let mut prev: Option<usize> = None;
    let (mut buf, mut cnt, mut i) = (0u32, 0u32, 0usize);
    let mut op = 0;
    loop {
        while cnt < size {
            let Some(&b) = data.get(i) else { return op };
            buf |= u32::from(b) << cnt;
            cnt += 8;
            i += 1;
        }
        let code = (buf & ((1 << size) - 1)) as usize;
        buf >>= size;
        cnt -= size;
        if code == clear {
            size = u32::from(min_code) + 1;
            next = clear + 2;
            prev = None;
            continue;
        }
        if code == end {
            return op;
        }
        if let Some(p) = prev {
            if code > next || (code == next && next >= 4096) {
                return op;
            }
            if next < 4096 {
                // KwKwK: a code not yet in the table is prev + first(prev).
                let tail = if code == next { first[p] } else { first[code] };
                prefix[next] = p as u16;
                suffix[next] = tail;
                first[next] = first[p];
                length[next] = length[p] + 1;
                next += 1;
            }
        } else if code >= clear {
            return op;
        }
        let len = usize::from(length[code]);
        let stop = op + len;
        let mut c = code;
        let mut k = stop;
        while k > op {
            k -= 1;
            if k < out.len() {
                out[k] = suffix[c];
            }
            c = usize::from(prefix[c]);
        }
        if stop >= out.len() {
            return out.len();
        }
        op = stop;
        if next == 1 << size && size < 12 {
            size += 1;
        }
        prev = Some(code);
    }
}

/// Row of the image that the `r`-th decoded row lands on, for interlaced frames.
fn interlaced_row(r: usize, h: usize) -> usize {
    let p1 = h.div_ceil(8);
    if r < p1 {
        return r * 8;
    }
    let r = r - p1;
    let p2 = (h + 3) / 8;
    if r < p2 {
        return r * 8 + 4;
    }
    let r = r - p2;
    let p3 = (h + 1) / 4;
    if r < p3 {
        return r * 4 + 2;
    }
    (r - p3) * 2 + 1
}

/// Draws a frame onto the canvas, skipping transparent pixels.
fn render(canvas: &mut RgbaImage, f: &Frame, global: Option<&[[u8; 3]]>) -> Result<(), ImageError> {
    if f.width == 0 || f.height == 0 {
        return Err(ImageError::Invalid("empty GIF frame"));
    }
    let npix = pixel_count(f.width as u32, f.height as u32)?;
    // Later frames cannot request arbitrarily large scratch buffers for a tiny canvas.
    if npix > canvas.pixels.len() / 4 {
        return Err(ImageError::TooLarge);
    }
    let mut indices = vec![0u8; npix];
    let n = lzw_decode(&f.data, f.min_code, &mut indices);
    if n == 0 {
        return Err(ImageError::Invalid("empty GIF data"));
    }
    let palette: &[[u8; 3]] = f.palette.as_deref().or(global).unwrap_or(&GRAY_PALETTE);
    let (cw, ch) = (canvas.width as usize, canvas.height as usize);
    for r in 0..f.height {
        let start = r * f.width;
        if start >= n {
            break;
        }
        let y = f.top
            + if f.interlaced {
                interlaced_row(r, f.height)
            } else {
                r
            };
        if y >= ch {
            continue;
        }
        let row = &indices[start..(start + f.width).min(n)];
        for (c, &idx) in row.iter().enumerate() {
            let x = f.left + c;
            if x >= cw {
                break;
            }
            if f.control.transparent == Some(idx) {
                continue;
            }
            let [r, g, b] = palette.get(usize::from(idx)).copied().unwrap_or([0, 0, 0]);
            let i = (y * cw + x) * 4;
            canvas.pixels[i..i + 4].copy_from_slice(&[r, g, b, 255]);
        }
    }
    Ok(())
}

fn clear_rect(canvas: &mut RgbaImage, f: &Frame) {
    let (cw, ch) = (canvas.width as usize, canvas.height as usize);
    for y in f.top..(f.top + f.height).min(ch) {
        let x0 = f.left.min(cw);
        let x1 = (f.left + f.width).min(cw);
        canvas.pixels[(y * cw + x0) * 4..(y * cw + x1) * 4].fill(0);
    }
}

/// Browsers treat delays under 20 ms as 100 ms.
fn delay_ms(cs: u16) -> u32 {
    let ms = u32::from(cs) * 10;
    if ms < 20 { 100 } else { ms }
}

/// The first frame, composited onto the logical screen.
pub fn decode(data: &[u8]) -> Result<RgbaImage, ImageError> {
    let mut p = Parser::new(data)?;
    let f = p
        .next_frame(true)?
        .ok_or(ImageError::Invalid("GIF has no image"))?;
    let (w, h) = p.canvas_size(&f);
    let mut canvas = RgbaImage::new(w, h)?;
    render(&mut canvas, &f, p.global.as_deref())?;
    Ok(canvas)
}

/// Visit one pass of the animation. The caller can stop between frames.
/// Keep at most a canvas and one disposal backup, even for very long GIFs.
pub fn visit_frames(
    data: &[u8],
    mut visit: impl FnMut(&RgbaImage, u32) -> bool,
) -> Result<(), ImageError> {
    let mut p = Parser::new(data)?;
    let mut canvas: Option<RgbaImage> = None;
    while let Some(f) = p.next_frame(true)? {
        let c = match &mut canvas {
            Some(c) => c,
            None => {
                let (w, h) = p.canvas_size(&f);
                canvas.insert(RgbaImage::new(w, h)?)
            }
        };
        let saved = (f.control.disposal == 3).then(|| c.pixels.clone());
        render(c, &f, p.global.as_deref())?;
        if !visit(c, delay_ms(f.control.delay_cs)) || !f.complete {
            break;
        }
        match (f.control.disposal, saved) {
            (2, _) => clear_rect(c, &f),
            (3, Some(s)) => c.pixels = s,
            _ => {}
        }
    }
    canvas.ok_or(ImageError::Invalid("GIF has no image"))?;
    Ok(())
}

/// Screen size, frame count and whether any transparency is possible,
/// without decompressing any pixels.
pub fn info(data: &[u8]) -> Result<ImageInfo, ImageError> {
    let mut p = Parser::new(data)?;
    let mut frames = 0u32;
    let mut has_alpha = false;
    let mut size = None;
    while let Ok(Some(f)) = p.next_frame(false) {
        let canvas = *size.get_or_insert_with(|| p.canvas_size(&f));
        if frames == 0 {
            let covers = f.left == 0
                && f.top == 0
                && f.width >= canvas.0 as usize
                && f.height >= canvas.1 as usize;
            has_alpha |= !covers;
        }
        has_alpha |= f.control.transparent.is_some();
        frames += 1;
        if !f.complete {
            break;
        }
    }
    let (width, height) = size.ok_or(ImageError::Invalid("GIF has no image"))?;
    Ok(ImageInfo {
        width,
        height,
        format: Format::Gif,
        frame_count: Some(frames),
        has_alpha,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interlace_rows_are_a_permutation() {
        for h in 1..40 {
            let mut seen: Vec<usize> = (0..h).map(|r| interlaced_row(r, h)).collect();
            seen.sort_unstable();
            assert_eq!(seen, (0..h).collect::<Vec<_>>(), "height {h}");
        }
    }

    #[test]
    fn tiny_gif() {
        // A 2x2 GIF with a 4-color global palette, written by hand:
        // pixels 0,1 / 2,3, LZW min code size 2.
        let gif: &[u8] = &[
            b'G', b'I', b'F', b'8', b'9', b'a', 2, 0, 2, 0, 0x81, 0, 0, // screen, GCT of 4
            255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 255, // palette
            0x2C, 0, 0, 0, 0, 2, 0, 2, 0, 0, // image descriptor
            2, 3, 0x44, 0x34, 0x05, 0, // LZW: clear 0 1 2 at 3 bits, then 3 end at 4 bits
            0x3B,
        ];
        let img = decode(gif).unwrap();
        assert_eq!((img.width, img.height), (2, 2));
        assert_eq!(
            img.pixels,
            [
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 255, 255
            ]
        );
        let i = info(gif).unwrap();
        assert_eq!(
            (i.width, i.height, i.frame_count, i.has_alpha),
            (2, 2, Some(1), false)
        );
    }

    #[test]
    fn frame_delays_transparency_and_disposal() {
        let mut bytes = b"GIF89a\x02\0\x01\0\x80\0\0\xff\0\0\0\xff\0".to_vec();
        // Write one pixel per frame. Dispose the second by restoring the
        // previous canvas, and the third by clearing only its own rectangle.
        for (control, delay, x, pixel) in [(0, 1, 0, 0), (12, 5, 0, 1), (8, 2, 1, 1), (1, 20, 1, 1)]
        {
            bytes.extend([
                0x21,
                0xf9,
                4,
                control,
                delay,
                0,
                1,
                0,
                0x2c,
                x,
                0,
                0,
                0,
                1,
                0,
                1,
                0,
                0,
                2,
                2,
                0x44 | (pixel << 3),
                1,
                0,
            ]);
        }
        bytes.push(0x3b);
        let mut frames = Vec::new();
        visit_frames(&bytes, |image, delay| {
            frames.push((image.pixels.clone(), delay));
            true
        })
        .unwrap();
        let (r, g, t) = ([255, 0, 0, 255], [0, 255, 0, 255], [0; 4]);
        assert_eq!(
            frames,
            [
                ([r, t].concat(), 100),
                ([g, t].concat(), 50),
                ([r, g].concat(), 20),
                ([r, t].concat(), 200)
            ]
        );
        let mut visits = 0;
        visit_frames(&bytes, |_, _| {
            visits += 1;
            false
        })
        .unwrap();
        assert_eq!(visits, 1);
    }
}
