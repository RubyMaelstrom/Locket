//! Inverse DCTs: libjpeg's accurate integer 8x8 transform ("islow") and its reduced
//! 4x4, 2x2 and 1x1 variants for decoding at 1/2, 1/4 and 1/8 scale.
//!
//! Inputs are quantized coefficients in natural order plus their quantization table,
//! as in libjpeg. The 8x8 transform works on all eight columns (then rows) at once in
//! 32-bit lanes so it vectorizes; like libjpeg-turbo's SIMD code it is exact for every
//! valid JPEG, and wrapping arithmetic keeps corrupt input from doing anything worse
//! than producing odd pixels. The reduced transforms use 64-bit scalars.

const CONST_BITS: u32 = 13;
const PASS1_BITS: u32 = 2;

const FIX_0_211164243: i64 = 1730;
const FIX_0_298631336: i32 = 2446;
const FIX_0_390180644: i32 = 3196;
const FIX_0_509795579: i64 = 4176;
const FIX_0_541196100: i32 = 4433;
const FIX_0_601344887: i64 = 4926;
const FIX_0_720959822: i64 = 5906;
const FIX_0_765366865: i32 = 6270;
const FIX_0_850430095: i64 = 6967;
const FIX_0_899976223: i32 = 7373;
const FIX_1_061594337: i64 = 8697;
const FIX_1_175875602: i32 = 9633;
const FIX_1_272758580: i64 = 10426;
const FIX_1_451774981: i64 = 11893;
const FIX_1_501321110: i32 = 12299;
const FIX_1_847759065: i32 = 15137;
const FIX_1_961570560: i32 = 16069;
const FIX_2_053119869: i32 = 16819;
const FIX_2_172734803: i64 = 17799;
const FIX_2_562915447: i32 = 20995;
const FIX_3_072711026: i32 = 25172;
const FIX_3_624509785: i64 = 29692;

/// Rounding right shift.
#[inline(always)]
fn descale(x: i64, n: u32) -> i64 {
    (x + (1 << (n - 1))) >> n
}

/// Level shift and clamp to a sample.
#[inline(always)]
fn sample(x: i64) -> u8 {
    (x + 128).clamp(0, 255) as u8
}

#[inline(always)]
fn dequant(c: &[i16; 64], q: &[u16; 64], i: usize) -> i64 {
    c[i] as i64 * q[i] as i64
}

/// The output sample of a block whose only nonzero coefficient is DC. Identical to
/// what every transform size produces for such a block.
#[inline(always)]
pub(crate) fn dc_value(dc: i16, q: u16) -> u8 {
    sample(descale(
        (dc as i64 * q as i64) << PASS1_BITS,
        PASS1_BITS + 3,
    ))
}

