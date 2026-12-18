//! The small, decode-only system WebP ABI. The external RGBA buffer and
//! decoder-side scaling avoid allocating a second full-sized pixel plane.
use crate::geometry::Size;
use rf_image::RgbaImage;

#[repr(C)]
#[derive(Clone, Copy)]
struct Rgba {
    data: *mut u8,
    stride: i32,
    len: usize,
}
#[repr(C)]
union Planes {
    rgba: Rgba,
    // Four pointers, four int strides, four size_t lengths.
    yuva: [usize; 10],
}
#[repr(C)]
struct Buffer {
    space: i32,
    width: i32,
    height: i32,
    external: i32,
    planes: Planes,
    pad: [u32; 4],
    private: *mut u8,
}
#[repr(C)]
struct Config {
    features: [i32; 10],
    output: Buffer,
    filtering: i32,
    upsampling: i32,
    crop: i32,
    crop_rect: [i32; 4],
    scaling: i32,
    width: i32,
    height: i32,
    threads: i32,
    dither: i32,
    flip: i32,
    alpha_dither: i32,
    pad: [u32; 5],
}

#[cfg_attr(not(feature = "webp-full"), link(name = "webpdecoder"))]
#[cfg_attr(feature = "webp-full", link(name = "webp"))]
unsafe extern "C" {
    fn WebPGetInfo(data: *const u8, len: usize, w: *mut i32, h: *mut i32) -> i32;
    fn WebPInitDecoderConfigInternal(config: *mut Config, abi: i32) -> i32;
    fn WebPDecode(data: *const u8, len: usize, config: *mut Config) -> i32;
    fn WebPFreeDecBuffer(buffer: *mut Buffer);
}

pub fn size(bytes: &[u8]) -> Result<Size, String> {
    let (mut w, mut h) = (0, 0);
    // SAFETY: the slice stays alive and both output integers are writable.
    if unsafe { WebPGetInfo(bytes.as_ptr(), bytes.len(), &mut w, &mut h) } == 0 || w <= 0 || h <= 0
    {
        return Err("Invalid WebP header".into());
    }
    Ok(Size::new(w as u32, h as u32))
}

/// Animated WebP uses a sequence of independently coded frame rectangles.
/// A still viewer needs just the first one. Decode that rectangle onto the
/// transparent logical canvas, without linking the animation/demux library.
fn poster(bytes: &[u8], original: Size, output: Size) -> Result<RgbaImage, String> {
    let mut rest = bytes.get(12..).ok_or("Missing WebP header")?;
    while rest.len() >= 8 {
        let len = u32::from_le_bytes(rest[4..8].try_into().unwrap()) as usize;
        let data = rest.get(8..8 + len).ok_or("Truncated WebP chunk")?;
        if &rest[..4] == b"ANMF" {
            let header = data.get(..16).ok_or("Truncated WebP frame")?;
            let field = |i: usize| u32::from_le_bytes([header[i], header[i + 1], header[i + 2], 0]);
            let (x, y) = (field(0) * 2, field(3) * 2);
            let frame = Size::new(field(6) + 1, field(9) + 1);
            if x + frame.w > original.w || y + frame.h > original.h {
                return Err("WebP frame exceeds canvas".into());
            }
            // libwebp accepts a bare VP8, VP8L or ALPH + VP8 sequence.
            // Borrow it from the original buffer, including the chunk header.
            let image = &data[16..];
            if !matches!(image.get(..4), Some(b"ALPH" | b"VP8 " | b"VP8L")) {
                return Err("Invalid WebP frame contents".into());
            }
            if size(image)? != frame {
                return Err("WebP frame dimensions disagree".into());
            }
            if frame == original {
                return decode_still(image, frame, output);
            }
            let sx = |t| ((u64::from(t) * u64::from(output.w)) / u64::from(original.w)) as u32;
            let sy = |t| ((u64::from(t) * u64::from(output.h)) / u64::from(original.h)) as u32;
            let scaled = Size::new(
                (sx(x + frame.w) - sx(x)).max(1),
                (sy(y + frame.h) - sy(y)).max(1),
            );
            let decoded = decode_still(image, frame, scaled)?;
            let mut canvas = RgbaImage::new(output.w, output.h).map_err(|e| e.to_string())?;
            let stride = output.w as usize * 4;
            let x = sx(x) as usize * 4;
            for (src, dest) in decoded
                .pixels
                .chunks_exact(scaled.w as usize * 4)
                .zip(canvas.pixels.chunks_exact_mut(stride).skip(sy(y) as usize))
            {
                dest[x..x + src.len()].copy_from_slice(src);
            }
            return Ok(canvas);
        }
        rest = rest.get(8 + len + len % 2..).unwrap_or_default();
    }
    Err("Missing WebP frame".into())
}

