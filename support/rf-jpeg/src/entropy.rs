//! Huffman decoding of coefficient blocks for sequential and progressive scans.

use crate::huffman::{BitReader, FAST_BITS, FAST_EOB, HuffTable};

/// `ZIGZAG[k]` is the natural (row-major) index of the k-th coefficient in zigzag order.
pub(crate) const ZIGZAG: [u8; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20,
    13, 6, 7, 14, 21, 28, 35, 42, 49, 56, 57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59,
    52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

#[inline(always)]
fn zz(k: usize) -> usize {
    ZIGZAG[k & 63] as usize
}

/// Decodes one block of a sequential scan into quantized coefficients in natural
/// order (`blk` must be zeroed). Returns the zigzag index of the last coefficient
/// written, so 0 means the block holds only a DC term.
#[inline]
pub(crate) fn decode_block(
    rd: &mut BitReader,
    dc: &HuffTable,
    ac: &HuffTable,
    pred: &mut i32,
    blk: &mut [i16; 64],
) -> u8 {
    blk[0] = decode_dc(rd, dc, pred);
    let mut last = 0;
    let mut k = 1;
    while k < 64 {
        rd.ensure(32);
        let f = ac.fast[rd.peek(FAST_BITS) as usize];
        let (run, value) = if f != 0 {
            // Code and magnitude bits resolved by a single lookup.
            rd.consume((f & 15) as u32);
            if f & FAST_EOB != 0 {
                break;
            }
            (((f >> 4) & 15) as usize, (f >> 16) as i16)
        } else {
            let rs = rd.decode(ac) as u32;
            let (run, size) = (rs >> 4, rs & 15);
            if size == 0 {
                if run != 15 {
                    break; // end of block
                }
                (15, 0) // sixteen zeros
            } else {
                (run as usize, rd.receive_extend(size) as i16)
            }
        };
        k += run;
        if k > 63 {
            break; // corrupt: run past the end of the block
        }
        if value != 0 {
            blk[zz(k)] = value;
            last = k;
        }
        k += 1;
    }
    last as u8
}

/// Like `decode_block`, but only the DC coefficient is wanted (decoding at 1/8 scale):
/// AC symbols are parsed and dropped.
#[inline]
pub(crate) fn decode_block_dc(
    rd: &mut BitReader,
    dc: &HuffTable,
    ac: &HuffTable,
    pred: &mut i32,
) -> i16 {
    let value = decode_dc(rd, dc, pred);
    let mut k = 1;
    while k < 64 {
        rd.ensure(32);
        let f = ac.fast[rd.peek(FAST_BITS) as usize];
        if f != 0 {
            rd.consume((f & 15) as u32);
            if f & FAST_EOB != 0 {
                break;
            }
            k += ((f >> 4) & 15) as usize + 1;
            continue;
        }
        let rs = rd.decode(ac) as u32;
        let (run, size) = (rs >> 4, rs & 15);
        if size == 0 && run != 15 {
            break;
        }
        rd.consume(size);
        k += run as usize + 1;
    }
    value
}

/// The DC coefficient: a Huffman-coded difference from the previous block's.
#[inline(always)]
fn decode_dc(rd: &mut BitReader, dc: &HuffTable, pred: &mut i32) -> i16 {
    *pred = pred.wrapping_add(dc_diff(rd, dc));
    *pred as i16
}

/// Decodes one DC difference.
#[inline(always)]
fn dc_diff(rd: &mut BitReader, dc: &HuffTable) -> i32 {
    rd.ensure(32);
    let f = dc.fast[rd.peek(FAST_BITS) as usize];
    if f != 0 {
        rd.consume((f & 15) as u32);
        return f >> 16;
    }
    let t = rd.decode(dc) as u32;
    if t == 0 {
        0
    } else {
        rd.receive_extend(t.min(16))
    }
}

/// First DC scan of a progressive image: the DC difference, shifted by `al`.
#[inline]
pub(crate) fn dc_first(
    rd: &mut BitReader,
    dc: &HuffTable,
    pred: &mut i32,
    coef: &mut i16,
    al: u32,
) {
    *pred = pred.wrapping_add(dc_diff(rd, dc));
    *coef = pred.wrapping_shl(al) as i16;
}

/// DC successive-approximation refinement: one more bit of precision.
#[inline]
pub(crate) fn dc_refine(rd: &mut BitReader, coef: &mut i16, al: u32) {
    if rd.bit() {
        *coef |= 1 << al;
    }
}

/// First AC scan of a spectral band (`ss..=se`), with end-of-band runs.
pub(crate) fn ac_first(
    rd: &mut BitReader,
    ac: &HuffTable,
    coef: &mut [i16; 64],
    (ss, se): (usize, usize),
    al: u32,
    eobrun: &mut u32,
) {
    if *eobrun > 0 {
        *eobrun -= 1;
        return;
    }
    let mut k = ss;
    while k <= se {
        rd.ensure(32);
        let f = ac.fast[rd.peek(FAST_BITS) as usize];
        // Only plain coefficients take the fast path; EOB runs need the slow one.
        if f != 0 && f & FAST_EOB == 0 && f >> 16 != 0 {
            k += ((f >> 4) & 15) as usize;
            if k > se {
                break;
            }
            rd.consume((f & 15) as u32);
            coef[zz(k)] = ((f >> 16) << al) as i16;
            k += 1;
            continue;
        }
        let rs = rd.decode(ac) as u32;
        let (run, size) = (rs >> 4, rs & 15);
        if size != 0 {
            k += run as usize;
            if k > se {
                break;
            }
            let v = rd.receive_extend(size);
            coef[zz(k)] = (v << al) as i16;
            k += 1;
        } else if run == 15 {
            k += 16;
        } else {
            // End of band, starting a run of 2^run + extra blocks with nothing new.
            *eobrun = (1 << run) - 1;
            if run > 0 {
                *eobrun += rd.bits(run);
            }
            break;
        }
    }
}

/// AC successive-approximation refinement (JPEG G.1.2.3), following libjpeg: newly
/// nonzero coefficients get magnitude `1 << al`, and every already-nonzero coefficient
/// passed over receives a correction bit.
pub(crate) fn ac_refine(
    rd: &mut BitReader,
    ac: &HuffTable,
    coef: &mut [i16; 64],
    (ss, se): (usize, usize),
    al: u32,
    eobrun: &mut u32,
) {
    let p1: i16 = 1 << al;
    let m1: i16 = -1 << al;
    let refine = |rd: &mut BitReader, c: &mut i16| {
        if rd.bit() && *c & p1 == 0 {
            *c = if *c >= 0 {
                c.wrapping_add(p1)
            } else {
                c.wrapping_add(m1)
            };
        }
    };

    let mut k = ss;
    if *eobrun == 0 {
        while k <= se {
            rd.ensure(32);
            let rs = rd.decode(ac) as u32;
            let mut run = (rs >> 4) as i32;
            let size = rs & 15;
            let mut value = 0i16;
            if size != 0 {
                // The size of a newly nonzero coefficient is always 1 here.
                value = if rd.bit() { p1 } else { m1 };
            } else if run != 15 {
                *eobrun = 1 << run;
                if run > 0 {
                    *eobrun += rd.bits(run as u32);
                }
                break; // the rest of the band is handled by the end-of-band logic
            }
            // Skip `run` still-zero coefficients, refining the nonzero ones passed over;
            // stop at the zero coefficient that receives `value`.
            while k <= se {
                let c = &mut coef[zz(k)];
                if *c != 0 {
                    refine(rd, c);
                } else {
                    run -= 1;
                    if run < 0 {
                        break;
                    }
                }
                k += 1;
            }
            if value != 0 && k <= se {
                coef[zz(k)] = value;
            }
            k += 1;
        }
    }
    if *eobrun > 0 {
        // Within an end-of-band run: only correction bits for nonzero coefficients.
        while k <= se {
            let c = &mut coef[zz(k)];
            if *c != 0 {
                refine(rd, c);
            }
            k += 1;
        }
        *eobrun -= 1;
    }
}
