//! CFF (Compact Font Format 1) outlines with Type 2 charstrings.
//!
//! Supports both name-keyed fonts (one Private DICT) and CID-keyed fonts,
//! which select a Private DICT — and with it the local subroutines — per
//! glyph through FDSelect/FDArray (Noto Sans CJK is one of those).
//! Hints are parsed only as far as needed to skip them.

use crate::OutlineSink;
use crate::reader::{i16_at, i32_at, u8_at, u16_at, u24_at, u32_at};

/// The Type 2 spec limits subroutine nesting to 10 levels.
const MAX_SUBR_DEPTH: u32 = 10;
/// Bound on operators executed per glyph, against looping subroutines.
const MAX_OPS: u32 = 100_000;
const STACK: usize = 48;

/// A CFF INDEX: `count` variable-sized objects addressed by an offset array.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Index {
    count: u32,
    off_size: u8,
    offsets: usize,
    /// Position of the byte *before* the object data; offsets are 1-based.
    data: usize,
}

impl Index {
    fn parse(d: &[u8], pos: usize) -> Option<(Index, usize)> {
        let count = u16_at(d, pos)? as u32;
        if count == 0 {
            return Some((Index::default(), pos + 2));
        }
        let off_size = u8_at(d, pos + 2)?;
        if !(1..=4).contains(&off_size) {
            return None;
        }
        let offsets = pos + 3;
        let data = offsets + (count as usize + 1) * off_size as usize - 1;
        let index = Index {
            count,
            off_size,
            offsets,
            data,
        };
        let end = data.checked_add(index.offset(d, count)?)?;
        if end > d.len() {
            return None;
        }
        Some((index, end))
    }

    fn offset(&self, d: &[u8], i: u32) -> Option<usize> {
        let p = self.offsets + i as usize * self.off_size as usize;
        Some(match self.off_size {
            1 => u8_at(d, p)? as usize,
            2 => u16_at(d, p)? as usize,
            3 => u24_at(d, p)? as usize,
            _ => u32_at(d, p)? as usize,
        })
    }

    fn get<'a>(&self, d: &'a [u8], i: u32) -> Option<&'a [u8]> {
        if i >= self.count {
            return None;
        }
        let start = self.offset(d, i)?;
        let end = self.offset(d, i + 1)?;
        if start == 0 || end < start {
            return None;
        }
        d.get(self.data + start..self.data + end)
    }

    /// The operand bias for subroutine numbers, which depends on the count.
    fn bias(&self) -> i32 {
        if self.count < 1240 {
            107
        } else if self.count < 33900 {
            1131
        } else {
            32768
        }
    }
}

#[derive(Clone, Copy, Debug)]
enum FdSelect {
    Format0 { pos: usize },
    Format3 { pos: usize, ranges: u16 },
}

#[derive(Clone, Debug)]
pub(crate) struct Cff {
    charstrings: Index,
    global_subrs: Index,
    /// One entry for name-keyed fonts; one per Font DICT for CID fonts.
    local_subrs: Vec<Index>,
    fd_select: Option<FdSelect>,
    /// Converts charstring units to font units when the FontMatrix does not
    /// match `head.unitsPerEm`.
    scale: f32,
}