pub fn decode(bytes: &[u8], original: Size, output: Size) -> Result<RgbaImage, String> {
    if bytes.get(12..16) == Some(b"VP8X") && bytes.get(20).is_some_and(|flags| flags & 2 != 0) {
        poster(bytes, original, output)
    } else {
        decode_still(bytes, original, output)
    }
}

fn decode_still(bytes: &[u8], original: Size, output: Size) -> Result<RgbaImage, String> {
    let mut img = RgbaImage::new(output.w, output.h).map_err(|e| e.to_string())?;
    // SAFETY: the 64-bit WebP 2.x decoder ABI has these exact repr(C)
    // layouts. Init checks the ABI and clears the complete structure.
    let mut config = std::mem::MaybeUninit::<Config>::uninit();
    if unsafe { WebPInitDecoderConfigInternal(config.as_mut_ptr(), 0x0210) } == 0 {
        return Err("Incompatible WebP decoder".into());
    }
    let mut config = unsafe { config.assume_init() };
    config.output.space = 1; // MODE_RGBA
    config.output.external = 1;
    config.output.planes.rgba = Rgba {
        data: img.pixels.as_mut_ptr(),
        stride: output.w as i32 * 4,
        len: img.pixels.len(),
    };
    if output != original {
        config.scaling = 1;
        config.width = output.w as i32;
        config.height = output.h as i32;
    }
    // SAFETY: external output describes the whole owned allocation including
    // stride. Neither allocation can move or be freed during the call.
    let code = unsafe { WebPDecode(bytes.as_ptr(), bytes.len(), &mut config) };
    unsafe { WebPFreeDecBuffer(&mut config.output) };
    if code != 0 {
        return Err(format!("WebP decode failed ({code})"));
    }
    Ok(img)
}

const _: () = {
    assert!(std::mem::size_of::<Buffer>() == 120);
    assert!(std::mem::size_of::<Config>() == 240);
};

#[cfg(test)]
mod tests {
    use super::*;
    // Six manually chosen RGBA pixels, encoded once as VP8L. No encoder
    // or shipped picture is needed to exercise the decoder's external buffer.
    const WEBP: &[u8] = &[
        82, 73, 70, 70, 62, 0, 0, 0, 87, 69, 66, 80, 86, 80, 56, 76, 50, 0, 0, 0, 47, 2, 64, 0, 16,
        47, 64, 144, 109, 211, 249, 19, 156, 246, 26, 2, 129, 36, 151, 253, 25, 39, 200, 182, 233,
        252, 213, 238, 116, 1, 65, 209, 117, 203, 5, 240, 47, 38, 172, 5, 129, 0, 25, 226, 197,
        145, 136, 254, 71, 14,
    ];
    #[test]
    fn rgba_alpha_and_scaled_output() {
        let full = size(WEBP).unwrap();
        assert_eq!(full, Size::new(3, 2));
        let image = decode(WEBP, full, full).unwrap();
        assert_eq!(
            &image.pixels,
            [
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, 255, 255, 0, 255, 34, 153, 204,
                128, 0, 0, 0, 0
            ]
            .as_slice()
        );
        let small = decode(WEBP, full, Size::new(2, 1)).unwrap();
        assert_eq!(small.pixels.len(), 8);
        assert!(small.pixels[7] < 255);
        assert!(decode(&WEBP[..30], full, full).is_err());
    }

    #[test]
    fn animated_container_shows_first_frame_in_place() {
        // A 3 x 2 lossless frame offset two pixels into a 5 x 4 canvas.
        let mut file=b"RIFF\0\0\0\0WEBPVP8X\x0a\0\0\0\x12\0\0\0\x04\0\0\x03\0\0ANIM\x06\0\0\0\0\0\0\0\0\0ANMF".to_vec();
        file.extend_from_slice(&((WEBP.len() + 4) as u32).to_le_bytes());
        let header = file.len();
        file.extend_from_slice(&[1, 0, 0, 1, 0, 0, 2, 0, 0, 1, 0, 0, 100, 0, 0, 0]);
        file.extend_from_slice(&WEBP[12..]);
        let size_bytes = ((file.len() - 8) as u32).to_le_bytes();
        file[4..8].copy_from_slice(&size_bytes);
        let full = size(&file).unwrap();
        assert_eq!(full, Size::new(5, 4));
        let first = decode(&file, full, full).unwrap();
        assert_eq!(&first.pixels[..48], &[0; 48]);
        assert_eq!(&first.pixels[48..52], &[255, 0, 0, 255]);
        file[header] = 20;
        assert!(decode(&file, full, full).is_err());
    }
}