/// One 8-point islow pass over eight independent lanes: `x[k][lane]` is coefficient
/// k of each lane; writes output sample k of each lane to `out[k][lane]`, descaled by
/// `shift`. Written as a loop over lanes with a straight-line body so that LLVM turns
/// it into SIMD arithmetic on all lanes at once.
#[inline(always)]
fn islow_pass(x: &[[i32; 8]; 8], out: &mut [[i32; 8]; 8], shift: u32) {
    let round = 1i32 << (shift - 1);
    for l in 0..8 {
        let [x0, x1, x2, x3, x4, x5, x6, x7] = [
            x[0][l], x[1][l], x[2][l], x[3][l], x[4][l], x[5][l], x[6][l], x[7][l],
        ];
        // Even part.
        let z1 = x2.wrapping_add(x6).wrapping_mul(FIX_0_541196100);
        let t2 = z1.wrapping_add(x6.wrapping_mul(-FIX_1_847759065));
        let t3 = z1.wrapping_add(x2.wrapping_mul(FIX_0_765366865));
        let t0 = x0.wrapping_add(x4).wrapping_shl(CONST_BITS);
        let t1 = x0.wrapping_sub(x4).wrapping_shl(CONST_BITS);
        let (t10, t13) = (t0.wrapping_add(t3), t0.wrapping_sub(t3));
        let (t11, t12) = (t1.wrapping_add(t2), t1.wrapping_sub(t2));
        // Odd part.
        let z5 = x7
            .wrapping_add(x3)
            .wrapping_add(x5)
            .wrapping_add(x1)
            .wrapping_mul(FIX_1_175875602);
        let z1 = x7.wrapping_add(x1).wrapping_mul(-FIX_0_899976223);
        let z2 = x5.wrapping_add(x3).wrapping_mul(-FIX_2_562915447);
        let z3 = x7
            .wrapping_add(x3)
            .wrapping_mul(-FIX_1_961570560)
            .wrapping_add(z5);
        let z4 = x5
            .wrapping_add(x1)
            .wrapping_mul(-FIX_0_390180644)
            .wrapping_add(z5);
        let o0 = x7
            .wrapping_mul(FIX_0_298631336)
            .wrapping_add(z1)
            .wrapping_add(z3);
        let o1 = x5
            .wrapping_mul(FIX_2_053119869)
            .wrapping_add(z2)
            .wrapping_add(z4);
        let o2 = x3
            .wrapping_mul(FIX_3_072711026)
            .wrapping_add(z2)
            .wrapping_add(z3);
        let o3 = x1
            .wrapping_mul(FIX_1_501321110)
            .wrapping_add(z1)
            .wrapping_add(z4);
        let d = |v: i32| v.wrapping_add(round) >> shift;
        out[0][l] = d(t10.wrapping_add(o3));
        out[7][l] = d(t10.wrapping_sub(o3));
        out[1][l] = d(t11.wrapping_add(o2));
        out[6][l] = d(t11.wrapping_sub(o2));
        out[2][l] = d(t12.wrapping_add(o1));
        out[5][l] = d(t12.wrapping_sub(o1));
        out[3][l] = d(t13.wrapping_add(o0));
        out[4][l] = d(t13.wrapping_sub(o0));
    }
}

#[inline(always)]
fn transpose(m: &[[i32; 8]; 8]) -> [[i32; 8]; 8] {
    let mut t = [[0; 8]; 8];
    for (r, row) in m.iter().enumerate() {
        for (c, &v) in row.iter().enumerate() {
            t[c][r] = v;
        }
    }
    t
}

/// Full-size 8x8 inverse DCT into `out` (8 rows of `stride` bytes).
pub(crate) fn idct8(c: &[i16; 64], q: &[u16; 64], out: &mut [u8], stride: usize) {
    let mut x = [[0i32; 8]; 8];
    for (r, row) in x.iter_mut().enumerate() {
        for (i, v) in row.iter_mut().enumerate() {
            *v = (c[r * 8 + i] as i32).wrapping_mul(q[r * 8 + i] as i32);
        }
    }
    // Pass 1 transforms columns (lanes = columns), pass 2 rows (lanes = rows).
    let mut cols = [[0i32; 8]; 8];
    islow_pass(&x, &mut cols, CONST_BITS - PASS1_BITS);
    let mut px = [[0i32; 8]; 8];
    islow_pass(&transpose(&cols), &mut px, CONST_BITS + PASS1_BITS + 3);
    for (src, dst) in transpose(&px).iter().zip(out.chunks_mut(stride)) {
        for (o, &v) in dst[..8].iter_mut().zip(src) {
            *o = v.wrapping_add(128).clamp(0, 255) as u8;
        }
    }
}

/// The odd part of the 4-point output transform (libjpeg's jidctred.c).
#[inline(always)]
fn odd4(i7: i64, i5: i64, i3: i64, i1: i64) -> (i64, i64) {
    let t0 =
        i7 * -FIX_0_211164243 + i5 * FIX_1_451774981 + i3 * -FIX_2_172734803 + i1 * FIX_1_061594337;
    let t2 = i7 * -FIX_0_509795579
        + i5 * -FIX_0_601344887
        + i3 * FIX_0_899976223 as i64
        + i1 * FIX_2_562915447 as i64;
    (t0, t2)
}