impl Cff {
    /// Parses the CFF table `d`. `None` means the table is unusable.
    pub(crate) fn parse(d: &[u8], units_per_em: u16) -> Option<Cff> {
        if u8_at(d, 0)? != 1 {
            return None;
        }
        let header_size = u8_at(d, 2)? as usize;
        let (_names, p) = Index::parse(d, header_size)?;
        let (top_dicts, p) = Index::parse(d, p)?;
        let (_strings, p) = Index::parse(d, p)?;
        let (global_subrs, _) = Index::parse(d, p)?;

        let mut charstrings_at = None;
        let mut private = None;
        let mut fd_array_at = None;
        let mut fd_select_at = None;
        let mut matrix_scale = None;
        let mut charstring_type = 2;
        parse_dict(top_dicts.get(d, 0)?, |op, args| match op {
            17 => charstrings_at = args.last().map(|&v| v as usize),
            18 if args.len() >= 2 => private = Some((args[0] as usize, args[1] as usize)),
            OP_FONT_MATRIX if args.len() >= 6 => matrix_scale = Some(args[0]),
            OP_CHARSTRING_TYPE => charstring_type = args.last().map_or(2, |&v| v as i32),
            OP_FD_ARRAY => fd_array_at = args.last().map(|&v| v as usize),
            OP_FD_SELECT => fd_select_at = args.last().map(|&v| v as usize),
            _ => {}
        })?;
        if charstring_type != 2 {
            return None;
        }
        let (charstrings, _) = Index::parse(d, charstrings_at?)?;

        let mut local_subrs = Vec::new();
        let mut fd_select = None;
        if let (Some(fd_array_at), Some(fd_select_at)) = (fd_array_at, fd_select_at) {
            let (fd_array, _) = Index::parse(d, fd_array_at)?;
            for i in 0..fd_array.count.min(256) {
                let mut fd_private = None;
                parse_dict(fd_array.get(d, i)?, |op, args| {
                    if op == 18 && args.len() >= 2 {
                        fd_private = Some((args[0] as usize, args[1] as usize));
                    }
                })?;
                local_subrs.push(
                    fd_private
                        .and_then(|(size, at)| private_subrs(d, size, at))
                        .unwrap_or_default(),
                );
            }
            fd_select = Some(match u8_at(d, fd_select_at)? {
                0 => FdSelect::Format0 {
                    pos: fd_select_at + 1,
                },
                3 => FdSelect::Format3 {
                    pos: fd_select_at + 3,
                    ranges: u16_at(d, fd_select_at + 1)?,
                },
                _ => return None,
            });
        } else {
            local_subrs.push(
                private
                    .and_then(|(size, at)| private_subrs(d, size, at))
                    .unwrap_or_default(),
            );
        }

        let scale = match matrix_scale {
            Some(a) if a.is_finite() && a > 0.0 => (a * units_per_em as f64) as f32,
            _ => 1.0,
        };
        // A wildly inconsistent matrix is more likely corruption than intent.
        let scale = if (0.01..=100.0).contains(&scale) {
            scale
        } else {
            1.0
        };
        Some(Cff {
            charstrings,
            global_subrs,
            local_subrs,
            fd_select,
            scale,
        })
    }

    /// Runs the charstring of `gid`, emitting its outline in font units.
    pub(crate) fn outline(&self, d: &[u8], gid: u16, sink: &mut dyn OutlineSink) -> Option<()> {
        let code = self.charstrings.get(d, gid as u32)?;
        self.run_charstring(d, gid, code, sink)
    }

    /// Interprets `code` as the charstring of `gid` (whose Font DICT
    /// supplies the local subroutines).
    fn run_charstring(
        &self,
        d: &[u8],
        gid: u16,
        code: &[u8],
        sink: &mut dyn OutlineSink,
    ) -> Option<()> {
        let fd = match self.fd_select {
            None => 0,
            Some(sel) => fd_index(d, sel, gid)? as usize,
        };
        let local_subrs = *self.local_subrs.get(fd)?;
        let mut it = Interp {
            d,
            global_subrs: self.global_subrs,
            local_subrs,
            sink,
            scale: self.scale,
            stack: [0.0; STACK],
            sp: 0,
            x: 0.0,
            y: 0.0,
            stems: 0,
            open: false,
            ops: 0,
            transient: [0.0; 32],
        };
        it.run(code, 0)?;
        it.close_path();
        Some(())
    }
}

const OP_CHARSTRING_TYPE: u16 = 1206;
const OP_FONT_MATRIX: u16 = 1207;
const OP_FD_ARRAY: u16 = 1236;
const OP_FD_SELECT: u16 = 1237;

fn fd_index(d: &[u8], sel: FdSelect, gid: u16) -> Option<u8> {
    match sel {
        FdSelect::Format0 { pos } => u8_at(d, pos + gid as usize),
        FdSelect::Format3 { pos, ranges } => {
            // Ranges are sorted by first glyph; a sentinel follows the last.
            let ranges = ranges as usize;
            let (mut lo, mut hi) = (0usize, ranges);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let first = u16_at(d, pos + 3 * mid)?;
                let next = u16_at(d, pos + 3 * (mid + 1))?;
                if gid < first {
                    hi = mid;
                } else if gid >= next {
                    lo = mid + 1;
                } else {
                    return u8_at(d, pos + 3 * mid + 2);
                }
            }
            None
        }
    }
}

