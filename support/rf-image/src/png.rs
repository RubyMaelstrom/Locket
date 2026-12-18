//! PNG decoding (every standard color type, bit depth and Adam7 interlacing)
//! and RGBA encoding with text chunks, as freedesktop thumbnails require.
//!
//! Gamma, ICC and other color metadata are ignored, as is APNG animation
//! (the default image is decoded). Chunk CRCs and the zlib checksum are not
//! verified when decoding; corrupt compressed data still fails cleanly.

use std::borrow::Cow;

use crate::{Format, ImageError, ImageInfo, RgbaImage, be16, be32, pixel_count, zlib};

pub const SIGNATURE: [u8; 8] = [0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];

/// The IHDR fields.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    pub width: u32,
    pub height: u32,
    pub bit_depth: u8,
    pub color_type: u8,
    pub interlaced: bool,
}

impl Header {
    fn channels(&self) -> usize {
        match self.color_type {
            0 | 3 => 1,
            4 => 2,
            2 => 3,
            _ => 4,
        }
    }

    fn bits_per_pixel(&self) -> usize {
        self.channels() * usize::from(self.bit_depth)
    }

    fn row_bytes(&self, width: usize) -> usize {
        (width * self.bits_per_pixel()).div_ceil(8)
    }

    /// Byte distance to the same channel of the previous pixel, for filters.
    fn filter_bpp(&self) -> usize {
        self.bits_per_pixel().div_ceil(8)
    }
}

/// Iterates `(type, body)` over the chunks that follow the signature.
struct Chunks<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Chunks<'a> {
    fn new(data: &'a [u8]) -> Self {
        Chunks {
            data,
            pos: SIGNATURE.len(),
        }
    }
}

impl<'a> Iterator for Chunks<'a> {
    type Item = Result<([u8; 4], &'a [u8]), ImageError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.pos >= self.data.len() {
            return None;
        }
        let (Some(len), Some(ty)) = (
            be32(self.data, self.pos),
            self.data.get(self.pos + 4..self.pos + 8),
        ) else {
            self.pos = self.data.len();
            return Some(Err(ImageError::Truncated));
        };
        if len > 0x7FFF_FFFF {
            self.pos = self.data.len();
            return Some(Err(ImageError::Invalid("bad chunk length")));
        }
        let start = self.pos + 8;
        let end = start + len as usize;
        if end + 4 > self.data.len() {
            self.pos = self.data.len();
            return Some(Err(ImageError::Truncated));
        }
        self.pos = end + 4;
        Some(Ok((ty.try_into().unwrap(), &self.data[start..end])))
    }
}

/// Parses and validates the signature and IHDR.
pub fn header(data: &[u8]) -> Result<Header, ImageError> {
    if data.len() < SIGNATURE.len() {
        return Err(ImageError::Truncated);
    }
    if data[..8] != SIGNATURE {
        return Err(ImageError::Invalid("not a PNG"));
    }
    let (ty, b) = Chunks::new(data).next().ok_or(ImageError::Truncated)??;
    if &ty != b"IHDR" || b.len() < 13 {
        return Err(ImageError::Invalid("missing IHDR"));
    }
    let h = Header {
        width: be32(b, 0).unwrap_or(0),
        height: be32(b, 4).unwrap_or(0),
        bit_depth: b[8],
        color_type: b[9],
        interlaced: b[12] == 1,
    };
    let depth_ok = match h.color_type {
        0 => matches!(h.bit_depth, 1 | 2 | 4 | 8 | 16),
        3 => matches!(h.bit_depth, 1 | 2 | 4 | 8),
        2 | 4 | 6 => matches!(h.bit_depth, 8 | 16),
        _ => false,
    };
    if !depth_ok {
        return Err(ImageError::Invalid("bad color type / bit depth"));
    }
    if b[10] != 0 || b[11] != 0 || b[12] > 1 {
        return Err(ImageError::Invalid(
            "unknown compression, filter or interlace method",
        ));
    }
    if h.width == 0 || h.height == 0 || h.width > 0x7FFF_FFFF || h.height > 0x7FFF_FFFF {
        return Err(ImageError::Invalid("bad PNG dimensions"));
    }
    Ok(h)
}