/// Reduced 4x4 inverse DCT (1/2 scale).
pub(crate) fn idct4(c: &[i16; 64], q: &[u16; 64], out: &mut [u8], stride: usize) {
    let mut ws = [0i64; 32];
    for col in 0..8 {
        if col == 4 {
            continue; // the second pass never reads column 4
        }
        let x = |r: usize| dequant(c, q, r * 8 + col);
        if [1, 2, 3, 5, 6, 7].iter().all(|&r| c[r * 8 + col] == 0) {
            let dc = x(0) << PASS1_BITS;
            for r in 0..4 {
                ws[r * 8 + col] = dc;
            }
            continue;
        }
        let t0 = x(0) << (CONST_BITS + 1);
        let t2 = x(2) * FIX_1_847759065 as i64 + x(6) * -(FIX_0_765366865 as i64);
        let (t10, t12) = (t0 + t2, t0 - t2);
        let (o0, o2) = odd4(x(7), x(5), x(3), x(1));
        let n = CONST_BITS - PASS1_BITS + 1;
        ws[col] = descale(t10 + o2, n);
        ws[3 * 8 + col] = descale(t10 - o2, n);
        ws[8 + col] = descale(t12 + o0, n);
        ws[2 * 8 + col] = descale(t12 - o0, n);
    }
    for (w, row) in ws.as_chunks::<8>().0.iter().zip(out.chunks_mut(stride)) {
        let o = &mut row[..4];
        if w[1] == 0 && w[2] == 0 && w[3] == 0 && w[5] == 0 && w[6] == 0 && w[7] == 0 {
            o.fill(sample(descale(w[0], PASS1_BITS + 3)));
            continue;
        }
        let t0 = w[0] << (CONST_BITS + 1);
        let t2 = w[2] * FIX_1_847759065 as i64 + w[6] * -(FIX_0_765366865 as i64);
        let (t10, t12) = (t0 + t2, t0 - t2);
        let (o0, o2) = odd4(w[7], w[5], w[3], w[1]);
        let n = CONST_BITS + PASS1_BITS + 3 + 1;
        o[0] = sample(descale(t10 + o2, n));
        o[3] = sample(descale(t10 - o2, n));
        o[1] = sample(descale(t12 + o0, n));
        o[2] = sample(descale(t12 - o0, n));
    }
}

#[inline(always)]
fn odd2(i7: i64, i5: i64, i3: i64, i1: i64) -> i64 {
    i7 * -FIX_0_720959822 + i5 * FIX_0_850430095 + i3 * -FIX_1_272758580 + i1 * FIX_3_624509785
}

/// Reduced 2x2 inverse DCT (1/4 scale).
pub(crate) fn idct2(c: &[i16; 64], q: &[u16; 64], out: &mut [u8], stride: usize) {
    let mut ws = [0i64; 16];
    for col in [0, 1, 3, 5, 7] {
        let x = |r: usize| dequant(c, q, r * 8 + col);
        if [1, 3, 5, 7].iter().all(|&r| c[r * 8 + col] == 0) {
            let dc = x(0) << PASS1_BITS;
            ws[col] = dc;
            ws[8 + col] = dc;
            continue;
        }
        let t10 = x(0) << (CONST_BITS + 2);
        let t0 = odd2(x(7), x(5), x(3), x(1));
        let n = CONST_BITS - PASS1_BITS + 2;
        ws[col] = descale(t10 + t0, n);
        ws[8 + col] = descale(t10 - t0, n);
    }
    for (w, row) in ws.as_chunks::<8>().0.iter().zip(out.chunks_mut(stride)) {
        let o = &mut row[..2];
        if w[1] == 0 && w[3] == 0 && w[5] == 0 && w[7] == 0 {
            o.fill(sample(descale(w[0], PASS1_BITS + 3)));
            continue;
        }
        let t10 = w[0] << (CONST_BITS + 2);
        let t0 = odd2(w[7], w[5], w[3], w[1]);
        let n = CONST_BITS + PASS1_BITS + 3 + 2;
        o[0] = sample(descale(t10 + t0, n));
        o[1] = sample(descale(t10 - t0, n));
    }
}