fn private_subrs(d: &[u8], size: usize, at: usize) -> Option<Index> {
    let dict = d.get(at..at.checked_add(size)?)?;
    let mut subrs = None;
    parse_dict(dict, |op, args| {
        if op == 19 {
            subrs = args.last().map(|&v| v as usize);
        }
    })?;
    // The Subrs offset is relative to the start of the Private DICT.
    Some(Index::parse(d, at.checked_add(subrs?)?)?.0)
}

/// Calls `f(operator, operands)` for each entry of a DICT. Two-byte
/// operators `12 x` are reported as `1200 + x`.
fn parse_dict(d: &[u8], mut f: impl FnMut(u16, &[f64])) -> Option<()> {
    let mut ops = [0f64; STACK];
    let mut n = 0usize;
    let mut i = 0;
    while i < d.len() {
        let b0 = d[i];
        let value = match b0 {
            0..=21 => {
                let op = if b0 == 12 {
                    i += 1;
                    1200 + *d.get(i)? as u16
                } else {
                    b0 as u16
                };
                i += 1;
                f(op, &ops[..n]);
                n = 0;
                continue;
            }
            28 => {
                i += 3;
                i16_at(d, i - 2)? as f64
            }
            29 => {
                i += 5;
                i32_at(d, i - 4)? as f64
            }
            30 => {
                let (v, next) = parse_real(d, i + 1)?;
                i = next;
                v
            }
            32..=246 => {
                i += 1;
                b0 as f64 - 139.0
            }
            247..=250 => {
                i += 2;
                ((b0 as i32 - 247) * 256 + *d.get(i - 1)? as i32 + 108) as f64
            }
            251..=254 => {
                i += 2;
                (-(b0 as i32 - 251) * 256 - *d.get(i - 1)? as i32 - 108) as f64
            }
            _ => return None,
        };
        if n < STACK {
            ops[n] = value;
            n += 1;
        }
    }
    Some(())
}

/// Parses a DICT real number (BCD nibbles) starting at `i`.
fn parse_real(d: &[u8], mut i: usize) -> Option<(f64, usize)> {
    let mut s = String::with_capacity(16);
    loop {
        let b = *d.get(i)?;
        i += 1;
        for nibble in [b >> 4, b & 0x0F] {
            match nibble {
                0..=9 => s.push((b'0' + nibble) as char),
                0xA => s.push('.'),
                0xB => s.push('E'),
                0xC => s.push_str("E-"),
                0xE => s.push('-'),
                0xF => return Some((s.parse().unwrap_or(0.0), i)),
                _ => {}
            }
        }
        if s.len() > 64 {
            return None;
        }
    }
}

/// Type 2 charstring interpreter state.
struct Interp<'a, 'b> {
    d: &'a [u8],
    global_subrs: Index,
    local_subrs: Index,
    sink: &'b mut dyn OutlineSink,
    scale: f32,
    stack: [f32; STACK],
    sp: usize,
    x: f32,
    y: f32,
    /// Stem hints seen so far; they size hintmask/cntrmask operands.
    stems: usize,
    open: bool,
    ops: u32,
    transient: [f32; 32],
}

