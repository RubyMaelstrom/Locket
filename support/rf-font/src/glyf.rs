//! TrueType outlines from the `glyf` and `loca` tables.
//!
//! Glyphs are loaded into a flat point list (so composite point-matching can
//! address points of already placed components), then emitted as quadratic
//! Bézier contours. Hinting instructions are skipped.

use crate::OutlineSink;
use crate::reader::{Reader, i16_at, u16_at, u32_at};

/// Composite glyphs may nest this deep; real fonts use two or three levels.
const MAX_DEPTH: u32 = 8;
/// Upper bound on the points of one (possibly composite) glyph.
const MAX_POINTS: usize = 1 << 16;

#[derive(Clone, Copy, Debug)]
struct Pt {
    x: f32,
    y: f32,
    on: bool,
}

pub(crate) struct Glyf<'a> {
    pub loca: &'a [u8],
    pub glyf: &'a [u8],
    pub long_offsets: bool,
    pub num_glyphs: u16,
}

impl<'a> Glyf<'a> {
    /// Emits the outline of `gid`. Returns `None` for malformed glyphs;
    /// an empty glyph succeeds without emitting anything.
    pub(crate) fn outline(&self, gid: u16, sink: &mut dyn OutlineSink) -> Option<()> {
        let mut pts = Vec::new();
        let mut ends = Vec::new();
        self.load(gid, 0, &mut pts, &mut ends)?;
        emit(&pts, &ends, sink);
        Some(())
    }

    fn glyph_data(&self, gid: u16) -> Option<&'a [u8]> {
        if gid >= self.num_glyphs {
            return None;
        }
        let i = gid as usize;
        let (start, end) = if self.long_offsets {
            (
                u32_at(self.loca, 4 * i)? as usize,
                u32_at(self.loca, 4 * i + 4)? as usize,
            )
        } else {
            (
                u16_at(self.loca, 2 * i)? as usize * 2,
                u16_at(self.loca, 2 * i + 2)? as usize * 2,
            )
        };
        if start >= end {
            return None;
        }
        self.glyf.get(start..end)
    }

    fn load(&self, gid: u16, depth: u32, pts: &mut Vec<Pt>, ends: &mut Vec<usize>) -> Option<()> {
        if depth > MAX_DEPTH {
            return None;
        }
        // Glyphs without data (spaces) are valid and simply empty.
        let Some(g) = self.glyph_data(gid) else {
            return Some(());
        };
        let contours = i16_at(g, 0)?;
        if contours >= 0 {
            load_simple(g, contours as usize, pts, ends)
        } else {
            self.load_composite(g, depth, pts, ends)
        }
    }

    fn load_composite(
        &self,
        g: &[u8],
        depth: u32,
        pts: &mut Vec<Pt>,
        ends: &mut Vec<usize>,
    ) -> Option<()> {
        const ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
        const ARGS_ARE_XY_VALUES: u16 = 0x0002;
        const WE_HAVE_A_SCALE: u16 = 0x0008;
        const MORE_COMPONENTS: u16 = 0x0020;
        const WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
        const WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
        const SCALED_COMPONENT_OFFSET: u16 = 0x0800;
        const UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

        let mut r = Reader::at(g, 10);
        let base = pts.len();
        loop {
            let flags = r.u16()?;
            let child = r.u16()?;
            let xy = flags & ARGS_ARE_XY_VALUES != 0;
            let (arg1, arg2) = match (flags & ARG_1_AND_2_ARE_WORDS != 0, xy) {
                (true, true) => (r.i16()? as i32, r.i16()? as i32),
                (true, false) => (r.u16()? as i32, r.u16()? as i32),
                (false, true) => (r.i8()? as i32, r.i8()? as i32),
                (false, false) => (r.u8()? as i32, r.u8()? as i32),
            };
            // x' = a·x + c·y + dx, y' = b·x + d·y + dy
            let (mut a, mut b, mut c, mut d) = (1.0f32, 0.0f32, 0.0f32, 1.0f32);
            if flags & WE_HAVE_A_SCALE != 0 {
                a = r.f2dot14()?;
                d = a;
            } else if flags & WE_HAVE_AN_X_AND_Y_SCALE != 0 {
                a = r.f2dot14()?;
                d = r.f2dot14()?;
            } else if flags & WE_HAVE_A_TWO_BY_TWO != 0 {
                a = r.f2dot14()?;
                b = r.f2dot14()?;
                c = r.f2dot14()?;
                d = r.f2dot14()?;
            }
            let start = pts.len();
            self.load(child, depth + 1, pts, ends)?;
            if pts.len() > MAX_POINTS {
                return None;
            }
            let transformed = a != 1.0 || b != 0.0 || c != 0.0 || d != 1.0;
            if transformed {
                for p in &mut pts[start..] {
                    let (x, y) = (p.x, p.y);
                    p.x = a * x + c * y;
                    p.y = b * x + d * y;
                }
            }
            let (dx, dy) = if xy {
                let (x, y) = (arg1 as f32, arg2 as f32);
                // Apple scales offsets by the component transform; Microsoft
                // does not, and that is the default.
                if transformed
                    && flags & SCALED_COMPONENT_OFFSET != 0
                    && flags & UNSCALED_COMPONENT_OFFSET == 0
                {
                    (a * x + c * y, b * x + d * y)
                } else {
                    (x, y)
                }
            } else {
                // Point matching: align the child's point arg2 with the
                // composite's already placed point arg1.
                let parent = base.checked_add(arg1 as usize).filter(|&i| i < start)?;
                let child_pt = start
                    .checked_add(arg2 as usize)
                    .filter(|&i| i < pts.len())?;
                (
                    pts[parent].x - pts[child_pt].x,
                    pts[parent].y - pts[child_pt].y,
                )
            };
            if dx != 0.0 || dy != 0.0 {
                for p in &mut pts[start..] {
                    p.x += dx;
                    p.y += dy;
                }
            }
            if flags & MORE_COMPONENTS == 0 {
                return Some(());
            }
        }
    }
}