/// Writes an `n`x`n` block of a single value.
#[inline(always)]
pub(crate) fn fill(out: &mut [u8], stride: usize, n: usize, v: u8) {
    match n {
        1 => out[0] = v,
        2 => {
            out[..2].copy_from_slice(&[v; 2]);
            out[stride..stride + 2].copy_from_slice(&[v; 2]);
        }
        4 => {
            for r in 0..4 {
                out[r * stride..r * stride + 4].copy_from_slice(&[v; 4]);
            }
        }
        _ => {
            for r in 0..8 {
                out[r * stride..r * stride + 8].copy_from_slice(&[v; 8]);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// libjpeg's scalar islow in 64-bit arithmetic, the reference for `idct8`.
    fn islow_scalar(input: &[i64; 64]) -> [u8; 64] {
        let mut ws = [0i64; 64];
        let k = |v: i32| v as i64;
        let pass = |x: [i64; 8], shift: u32| -> [i64; 8] {
            let z1 = (x[2] + x[6]) * k(FIX_0_541196100);
            let t2 = z1 + x[6] * -k(FIX_1_847759065);
            let t3 = z1 + x[2] * k(FIX_0_765366865);
            let t0 = (x[0] + x[4]) << CONST_BITS;
            let t1 = (x[0] - x[4]) << CONST_BITS;
            let (t10, t13, t11, t12) = (t0 + t3, t0 - t3, t1 + t2, t1 - t2);
            let (i7, i5, i3, i1) = (x[7], x[5], x[3], x[1]);
            let z5 = (i7 + i3 + i5 + i1) * k(FIX_1_175875602);
            let z1 = (i7 + i1) * -k(FIX_0_899976223);
            let z2 = (i5 + i3) * -k(FIX_2_562915447);
            let z3 = (i7 + i3) * -k(FIX_1_961570560) + z5;
            let z4 = (i5 + i1) * -k(FIX_0_390180644) + z5;
            let o0 = i7 * k(FIX_0_298631336) + z1 + z3;
            let o1 = i5 * k(FIX_2_053119869) + z2 + z4;
            let o2 = i3 * k(FIX_3_072711026) + z2 + z3;
            let o3 = i1 * k(FIX_1_501321110) + z1 + z4;
            [
                t10 + o3,
                t11 + o2,
                t12 + o1,
                t13 + o0,
                t13 - o0,
                t12 - o1,
                t11 - o2,
                t10 - o3,
            ]
            .map(|v| descale(v, shift))
        };
        for col in 0..8 {
            let out = pass(
                std::array::from_fn(|r| input[r * 8 + col]),
                CONST_BITS - PASS1_BITS,
            );
            for r in 0..8 {
                ws[r * 8 + col] = out[r];
            }
        }
        let mut px = [0u8; 64];
        for r in 0..8 {
            let out = pass(
                std::array::from_fn(|c| ws[r * 8 + c]),
                CONST_BITS + PASS1_BITS + 3,
            );
            for c in 0..8 {
                px[r * 8 + c] = sample(out[c]);
            }
        }
        px
    }

    fn lcg(seed: &mut u32) -> u32 {
        *seed = seed.wrapping_mul(1103515245).wrapping_add(12345);
        *seed >> 16
    }

    #[test]
    fn idct8_matches_scalar_islow() {
        let mut seed = 99;
        for round in 0..2000 {
            let mut c = [0i16; 64];
            let mut q = [1u16; 64];
            for i in 0..64 {
                q[i] = 1 + (lcg(&mut seed) % if round % 2 == 0 { 8 } else { 60 }) as u16;
                // Mostly low frequencies, like real data; values stay in the valid range.
                let limit = if i < 10 {
                    1024
                } else if i < 30 {
                    200
                } else {
                    40
                };
                if !lcg(&mut seed).is_multiple_of(3) || i == 0 {
                    c[i] = ((lcg(&mut seed) % (2 * limit + 1)) as i32 - limit as i32) as i16
                        / q[i] as i16;
                }
            }
            let mut out = [0u8; 64];
            idct8(&c, &q, &mut out, 8);
            let deq: [i64; 64] = std::array::from_fn(|i| c[i] as i64 * q[i] as i64);
            assert_eq!(out, islow_scalar(&deq), "round {round}");
        }
    }

    /// Straightforward floating-point IDCT.
    fn reference(input: &[i32; 64]) -> [f64; 64] {
        let mut out = [0f64; 64];
        let c = |u: usize| {
            if u == 0 {
                std::f64::consts::FRAC_1_SQRT_2
            } else {
                1.0
            }
        };
        for y in 0..8 {
            for x in 0..8 {
                let mut s = 0.0;
                for v in 0..8 {
                    for u in 0..8 {
                        s += c(u)
                            * c(v)
                            * input[v * 8 + u] as f64
                            * (((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0).cos()
                            * (((2 * y + 1) * v) as f64 * std::f64::consts::PI / 16.0).cos();
                    }
                }
                out[y * 8 + x] = s / 4.0 + 128.0;
            }
        }
        out
    }

    #[test]
    fn idct8_is_accurate() {
        let mut seed = 12345;
        for _ in 0..200 {
            let mut c = [0i16; 64];
            for (i, v) in c.iter_mut().enumerate() {
                let r = (lcg(&mut seed) % 64) as i16 - 32;
                *v = if i < 20 {
                    r * 4
                } else if seed % 7 == 0 {
                    r
                } else {
                    0
                };
            }
            let mut out = [0u8; 64];
            idct8(&c, &[1; 64], &mut out, 8);
            let reference = reference(&c.map(|v| v as i32));
            for (o, r) in out.iter().zip(reference) {
                assert!((*o as f64 - r.clamp(0.0, 255.0)).abs() <= 1.0, "{o} vs {r}");
            }
        }
    }

    #[test]
    fn dc_value_matches_full_transforms() {
        for dc in [-1100i16, -1024, -77, -4, -3, 0, 3, 4, 5, 333, 1016, 1300] {
            let mut c = [0i16; 64];
            c[0] = dc;
            let q = [1u16; 64];
            let v = dc_value(dc, 1);
            for n in [8, 4, 2] {
                let mut out = [0u8; 64];
                match n {
                    8 => idct8(&c, &q, &mut out, 8),
                    4 => idct4(&c, &q, &mut out, 8),
                    _ => idct2(&c, &q, &mut out, 8),
                }
                for r in 0..n {
                    assert!(
                        out[r * 8..r * 8 + n].iter().all(|&o| o == v),
                        "dc {dc} size {n}"
                    );
                }
            }
        }
    }

    #[test]
    fn idct4_approximates_block_averages() {
        // A smooth gradient: the 4x4 output should be close to 2x2 averages.
        let mut pixels = [0f64; 64];
        for y in 0..8 {
            for x in 0..8 {
                pixels[y * 8 + x] = (x * 9 + y * 5) as f64 - 60.0;
            }
        }
        let mut c = [0i16; 64];
        let cu = |u: usize| {
            if u == 0 {
                std::f64::consts::FRAC_1_SQRT_2
            } else {
                1.0
            }
        };
        for v in 0..8 {
            for u in 0..8 {
                let mut s = 0.0;
                for y in 0..8 {
                    for x in 0..8 {
                        s += pixels[y * 8 + x]
                            * (((2 * x + 1) * u) as f64 * std::f64::consts::PI / 16.0).cos()
                            * (((2 * y + 1) * v) as f64 * std::f64::consts::PI / 16.0).cos();
                    }
                }
                c[v * 8 + u] = (s * cu(u) * cu(v) / 4.0).round() as i16;
            }
        }
        let mut out = [0u8; 64];
        idct4(&c, &[1; 64], &mut out, 8);
        for y in 0..4 {
            for x in 0..4 {
                let avg = [(0, 0), (0, 1), (1, 0), (1, 1)]
                    .iter()
                    .map(|&(dy, dx)| pixels[(2 * y + dy) * 8 + 2 * x + dx])
                    .sum::<f64>()
                    / 4.0
                    + 128.0;
                assert!((out[y * 8 + x] as f64 - avg).abs() <= 2.0);
            }
        }
    }
}