impl Interp<'_, '_> {
    /// Executes `code`; `Some(true)` once `endchar` has been reached.
    fn run(&mut self, code: &[u8], depth: u32) -> Option<bool> {
        let mut i = 0;
        while i < code.len() {
            self.ops += 1;
            if self.ops > MAX_OPS {
                return None;
            }
            let b0 = code[i];
            i += 1;
            match b0 {
                32..=246 => self.push(b0 as f32 - 139.0),
                247..=250 => {
                    let b1 = *code.get(i)? as i32;
                    i += 1;
                    self.push(((b0 as i32 - 247) * 256 + b1 + 108) as f32);
                }
                251..=254 => {
                    let b1 = *code.get(i)? as i32;
                    i += 1;
                    self.push((-(b0 as i32 - 251) * 256 - b1 - 108) as f32);
                }
                28 => {
                    let v = i16_at(code, i)?;
                    i += 2;
                    self.push(v as f32);
                }
                255 => {
                    let v = i32_at(code, i)?;
                    i += 4;
                    self.push(v as f32 / 65536.0);
                }
                // hstem, vstem, hstemhm, vstemhm. A leading odd operand is
                // the glyph width, which integer division drops.
                1 | 3 | 18 | 23 => {
                    self.stems += self.sp / 2;
                    self.sp = 0;
                }
                // hintmask, cntrmask: pending operands are an implicit vstem.
                19 | 20 => {
                    self.stems += self.sp / 2;
                    self.sp = 0;
                    i += self.stems.div_ceil(8);
                }
                // rmoveto, hmoveto, vmoveto: extra leading operands are the width.
                21 => {
                    if self.sp >= 2 {
                        let (dx, dy) = (self.stack[self.sp - 2], self.stack[self.sp - 1]);
                        self.move_rel(dx, dy);
                    }
                    self.sp = 0;
                }
                22 => {
                    if self.sp >= 1 {
                        self.move_rel(self.stack[self.sp - 1], 0.0);
                    }
                    self.sp = 0;
                }
                4 => {
                    if self.sp >= 1 {
                        self.move_rel(0.0, self.stack[self.sp - 1]);
                    }
                    self.sp = 0;
                }
                5 => {
                    let mut k = 0;
                    while k + 2 <= self.sp {
                        self.line_rel(self.stack[k], self.stack[k + 1]);
                        k += 2;
                    }
                    self.sp = 0;
                }
                // hlineto, vlineto: alternating axis-aligned lines.
                6 | 7 => {
                    let mut horizontal = b0 == 6;
                    for k in 0..self.sp {
                        let v = self.stack[k];
                        if horizontal {
                            self.line_rel(v, 0.0)
                        } else {
                            self.line_rel(0.0, v)
                        }
                        horizontal = !horizontal;
                    }
                    self.sp = 0;
                }
                8 => {
                    let mut k = 0;
                    while k + 6 <= self.sp {
                        self.curve_args(k);
                        k += 6;
                    }
                    self.sp = 0;
                }
                // rcurveline: curves, then one line.
                24 => {
                    if self.sp >= 8 {
                        let mut k = 0;
                        while k + 6 <= self.sp - 2 {
                            self.curve_args(k);
                            k += 6;
                        }
                        self.line_rel(self.stack[k], self.stack[k + 1]);
                    }
                    self.sp = 0;
                }
                // rlinecurve: lines, then one curve.
                25 => {
                    if self.sp >= 8 {
                        let mut k = 0;
                        while k + 2 <= self.sp - 6 {
                            self.line_rel(self.stack[k], self.stack[k + 1]);
                            k += 2;
                        }
                        self.curve_args(k);
                    }
                    self.sp = 0;
                }
                // vvcurveto: dx1? {dya dxb dyb dyc}+
                26 => {
                    let (mut k, mut dx1) = (0, 0.0);
                    if self.sp % 2 == 1 {
                        dx1 = self.stack[0];
                        k = 1;
                    }
                    while k + 4 <= self.sp {
                        let s = &self.stack;
                        let c1 = (self.x + dx1, self.y + s[k]);
                        let c2 = (c1.0 + s[k + 1], c1.1 + s[k + 2]);
                        let end = (c2.0, c2.1 + s[k + 3]);
                        self.curve_abs(c1, c2, end);
                        dx1 = 0.0;
                        k += 4;
                    }
                    self.sp = 0;
                }
                // hhcurveto: dy1? {dxa dxb dyb dxc}+
                27 => {
                    let (mut k, mut dy1) = (0, 0.0);
                    if self.sp % 2 == 1 {
                        dy1 = self.stack[0];
                        k = 1;
                    }
                    while k + 4 <= self.sp {
                        let s = &self.stack;
                        let c1 = (self.x + s[k], self.y + dy1);
                        let c2 = (c1.0 + s[k + 1], c1.1 + s[k + 2]);
                        let end = (c2.0 + s[k + 3], c2.1);
                        self.curve_abs(c1, c2, end);
                        dy1 = 0.0;
                        k += 4;
                    }
                    self.sp = 0;
                }
                // vhcurveto, hvcurveto: curves that alternately start
                // vertical and end horizontal, or start horizontal and end
                // vertical; a final odd operand bends the last end point.
                30 | 31 => {
                    let mut k = 0;
                    let mut vertical = b0 == 30;
                    while k + 4 <= self.sp {
                        let last = self.sp - k == 5;
                        let s = &self.stack;
                        let extra = if last { s[k + 4] } else { 0.0 };
                        let (c1, c2, end) = if vertical {
                            let c1 = (self.x, self.y + s[k]);
                            let c2 = (c1.0 + s[k + 1], c1.1 + s[k + 2]);
                            (c1, c2, (c2.0 + s[k + 3], c2.1 + extra))
                        } else {
                            let c1 = (self.x + s[k], self.y);
                            let c2 = (c1.0 + s[k + 1], c1.1 + s[k + 2]);
                            (c1, c2, (c2.0 + extra, c2.1 + s[k + 3]))
                        };
                        self.curve_abs(c1, c2, end);
                        k += if last { 5 } else { 4 };
                        vertical = !vertical;
                    }
                    self.sp = 0;
                }
                // callsubr, callgsubr
                10 | 29 => {
                    if self.sp == 0 || depth >= MAX_SUBR_DEPTH {
                        return None;
                    }
                    self.sp -= 1;
                    let subrs = if b0 == 10 {
                        self.local_subrs
                    } else {
                        self.global_subrs
                    };
                    let n = (self.stack[self.sp] as i32).checked_add(subrs.bias())?;
                    let sub = subrs.get(self.d, u32::try_from(n).ok()?)?;
                    if self.run(sub, depth + 1)? {
                        return Some(true);
                    }
                }
                11 => return Some(false),
                // endchar (the deprecated seac accent form is not supported)
                14 => {
                    self.close_path();
                    return Some(true);
                }
                12 => {
                    let b1 = *code.get(i)?;
                    i += 1;
                    self.escape(b1);
                }
                _ => self.sp = 0,
            }
        }
        Some(false)
    }