/// Header-level facts; scans the chunks before the image data for tRNS and acTL.
pub fn info(data: &[u8]) -> Result<ImageInfo, ImageError> {
    let h = header(data)?;
    let mut has_alpha = matches!(h.color_type, 4 | 6);
    let mut frames = 1;
    for chunk in Chunks::new(data) {
        let Ok((ty, body)) = chunk else { break };
        match &ty {
            b"tRNS" => has_alpha = true,
            b"acTL" => frames = be32(body, 0).unwrap_or(1).max(1),
            b"IDAT" => break,
            _ => {}
        }
    }
    Ok(ImageInfo {
        width: h.width,
        height: h.height,
        format: Format::Png,
        frame_count: Some(frames),
        has_alpha,
    })
}

/// Adam7 passes as (x0, y0, dx, dy).
const ADAM7: [(usize, usize, usize, usize); 7] = [
    (0, 0, 8, 8),
    (4, 0, 8, 8),
    (0, 4, 4, 8),
    (2, 0, 4, 4),
    (0, 2, 2, 4),
    (1, 0, 2, 2),
    (0, 1, 1, 2),
];

fn pass_size(w: usize, h: usize, (x0, y0, dx, dy): (usize, usize, usize, usize)) -> (usize, usize) {
    let pw = if w > x0 { (w - x0).div_ceil(dx) } else { 0 };
    let ph = if h > y0 { (h - y0).div_ceil(dy) } else { 0 };
    (pw, ph)
}

/// Transparent color from tRNS for gray (repeated three times) and truecolor images.
type ColorKey = Option<[u16; 3]>;

pub fn decode(data: &[u8]) -> Result<RgbaImage, ImageError> {
    let h = header(data)?;
    let npix = pixel_count(h.width, h.height)?;
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut trns: Option<&[u8]> = None;
    let mut idat: Vec<&[u8]> = Vec::new();
    for chunk in Chunks::new(data) {
        // A damaged tail may still leave all the image data intact.
        let Ok((ty, body)) = chunk else { break };
        match &ty {
            b"PLTE" => {
                palette = body
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .take(256)
                    .map(|c| [c[0], c[1], c[2], 255])
                    .collect()
            }
            b"tRNS" => trns = Some(body),
            b"IDAT" => idat.push(body),
            b"IEND" => break,
            _ => {}
        }
    }
    if h.color_type == 3 && palette.is_empty() {
        return Err(ImageError::Invalid("palette image without PLTE"));
    }
    if idat.is_empty() {
        return Err(ImageError::Truncated);
    }
    let mut key: ColorKey = None;
    if let Some(t) = trns {
        match h.color_type {
            3 => palette.iter_mut().zip(t).for_each(|(p, &a)| p[3] = a),
            0 => key = be16(t, 0).map(|g| [g, g, g]),
            2 => {
                if let (Some(r), Some(g), Some(b)) = (be16(t, 0), be16(t, 2), be16(t, 4)) {
                    key = Some([r, g, b]);
                }
            }
            _ => {}
        }
    }

    let (w, ht) = (h.width as usize, h.height as usize);
    let raw_len: usize = if h.interlaced {
        ADAM7
            .iter()
            .map(|&p| pass_size(w, ht, p))
            .filter(|&(pw, ph)| pw > 0 && ph > 0)
            .map(|(pw, ph)| ph * (1 + h.row_bytes(pw)))
            .sum()
    } else {
        ht * (1 + h.row_bytes(w))
    };
    let stream: Cow<[u8]> = if idat.len() == 1 {
        Cow::Borrowed(idat[0])
    } else {
        Cow::Owned(idat.concat())
    };
    let mut raw = zlib::zlib_decompress_exact(&stream, raw_len)?;
    drop(stream);

    let mut out = vec![0u8; npix * 4];
    if !h.interlaced {
        unfilter_rows(&h, &mut raw, w, ht, |y, row| {
            expand_row(
                &h,
                row,
                w,
                &palette,
                key,
                &mut out[y * w * 4..(y + 1) * w * 4],
            );
        })?;
    } else {
        let mut offset = 0;
        let mut rgba = Vec::new();
        for pass in ADAM7 {
            let (pw, ph) = pass_size(w, ht, pass);
            if pw == 0 || ph == 0 {
                continue;
            }
            let len = ph * (1 + h.row_bytes(pw));
            let (x0, y0, dx, dy) = pass;
            rgba.resize(pw * 4, 0);
            unfilter_rows(&h, &mut raw[offset..offset + len], pw, ph, |py, row| {
                expand_row(&h, row, pw, &palette, key, &mut rgba);
                let y = y0 + py * dy;
                for (px, p) in rgba.as_chunks::<4>().0.iter().enumerate() {
                    let i = (y * w + x0 + px * dx) * 4;
                    out[i..i + 4].copy_from_slice(p);
                }
            })?;
            offset += len;
        }
    }
    Ok(RgbaImage {
        width: h.width,
        height: h.height,
        pixels: out,
    })
}