fn load_simple(g: &[u8], contours: usize, pts: &mut Vec<Pt>, ends: &mut Vec<usize>) -> Option<()> {
    if contours == 0 {
        return Some(());
    }
    let mut r = Reader::at(g, 10);
    let base = pts.len();
    let mut last: i32 = -1;
    let mut contour_ends = Vec::with_capacity(contours);
    for _ in 0..contours {
        let e = r.u16()? as i32;
        if e < last {
            return None;
        }
        // An end equal to the previous one would be an empty contour.
        if e > last {
            contour_ends.push(base + e as usize);
        }
        last = e;
    }
    let n = (last + 1) as usize;
    if base + n > MAX_POINTS {
        return None;
    }
    let instructions = r.u16()? as usize;
    r.skip(instructions)?;

    let mut flags = Vec::with_capacity(n);
    while flags.len() < n {
        let f = r.u8()?;
        flags.push(f);
        if f & 0x08 != 0 {
            let repeat = r.u8()? as usize;
            let repeat = repeat.min(n - flags.len());
            flags.extend(std::iter::repeat_n(f, repeat));
        }
    }
    let mut xs = Vec::with_capacity(n);
    let mut x: i32 = 0;
    for &f in &flags {
        if f & 0x02 != 0 {
            let dx = r.u8()? as i32;
            x += if f & 0x10 != 0 { dx } else { -dx };
        } else if f & 0x10 == 0 {
            x += r.i16()? as i32;
        }
        xs.push(x);
    }
    let mut y: i32 = 0;
    pts.reserve(n);
    for (&f, &x) in flags.iter().zip(&xs) {
        if f & 0x04 != 0 {
            let dy = r.u8()? as i32;
            y += if f & 0x20 != 0 { dy } else { -dy };
        } else if f & 0x20 == 0 {
            y += r.i16()? as i32;
        }
        pts.push(Pt {
            x: x as f32,
            y: y as f32,
            on: f & 0x01 != 0,
        });
    }
    ends.extend_from_slice(&contour_ends);
    Some(())
}

/// Turns TrueType point lists into path commands. Consecutive off-curve
/// points imply an on-curve point halfway between them.
fn emit(pts: &[Pt], ends: &[usize], sink: &mut dyn OutlineSink) {
    let mut start = 0;
    for &end in ends {
        if end < start || end >= pts.len() {
            break;
        }
        emit_contour(&pts[start..=end], sink);
        start = end + 1;
    }
}

fn emit_contour(c: &[Pt], sink: &mut dyn OutlineSink) {
    let n = c.len();
    if n < 2 {
        return;
    }
    let mid = |a: Pt, b: Pt| Pt {
        x: 0.5 * (a.x + b.x),
        y: 0.5 * (a.y + b.y),
        on: true,
    };
    let (first, last) = (c[0], c[n - 1]);
    let (begin, range) = if first.on {
        (first, 1..n)
    } else if last.on {
        (last, 0..n - 1)
    } else {
        (mid(last, first), 0..n)
    };
    sink.move_to(begin.x, begin.y);
    let mut ctrl: Option<Pt> = None;
    for &p in &c[range] {
        if p.on {
            match ctrl.take() {
                Some(q) => sink.quad_to(q.x, q.y, p.x, p.y),
                None => sink.line_to(p.x, p.y),
            }
        } else {
            if let Some(q) = ctrl {
                let m = mid(q, p);
                sink.quad_to(q.x, q.y, m.x, m.y);
            }
            ctrl = Some(p);
        }
    }
    match ctrl {
        Some(q) => sink.quad_to(q.x, q.y, begin.x, begin.y),
        None => sink.line_to(begin.x, begin.y),
    }
    sink.close();
}