    fn escape(&mut self, op: u8) {
        let s = self.stack;
        let sp = self.sp;
        match op {
            34..=37 => self.flex(op, &s, sp),
            // Deprecated arithmetic operators keep the stack.
            _ if self.arith(op) => return,
            _ => {}
        }
        self.sp = 0;
    }

    /// The flex family: pairs of curves that may flatten into lines.
    fn flex(&mut self, op: u8, s: &[f32; STACK], sp: usize) {
        match op {
            // hflex: dx1 dx2 dy2 dx3 dx4 dx5 dx6
            34 if sp >= 7 => {
                let y0 = self.y;
                let c1 = (self.x + s[0], y0);
                let c2 = (c1.0 + s[1], c1.1 + s[2]);
                let p = (c2.0 + s[3], c2.1);
                self.curve_abs(c1, c2, p);
                let c3 = (p.0 + s[4], p.1);
                let c4 = (c3.0 + s[5], y0);
                self.curve_abs(c3, c4, (c4.0 + s[6], y0));
            }
            // flex: two rrcurveto's worth of operands, then a depth.
            35 if sp >= 12 => {
                self.curve_args(0);
                self.curve_args(6);
            }
            // hflex1: dx1 dy1 dx2 dy2 dx3 dx4 dx5 dy5 dx6
            36 if sp >= 9 => {
                let y0 = self.y;
                let c1 = (self.x + s[0], self.y + s[1]);
                let c2 = (c1.0 + s[2], c1.1 + s[3]);
                let p = (c2.0 + s[4], c2.1);
                self.curve_abs(c1, c2, p);
                let c3 = (p.0 + s[5], p.1);
                let c4 = (c3.0 + s[6], c3.1 + s[7]);
                self.curve_abs(c3, c4, (c4.0 + s[8], y0));
            }
            // flex1: five control-point deltas, then d6 along the dominant axis.
            37 if sp >= 11 => {
                let (x0, y0) = (self.x, self.y);
                let (mut dx, mut dy) = (0.0f32, 0.0f32);
                for k in 0..5 {
                    dx += s[2 * k];
                    dy += s[2 * k + 1];
                }
                let c1 = (self.x + s[0], self.y + s[1]);
                let c2 = (c1.0 + s[2], c1.1 + s[3]);
                let p = (c2.0 + s[4], c2.1 + s[5]);
                self.curve_abs(c1, c2, p);
                let c3 = (p.0 + s[6], p.1 + s[7]);
                let c4 = (c3.0 + s[8], c3.1 + s[9]);
                let end = if dx.abs() > dy.abs() {
                    (c4.0 + s[10], y0)
                } else {
                    (x0, c4.1 + s[10])
                };
                self.curve_abs(c3, c4, end);
            }
            _ => {}
        }
    }