/// Undoes the per-row filters in place, handing each finished row to `emit`.
fn unfilter_rows(
    h: &Header,
    raw: &mut [u8],
    width: usize,
    height: usize,
    mut emit: impl FnMut(usize, &[u8]),
) -> Result<(), ImageError> {
    let rb = h.row_bytes(width);
    let stride = rb + 1;
    let bpp = h.filter_bpp();
    let zero = vec![0u8; rb];
    for y in 0..height {
        let (before, rest) = raw.split_at_mut(y * stride);
        let prev: &[u8] = if y == 0 {
            &zero
        } else {
            &before[(y - 1) * stride + 1..]
        };
        let (filter, cur) = rest[..stride]
            .split_first_mut()
            .expect("rows are at least one byte");
        unfilter(*filter, cur, prev, bpp)?;
        emit(y, cur);
    }
    Ok(())
}

fn unfilter(filter: u8, cur: &mut [u8], prev: &[u8], bpp: usize) -> Result<(), ImageError> {
    let prev = &prev[..cur.len()];
    match filter {
        0 => {}
        2 => {
            for (c, &p) in cur.iter_mut().zip(prev) {
                *c = c.wrapping_add(p);
            }
        }
        1 | 3 | 4 => match bpp {
            1 => unfilter_px::<1>(filter, cur, prev),
            2 => unfilter_px::<2>(filter, cur, prev),
            3 if filter == 4 => paeth_rgb(cur, prev),
            3 => unfilter_px::<3>(filter, cur, prev),
            4 => unfilter_px::<4>(filter, cur, prev),
            6 => unfilter_px::<6>(filter, cur, prev),
            _ => unfilter_px::<8>(filter, cur, prev),
        },
        _ => return Err(ImageError::Invalid("unknown PNG filter")),
    }
    Ok(())
}

/// Sub, Average and Paeth, a pixel at a time with the left and upper-left
/// pixels held in registers (instead of re-reading bytes just written).
/// Rows are always a whole number of `N`-byte pixels.
fn unfilter_px<const N: usize>(filter: u8, cur: &mut [u8], prev: &[u8]) {
    let mut a = [0u8; N];
    let mut c = [0u8; N];
    let pixels = cur
        .as_chunks_mut::<N>()
        .0
        .iter_mut()
        .zip(prev.as_chunks::<N>().0);
    match filter {
        1 => {
            for (px, _) in pixels {
                for k in 0..N {
                    a[k] = px[k].wrapping_add(a[k]);
                    px[k] = a[k];
                }
            }
        }
        3 => {
            for (px, up) in pixels {
                for k in 0..N {
                    a[k] = px[k].wrapping_add(((u16::from(a[k]) + u16::from(up[k])) >> 1) as u8);
                    px[k] = a[k];
                }
            }
        }
        _ => {
            for (px, up) in pixels {
                for k in 0..N {
                    let b = up[k];
                    a[k] = px[k].wrapping_add(paeth(a[k], b, c[k]));
                    c[k] = b;
                    px[k] = a[k];
                }
            }
        }
    }
}

/// Paeth for 3-byte pixels with each channel in its own register: the
/// generic form gets vectorized awkwardly (2 + 1 lanes) and runs half as fast.
fn paeth_rgb(cur: &mut [u8], prev: &[u8]) {
    #[inline(always)]
    fn predict(a: u32, b: u32, c: u32) -> u32 {
        let pa = (b as i32 - c as i32).unsigned_abs();
        let pb = (a as i32 - c as i32).unsigned_abs();
        let pc = (a as i32 + b as i32 - 2 * c as i32).unsigned_abs();
        let (ab, pab) = if pb < pa { (b, pb) } else { (a, pa) };
        if pc < pab { c } else { ab }
    }
    let (mut a0, mut a1, mut a2, mut c0, mut c1, mut c2) = (0u32, 0, 0, 0, 0, 0);
    for (px, up) in cur
        .as_chunks_mut::<3>()
        .0
        .iter_mut()
        .zip(prev.as_chunks::<3>().0)
    {
        let (b0, b1, b2) = (u32::from(up[0]), u32::from(up[1]), u32::from(up[2]));
        a0 = (u32::from(px[0]) + predict(a0, b0, c0)) & 0xFF;
        a1 = (u32::from(px[1]) + predict(a1, b1, c1)) & 0xFF;
        a2 = (u32::from(px[2]) + predict(a2, b2, c2)) & 0xFF;
        px[0] = a0 as u8;
        px[1] = a1 as u8;
        px[2] = a2 as u8;
        (c0, c1, c2) = (b0, b1, b2);
    }
}