    /// Executes an arithmetic/storage operator; false if `op` is not one.
    fn arith(&mut self, op: u8) -> bool {
        let sp = self.sp;
        let top = |k: usize| if sp > k { self.stack[sp - 1 - k] } else { 0.0 };
        let (pop, push): (usize, Option<f32>) = match op {
            3 => (2, Some(((top(0) != 0.0) && (top(1) != 0.0)) as u8 as f32)),
            4 => (2, Some(((top(0) != 0.0) || (top(1) != 0.0)) as u8 as f32)),
            5 => (1, Some((top(0) == 0.0) as u8 as f32)),
            9 => (1, Some(top(0).abs())),
            10 => (2, Some(top(1) + top(0))),
            11 => (2, Some(top(1) - top(0))),
            12 => (2, Some(if top(0) != 0.0 { top(1) / top(0) } else { 0.0 })),
            14 => (1, Some(-top(0))),
            15 => (2, Some((top(1) == top(0)) as u8 as f32)),
            18 => (1, None),
            20 => {
                let idx = top(0) as usize;
                if idx < self.transient.len() {
                    self.transient[idx] = top(1);
                }
                (2, None)
            }
            21 => (
                1,
                Some(self.transient.get(top(0) as usize).copied().unwrap_or(0.0)),
            ),
            22 => (4, Some(if top(1) <= top(0) { top(3) } else { top(2) })),
            23 => (0, Some(0.5)),
            24 => (2, Some(top(1) * top(0))),
            26 => (1, Some(top(0).max(0.0).sqrt())),
            27 => (0, Some(top(0))),
            28 => {
                if sp >= 2 {
                    self.stack.swap(sp - 1, sp - 2);
                }
                (0, None)
            }
            29 => {
                let k = (top(0).max(0.0) as usize).min(STACK);
                (1, Some(top(k + 1)))
            }
            30 => {
                // roll: n j roll — rotate the top n elements by j.
                let (n, j) = (top(1) as i64, top(0) as i64);
                self.sp = sp.saturating_sub(2);
                if n > 0 && (n as usize) <= self.sp {
                    let n = n as usize;
                    let seg = &mut self.stack[self.sp - n..self.sp];
                    seg.rotate_right(j.rem_euclid(n as i64) as usize);
                }
                return true;
            }
            _ => return false,
        };
        self.sp = sp.saturating_sub(pop);
        if let Some(v) = push {
            self.push(v);
        }
        true
    }

    fn push(&mut self, v: f32) {
        if self.sp < STACK {
            self.stack[self.sp] = v;
            self.sp += 1;
        }
    }

    fn close_path(&mut self) {
        if self.open {
            self.sink.close();
            self.open = false;
        }
    }

    fn ensure_open(&mut self) {
        if !self.open {
            self.sink.move_to(self.x * self.scale, self.y * self.scale);
            self.open = true;
        }
    }

    fn move_rel(&mut self, dx: f32, dy: f32) {
        self.close_path();
        self.x += dx;
        self.y += dy;
        self.sink.move_to(self.x * self.scale, self.y * self.scale);
        self.open = true;
    }

    fn line_rel(&mut self, dx: f32, dy: f32) {
        self.ensure_open();
        self.x += dx;
        self.y += dy;
        self.sink.line_to(self.x * self.scale, self.y * self.scale);
    }

    /// An rrcurveto-style curve from six operands starting at `k`.
    fn curve_args(&mut self, k: usize) {
        let s = &self.stack;
        let c1 = (self.x + s[k], self.y + s[k + 1]);
        let c2 = (c1.0 + s[k + 2], c1.1 + s[k + 3]);
        let end = (c2.0 + s[k + 4], c2.1 + s[k + 5]);
        self.curve_abs(c1, c2, end);
    }

    fn curve_abs(&mut self, c1: (f32, f32), c2: (f32, f32), end: (f32, f32)) {
        self.ensure_open();
        let k = self.scale;
        self.sink
            .curve_to(c1.0 * k, c1.1 * k, c2.0 * k, c2.1 * k, end.0 * k, end.1 * k);
        self.x = end.0;
        self.y = end.1;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dict_operands() {
        // 139 → 0, 28 i16, 29 i32, real 1.5, then op 17 (CharStrings).
        let d = [139u8, 28, 0x01, 0x00, 29, 0, 1, 0, 0, 30, 0x1A, 0x5F, 17];
        let mut seen = Vec::new();
        parse_dict(&d, |op, args| seen.push((op, args.to_vec()))).unwrap();
        assert_eq!(seen, vec![(17, vec![0.0, 256.0, 65536.0, 1.5])]);
        // Two-byte operators and negative reals.
        let d = [30, 0xE2, 0xA5, 0xFF, 12, 7];
        let mut seen = Vec::new();
        parse_dict(&d, |op, args| seen.push((op, args.to_vec()))).unwrap();
        assert_eq!(seen, vec![(1207, vec![-2.5])]);
    }

    struct Null;
    impl OutlineSink for Null {
        fn move_to(&mut self, _: f32, _: f32) {}
        fn line_to(&mut self, _: f32, _: f32) {}
        fn quad_to(&mut self, _: f32, _: f32, _: f32, _: f32) {}
        fn curve_to(&mut self, _: f32, _: f32, _: f32, _: f32, _: f32, _: f32) {}
        fn close(&mut self) {}
    }

    #[test]
    fn mutated_charstrings_never_panic() {
        let Ok(data) = std::fs::read("/usr/share/fonts/noto/NotoSansCJK.ttc") else {
            return;
        };
        let font = crate::Font::new(data.into(), 25).unwrap();
        let cff = font.inner.cff.as_ref().unwrap();
        let r = font.inner.tables.cff.unwrap();
        let d = &font.inner.data[r.start..r.end];
        let mut seed = 0x2545_F491_4F6C_DD1Du64;
        let mut rand = move || {
            seed ^= seed << 13;
            seed ^= seed >> 7;
            seed ^= seed << 17;
            seed
        };
        let mut chars: Vec<u16> = "回日本語abcxyz019@ファイル"
            .chars()
            .filter_map(|c| font.glyph_index(c))
            .collect();
        chars.extend((0..200).map(|_| (rand() % 65535) as u16));
        for gid in chars {
            let Some(code) = cff.charstrings.get(d, gid as u32) else {
                continue;
            };
            assert!(cff.run_charstring(d, gid, code, &mut Null).is_some());
            for _ in 0..20 {
                let mut m = code.to_vec();
                for _ in 0..1 + rand() % 4 {
                    let i = (rand() as usize) % m.len().max(1);
                    if let Some(b) = m.get_mut(i) {
                        *b = rand() as u8;
                    }
                }
                let _ = cff.run_charstring(d, gid, &m, &mut Null);
            }
        }
        // Pure noise, too.
        for len in 0..400 {
            let m: Vec<u8> = (0..len).map(|_| rand() as u8).collect();
            let _ = cff.run_charstring(d, 1, &m, &mut Null);
        }
    }

    #[test]
    fn index_parsing() {
        // count 2, offSize 1, offsets 1,3,4, data "abc"
        let d = [0u8, 2, 1, 1, 3, 4, b'a', b'b', b'c'];
        let (idx, end) = Index::parse(&d, 0).unwrap();
        assert_eq!(end, d.len());
        assert_eq!(idx.get(&d, 0), Some(&b"ab"[..]));
        assert_eq!(idx.get(&d, 1), Some(&b"c"[..]));
        assert_eq!(idx.get(&d, 2), None);
        for cut in 0..d.len() {
            assert!(Index::parse(&d[..cut], 0).is_none());
        }
    }
}