#[inline(always)]
fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let (ia, ib, ic) = (i16::from(a), i16::from(b), i16::from(c));
    let pa = (ib - ic).abs();
    let pb = (ia - ic).abs();
    let pc = (ia + ib - 2 * ic).abs();
    // Branch-free form of the spec's "a if pa <= pb, pc; else b if pb <= pc; else c".
    let (ab, pab) = if pb < pa { (b, pb) } else { (a, pa) };
    if pc < pab { c } else { ab }
}

/// A 16-bit sample rounded to 8 bits.
#[inline(always)]
fn s16(hi: u8, lo: u8) -> u8 {
    (((u32::from(hi) << 8 | u32::from(lo)) * 255 + 32767) / 65535) as u8
}

/// Unpacks sample `x` from a row of 1-, 2-, 4- or 8-bit samples.
#[inline(always)]
fn sample(row: &[u8], x: usize, depth: u8) -> u8 {
    let bit = x * usize::from(depth);
    let shift = 8 - usize::from(depth) - bit % 8;
    (row[bit / 8] >> shift) & ((1u16 << depth) - 1) as u8
}

/// Converts one unfiltered row to RGBA8.
fn expand_row(
    h: &Header,
    row: &[u8],
    width: usize,
    palette: &[[u8; 4]],
    key: ColorKey,
    out: &mut [u8],
) {
    let out = &mut out[..width * 4];
    let px = out.as_chunks_mut::<4>().0.iter_mut();
    match (h.color_type, h.bit_depth) {
        (6, 8) => out.copy_from_slice(&row[..width * 4]),
        (6, _) => {
            for (o, s) in px.zip(row.as_chunks::<8>().0) {
                o.copy_from_slice(&[
                    s16(s[0], s[1]),
                    s16(s[2], s[3]),
                    s16(s[4], s[5]),
                    s16(s[6], s[7]),
                ]);
            }
        }
        (2, 8) if key.is_none() => {
            for (o, s) in px.zip(row.as_chunks::<3>().0) {
                o.copy_from_slice(&[s[0], s[1], s[2], 255]);
            }
        }
        (2, 8) => {
            for (o, s) in px.zip(row.as_chunks::<3>().0) {
                let a = if key == Some([s[0].into(), s[1].into(), s[2].into()]) {
                    0
                } else {
                    255
                };
                o.copy_from_slice(&[s[0], s[1], s[2], a]);
            }
        }
        (2, _) => {
            for (o, s) in px.zip(row.as_chunks::<6>().0) {
                let v = [0, 2, 4].map(|i| u16::from_be_bytes([s[i], s[i + 1]]));
                let a = if key == Some(v) { 0 } else { 255 };
                o.copy_from_slice(&[s16(s[0], s[1]), s16(s[2], s[3]), s16(s[4], s[5]), a]);
            }
        }
        (4, 8) => {
            for (o, s) in px.zip(row.as_chunks::<2>().0) {
                o.copy_from_slice(&[s[0], s[0], s[0], s[1]]);
            }
        }
        (4, _) => {
            for (o, s) in px.zip(row.as_chunks::<4>().0) {
                let g = s16(s[0], s[1]);
                o.copy_from_slice(&[g, g, g, s16(s[2], s[3])]);
            }
        }
        (0, 16) => {
            for (o, s) in px.zip(row.as_chunks::<2>().0) {
                let g = s16(s[0], s[1]);
                let a = if key.map(|k| k[0]) == Some(u16::from_be_bytes([s[0], s[1]])) {
                    0
                } else {
                    255
                };
                o.copy_from_slice(&[g, g, g, a]);
            }
        }
        (0, depth) => {
            let scale = 255 / ((1u16 << depth) - 1) as u8;
            let key = key.map(|k| k[0]);
            for (x, o) in px.enumerate() {
                let v = sample(row, x, depth);
                let g = v * scale;
                let a = if key == Some(u16::from(v)) { 0 } else { 255 };
                o.copy_from_slice(&[g, g, g, a]);
            }
        }
        (3, 8) => {
            for (o, &i) in px.zip(row) {
                o.copy_from_slice(palette.get(usize::from(i)).unwrap_or(&[0, 0, 0, 255]));
            }
        }
        (3, depth) => {
            for (x, o) in px.enumerate() {
                let i = sample(row, x, depth);
                o.copy_from_slice(palette.get(usize::from(i)).unwrap_or(&[0, 0, 0, 255]));
            }
        }
        _ => {}
    }
}

/// Encodes 8-bit RGBA (color type 6, as the freedesktop thumbnail spec asks)
/// with the given text chunks. Uses zlib level 4: for thumbnail-sized photos
/// it is about 4x faster than level 6 for files only ~3% larger.
pub fn encode_rgba(img: &RgbaImage, text_chunks: &[(&str, &str)]) -> Vec<u8> {
    encode_rgba_with_level(img, text_chunks, 4)
}

/// Like [`encode_rgba`] with an explicit zlib level (0–9). Keys must be
/// Latin-1 (1–79 characters); text that is not Latin-1 is stored as iTXt.
pub fn encode_rgba_with_level(img: &RgbaImage, text_chunks: &[(&str, &str)], level: u8) -> Vec<u8> {
    let (w, h) = (img.width as usize, img.height as usize);
    let stride = w * 4;
    let zero = vec![0u8; stride];
    let row = |y: usize| {
        img.pixels
            .get(y * stride..(y + 1) * stride)
            .unwrap_or(&zero)
    };
    let mut filtered = Vec::with_capacity((stride + 1) * h);
    let mut cand: [Vec<u8>; 5] = std::array::from_fn(|_| vec![0u8; stride]);
    for y in 0..h {
        let cur = row(y);
        let prev = if y == 0 { &zero[..] } else { row(y - 1) };
        for i in 0..stride {
            let a = if i >= 4 { cur[i - 4] } else { 0 };
            let b = prev[i];
            let c = if i >= 4 { prev[i - 4] } else { 0 };
            let x = cur[i];
            cand[0][i] = x;
            cand[1][i] = x.wrapping_sub(a);
            cand[2][i] = x.wrapping_sub(b);
            cand[3][i] = x.wrapping_sub(((u16::from(a) + u16::from(b)) >> 1) as u8);
            cand[4][i] = x.wrapping_sub(paeth(a, b, c));
        }
        // The classic heuristic: smallest sum of the bytes read as signed.
        let score = |v: &Vec<u8>| {
            v.iter()
                .map(|&b| u32::from((b as i8).unsigned_abs()))
                .sum::<u32>()
        };
        let best = (0..5).min_by_key(|&f| score(&cand[f])).unwrap_or(0);
        filtered.push(best as u8);
        filtered.extend_from_slice(&cand[best]);
    }
    let idat = zlib::zlib_compress(&filtered, level);

    let mut out = Vec::with_capacity(idat.len() + 128);
    out.extend_from_slice(&SIGNATURE);
    let mut ihdr = [0u8; 13];
    ihdr[..4].copy_from_slice(&img.width.to_be_bytes());
    ihdr[4..8].copy_from_slice(&img.height.to_be_bytes());
    ihdr[8] = 8;
    ihdr[9] = 6;
    write_chunk(&mut out, b"IHDR", &ihdr);
    for (key, text) in text_chunks {
        if let Some((ty, body)) = text_chunk(key, text) {
            write_chunk(&mut out, &ty, &body);
        }
    }
    write_chunk(&mut out, b"IDAT", &idat);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

fn write_chunk(out: &mut Vec<u8>, ty: &[u8; 4], body: &[u8]) {
    out.extend_from_slice(&(body.len() as u32).to_be_bytes());
    let start = out.len();
    out.extend_from_slice(ty);
    out.extend_from_slice(body);
    let crc = zlib::crc32(&out[start..]);
    out.extend_from_slice(&crc.to_be_bytes());
}

fn to_latin1(s: &str) -> Option<Vec<u8>> {
    s.chars().map(|c| u8::try_from(u32::from(c)).ok()).collect()
}

fn from_latin1(b: &[u8]) -> String {
    b.iter().map(|&c| char::from(c)).collect()
}

fn text_chunk(key: &str, text: &str) -> Option<([u8; 4], Vec<u8>)> {
    let mut body = to_latin1(key)?;
    if body.is_empty() || body.contains(&0) {
        return None;
    }
    body.truncate(79);
    body.push(0);
    let text: String = text.chars().filter(|&c| c != '\0').collect();
    if let Some(t) = to_latin1(&text) {
        body.extend_from_slice(&t);
        Some((*b"tEXt", body))
    } else {
        // Uncompressed, no language tag, no translated keyword.
        body.extend_from_slice(&[0, 0, 0, 0]);
        body.extend_from_slice(text.as_bytes());
        Some((*b"iTXt", body))
    }
}

/// All tEXt, zTXt and iTXt key/value pairs, without decoding any pixels.
pub fn read_text_chunks(data: &[u8]) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if data.len() < 8 || data[..8] != SIGNATURE {
        return out;
    }
    let split = |b: &[u8]| b.iter().position(|&c| c == 0).map(|z| (z, z + 1));
    for chunk in Chunks::new(data) {
        let Ok((ty, body)) = chunk else { break };
        match &ty {
            b"tEXt" => {
                if let Some((z, rest)) = split(body) {
                    out.push((from_latin1(&body[..z]), from_latin1(&body[rest..])));
                }
            }
            b"zTXt" => {
                if let Some((z, rest)) = split(body)
                    && body.get(rest) == Some(&0)
                    && let Ok(t) = zlib::zlib_decompress_limited(&body[rest + 1..], 1 << 20)
                {
                    out.push((from_latin1(&body[..z]), from_latin1(&t)));
                }
            }
            b"iTXt" => {
                let Some((z, rest)) = split(body) else {
                    continue;
                };
                let (Some(&compressed), Some(_method)) = (body.get(rest), body.get(rest + 1))
                else {
                    continue;
                };
                let after_flags = &body[rest + 2..];
                let Some((lang_end, _)) = split(after_flags) else {
                    continue;
                };
                let after_lang = &after_flags[lang_end + 1..];
                let Some((trans_end, _)) = split(after_lang) else {
                    continue;
                };
                let raw = &after_lang[trans_end + 1..];
                let text = if compressed == 1 {
                    match zlib::zlib_decompress_limited(raw, 1 << 20) {
                        Ok(t) => String::from_utf8_lossy(&t).into_owned(),
                        Err(_) => continue,
                    }
                } else {
                    String::from_utf8_lossy(raw).into_owned()
                };
                out.push((from_latin1(&body[..z]), text));
            }
            b"IEND" => break,
            _ => {}
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn gradient(w: u32, h: u32) -> RgbaImage {
        let mut px = Vec::new();
        for y in 0..h {
            for x in 0..w {
                px.extend_from_slice(&[
                    (x * 7) as u8,
                    (y * 5) as u8,
                    ((x + y) * 3) as u8,
                    (x * y % 256) as u8,
                ]);
            }
        }
        RgbaImage::from_pixels(w, h, px).unwrap()
    }

    #[test]
    fn round_trip_with_text() {
        let img = gradient(37, 23);
        let text = [
            ("Thumb::URI", "file:///home/ruby/Pictures/caf%C3%A9.png"),
            ("Thumb::MTime", "1700000000"),
            ("Comment", "snow ❄ man"),
        ];
        for level in [0, 1, 6, 9] {
            let png = encode_rgba_with_level(&img, &text, level);
            assert_eq!(decode(&png).unwrap(), img);
            let got = read_text_chunks(&png);
            assert_eq!(got.len(), 3);
            assert_eq!(
                got[0],
                (
                    "Thumb::URI".into(),
                    "file:///home/ruby/Pictures/caf%C3%A9.png".into()
                )
            );
            assert_eq!(got[2].1, "snow ❄ man");
        }
        let i = info(&encode_rgba(&img, &[])).unwrap();
        assert_eq!(
            (i.width, i.height, i.has_alpha, i.frame_count),
            (37, 23, true, Some(1))
        );
    }

    #[test]
    fn one_pixel() {
        let img = RgbaImage::from_pixels(1, 1, vec![1, 2, 3, 4]).unwrap();
        assert_eq!(decode(&encode_rgba(&img, &[])).unwrap(), img);
    }

    #[test]
    fn sixteen_bit_rounding() {
        assert_eq!(s16(0, 0), 0);
        assert_eq!(s16(0xFF, 0xFF), 255);
        assert_eq!(s16(0x80, 0x00), 128);
        assert_eq!(s16(0x00, 0x80), 0);
        assert_eq!(s16(0x00, 0x81), 1);
    }
}
