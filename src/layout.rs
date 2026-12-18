//! Physical paper geometry, independent of the decoding and raster paths.
use crate::{
    config::{Mode, Style},
    geometry::{Rect, Size},
    navigation::{Deal, MAX_PRINTS, unit},
};
use std::sync::Arc;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Recipe {
    pub view: Size,
    pub seed: u64,
    pub mode: Mode,
    pub density: u8,
    pub count: usize,
}

impl Recipe {
    pub fn new(view: Size, style: Style, deal: &Deal) -> Self {
        Self {
            view,
            mode: style.mode,
            seed: deal.seed,
            density: style.density,
            count: deal.visible().len().min(MAX_PRINTS),
        }
    }
}

#[derive(Clone, Debug)]
pub struct Sheet {
    pub bounds: Rect,
    pub x: f32,
    pub y: f32,
    pub hw: f32,
    pub hh: f32,
    pub sin: f32,
    pub cos: f32,
    pub first: usize,
    pub cells: usize,
    pub depth: f32,
    pub edge: f32,
    pub foot: f32,
    pub paper: u32,
    pub spice: u32,
}

impl Sheet {
    fn new(view: Size, x: f32, y: f32, w: f32, h: f32, degrees: f32, first: usize) -> Self {
        let hw = w * 0.5;
        let hh = h * 0.5;
        let (sin, cos) = degrees.to_radians().sin_cos();
        let ex = sin.abs() * hh + cos.abs() * hw + 36.;
        let ey = sin.abs() * hw + cos.abs() * hh + 36.;
        let x0 = (x - ex).max(0.) as u32;
        let y0 = (y - ey).max(0.) as u32;
        let bounds = Rect {
            x: x0,
            y: y0,
            w: ((x + ex).ceil() as u32).min(view.w).saturating_sub(x0),
            h: ((y + ey).ceil() as u32).min(view.h).saturating_sub(y0),
        };
        Self {
            bounds,
            x,
            y,
            hw,
            hh,
            sin,
            cos,
            first,
            cells: 1,
            depth: 0.,
            edge: 0.,
            foot: 0.,
            paper: 0xfff7f1e9,
            spice: 0,
        }
    }
    pub fn slots(&self) -> std::ops::Range<usize> {
        self.first..self.first + self.cells
    }
    /// Conservative fully opaque scanline span. Stay four pixels inside to
    /// allow for the largest deckle, rounded corners and antialiasing.
    pub fn opaque(&self, py: u32) -> std::ops::Range<u32> {
        let (a, b) = (self.hw - 4., self.hh - 4.);
        if a <= 0. || b <= 0. {
            return 0..0;
        }
        let dy = py as f32 + 0.5 - self.y;
        let start = self.x - 0.5;
        let x = start - dy * self.sin / self.cos;
        let half = a / self.cos;
        let (mut lo, mut hi) = (x - half, x + half);
        if self.sin.abs() > 0.0001 {
            let cx = start + dy * self.cos / self.sin;
            let width = b / self.sin.abs();
            lo = lo.max(cx - width);
            hi = hi.min(cx + width);
        } else if dy.abs() + self.hw * self.sin.abs() > b {
            return 0..0;
        }
        lo.ceil() as u32..hi.floor() as u32
    }
    pub fn local(&self, x: f32, y: f32) -> (f32, f32) {
        let (dx, dy) = (x - self.x, y - self.y);
        (dx * self.cos + dy * self.sin, dy * self.cos - dx * self.sin)
    }
}

pub struct Layout {
    pub recipe: Recipe,
    pub sheets: Vec<Sheet>,
}
impl Layout {
    pub fn new(recipe: Recipe) -> Arc<Self> {
        let mut sheets = match recipe.mode {
            Mode::Prints => prints(recipe),
            _ => tiles(recipe),
        };
        sheets.sort_by(|a, b| a.depth.total_cmp(&b.depth));
        Arc::new(Self { recipe, sheets })
    }

    pub fn visible(&self, picture: Rect) -> Vec<usize> {
        // A cheap coverage estimate prioritizes substantial exposed
        // photographs above slivers, shadows and three-picture strips.
        let view = self.recipe.view;
        let step = (view.w.min(view.h) / 24).max(5);
        let mut candidates: Vec<_> = self
            .sheets
            .iter()
            .rev()
            .filter(|s| !picture.covers(s.bounds))
            .map(|s| (s, 0usize))
            .collect();
        for y in (step / 2..view.h).step_by(step as usize) {
            for x in (step / 2..view.w).step_by(step as usize) {
                if picture.contains(x, y) {
                    continue;
                }
                for (s, score) in &mut candidates {
                    let (u, v) = s.local(x as f32, y as f32);
                    if u.abs() < s.hw && v.abs() < s.hh {
                        *score += 1;
                        break;
                    }
                }
            }
        }
        candidates.sort_by_key(|(s, score)| std::cmp::Reverse(score / s.cells));
        candidates.iter().flat_map(|(s, _)| s.slots()).collect()
    }
}

// Mosaic uses staggered cuts. Prism folds one sample across eight triangular facets.
fn tiles(r: Recipe) -> Vec<Sheet> {
    let Recipe {
        view,
        mode,
        seed,
        density,
        count,
    } = r;
    let mut sheets = Vec::new();
    if count == 0 {
        return sheets;
    }
    let (w, h) = (view.w as f32, view.h as f32);
    let target = (if mode == Mode::Prism { 0.3 } else { 0.215 })
        * w.min(h)
        * (1.42 - density as f32 * 0.008);
    let mut nx = (w / target.max(36.)).round().max(1.) as usize;
    let mut ny = (h / target.max(36.)).round().max(1.) as usize;
    while nx * ny > count {
        if nx > 1 && (ny == 1 || w / (nx as f32) < h / ny as f32) {
            nx -= 1;
        } else {
            ny -= 1;
        }
    }
    let jitter = if mode == Mode::Prism { 0. } else { 0.62 };
    let mut top = 0.;
    for row in 0..ny {
        let bottom = if row + 1 == ny {
            h
        } else {
            (h * (row as f32 + 1. + jitter * 0.5 * (unit(seed, 100 + row) - 0.5)) / ny as f32)
                .round()
        };
        let mut left = 0.;
        for col in 0..nx {
            let serial = sheets.len();
            let right = if col + 1 == nx {
                w
            } else {
                (w * (col as f32 + 1. + jitter * (unit(seed, serial) - 0.5)) / nx as f32).round()
            };
            sheets.push(Sheet::new(
                view,
                (left + right) * 0.5,
                (top + bottom) * 0.5,
                right - left,
                bottom - top,
                0.,
                serial,
            ));
            left = right;
        }
        top = bottom;
    }
    sheets
}

// Every position is a function of the table, never the foreground.
fn prints(r: Recipe) -> Vec<Sheet> {
    use crate::navigation::random;
    let Recipe {
        view,
        seed,
        density,
        count,
        ..
    } = r;
    if count == 0 {
        return Vec::new();
    }
    let (w, h) = (view.w as f32, view.h as f32);
    let short = w.min(h);
    let rand = |i: usize| unit(seed, i);
    let v = |i: usize| rand(i) - 0.5;
    let mut out = Vec::new();
    let d = density as f32 * 0.01;
    let size = (short * 0.34 * (1.50 - 0.90 * d))
        .max(32.)
        .max((w * h / (count as f32 * 0.57)).sqrt());
    let mut nx = (w / (1.20 * size)).round().max(1.) as usize;
    let mut ny = (h / (1.03 * size)).round().max(1.) as usize;
    while nx * ny > count {
        if nx > 1 && (ny == 1 || w / (nx as f32) < h / ny as f32) {
            nx -= 1;
        } else {
            ny -= 1;
        }
    }
    let mut first = 0;
    let mut add = |out: &mut Vec<Sheet>,
                   x: f32,
                   y: f32,
                   pw: f32,
                   ph: f32,
                   z: f32,
                   angle: f32,
                   strip: bool| {
        let i = first;
        let cells = if strip { 3 } else { 1 };
        if i + cells > count {
            return;
        }
        let mut s = Sheet::new(view, x, y, pw, ph, angle, i);
        s.spice = random(seed, i + 470);
        let dark = count > 3 && rand(i + 155) < 0.17;
        s.paper = if dark {
            0xff272129
        } else {
            [0xfff6efde, 0xfff6f1ea, 0xfffff4df, 0xffe9e0ce, 0xfffff4ee]
                [(5. * rand(i + 348)) as usize]
        };
        s.edge = (pw.min(ph) * (0.020 + rand(i + 188) * 0.033)).max(2.2);
        s.foot = s.edge
            + if !strip && rand(i + 688) < 0.59 {
                ph * (0.061 + 0.064 * rand(i + 388))
            } else {
                0.
            };
        if strip {
            s.edge = pw.min(ph) * 0.105;
            s.foot = s.edge;
            if rand(408) > 0.35 {
                s.paper = 0xff251e23;
            } else {
                s.paper = 0xfffdf1df;
            }
        }
        s.cells = cells;
        s.depth = z;
        out.push(s);
        first += cells;
    };
    // With only a handful of originals, a perimeter long enough for a
    // normal deal would put nearly every small picture behind the centre.
    // Start in opposing corners and build inwards, preserving empty desk.
    if count <= 14 {
        let mirror = rand(550) < 0.5;
        let flip = rand(551) < 0.5;
        let zoom = 1.10 - d * 0.18;
        for i in 0..count {
            let (mut x, mut y, mut pw, mut ph, depth) = match i {
                0..=3 => {
                    let left = i == 0 || i == 3;
                    let top = i == 0 || i == 2;
                    let sparse = count <= 2;
                    let x = if left { 0.16 } else { 0.84 };
                    let y = if top { 0.22 } else { 0.78 };
                    let (ww, hh) = if sparse { (0.345, 0.61) } else { (0.49, 0.66) };
                    if count == 3 && i == 0 {
                        (x, 0.52, 0.48, 1.08, 0.21)
                    } else if sparse {
                        (x, if top { 0.29 } else { 0.71 }, ww, hh, 0.28)
                    } else {
                        (x, y, ww, hh, 0.15 + rand(270 + i) * 0.3)
                    }
                }
                4 | 5 => (
                    if i == 4 { 0.123 } else { 0.87 },
                    0.5,
                    0.255,
                    0.405,
                    0.57 + rand(711 + i) * 0.21,
                ),
                6 | 7 => (
                    0.5,
                    if i == 6 { 0.14 } else { 0.86 },
                    0.44,
                    0.48,
                    0.4 + rand(901 + i) * 0.27,
                ),
                8 | 9 => (
                    if i == 8 { 0.21 } else { 0.795 },
                    if i == 8 { 0.82 } else { 0.21 },
                    0.175,
                    0.28,
                    0.83,
                ),
                10 | 11 => (
                    if i == 10 { 0.085 } else { 0.91 },
                    if i == 10 { 0.18 } else { 0.78 },
                    0.19,
                    0.29,
                    0.79,
                ),
                _ => (
                    if i == 12 { 0.34 } else { 0.66 },
                    if i == 12 { 0.09 } else { 0.91 },
                    0.161,
                    0.24,
                    0.93,
                ),
            };
            if count == 3 && i == 2 {
                x = 0.84;
                y = 0.22;
            }
            if mirror {
                x = 1. - x;
            }
            if flip {
                y = 1. - y;
            }
            let x = (x + v(i + 440) * 0.065) * w;
            let y = (y + v(i + 750) * 0.104) * h;
            pw *= w * zoom * (1. + v(i + 938) * 0.18);
            ph *= h * zoom * (1. + v(i + 402) * 0.16);
            if i >= 4 {
                pw = pw.min(ph * 1.56);
                ph = ph.min(pw * 1.36);
            }
            let tilt = v(i + 510);
            let angle = tilt.signum() * 3. + tilt * if i < 4 { 20. } else { 35. };
            add(&mut out, x, y, pw, ph, depth, angle, false);
        }
        return out;
    }
    let gw = w / nx as f32;
    let gh = h / ny as f32;
    for j in 0..ny {
        for k in 0..nx {
            let i = j * nx + k;
            let x = (k as f32 + 0.50 + v(i + 359) * 0.24) * gw;
            let y = (j as f32 + 0.50 + v(i + 542) * 0.34) * gh;
            let angle = v(i + 178) * 26.;
            add(
                &mut out,
                x,
                y,
                gw * (1.52 + v(i + 244) * 0.38),
                gh * (1.49 + v(i + 245) * 0.50),
                rand(i + 707) * 0.42,
                angle,
                false,
            );
        }
    }
    let perimeter = |t: f32, depth: f32| {
        let inset = (size * 0.56).min(short * 0.24);
        let (a, b) = ((w - inset * 2.).max(1.), (h - inset * 2.).max(1.));
        let pos = t.fract() * 2. * (a + b);
        if pos < a {
            (inset + pos, depth)
        } else if pos < a + b {
            (w - depth, inset + pos - a)
        } else if pos < 2. * a + b {
            (w - inset - (pos - a - b), h - depth)
        } else {
            (depth, h - inset - (pos - 2. * a - b))
        }
    };
    let mid = ((2. * w + 2. * h - 4. * size) / (size * 1.06))
        .round()
        .clamp(1., 36.) as usize;
    let mid = mid.min((count - nx * ny).div_ceil(2));
    let phase = rand(1755);
    for j in 0..mid {
        let t = phase + (j as f32 + v(j + 861) * 0.42) / mid as f32;
        let (x, y) = perimeter(t, size * (0.52 + v(674 + j) * 0.62));
        let pw = size * (1.08 + v(343 + j) * 0.57);
        let ph = size * (0.95 + v(240 + j) * 0.55);
        let angle = if rand(904 + j) < 0.14 {
            v(232 + j) * 4.
        } else {
            (v(969 + j) * 28.) + v(969 + j).signum() * 4.
        };
        add(
            &mut out,
            x,
            y,
            pw,
            ph,
            0.36 + rand(99 + j) * 0.36,
            angle,
            false,
        );
    }
    let remaining = count - (nx * ny + mid);
    let strip = remaining >= 6 && rand(1486) < 0.68;
    let small = remaining
        .saturating_sub(if strip { 3 } else { 0 })
        .min((mid * 8).div_ceil(10));
    // Scatter a handful of pairs. Their centres lean together but one
    // corner always escapes the top print. A few solitary ones spill over.
    let phase2 = phase + 0.34 / mid.max(1) as f32;
    let pairs = (small * 3 / 8).max(1).min(small / 2);
    let groups = small - pairs;
    for j in 0..groups {
        let t = phase2 + (j as f32 + v(j + 768) * 0.49) / groups as f32;
        let (x, y) = perimeter(t, size * (0.52 + v(1565 + j) * 0.68));
        let pw = size * (0.73 + v(1521 + j) * 0.35);
        let ph = size * (0.68 + v(1320 + j) * 0.25);
        let sign = if rand(1152 + j) < 0.5 { 1. } else { -1. };
        let angle = sign * (7. + rand(1199 + j) * 18.);
        add(
            &mut out,
            x,
            y,
            pw,
            ph,
            0.61 + rand(999 + j) * 0.29,
            angle,
            false,
        );
        if j < pairs {
            let width = size * (0.48 + 0.17 * rand(1494 + j));
            let height = width * (0.96 + v(2482 + j) * 0.37);
            let dx = if x > w * 0.5 { -1. } else { 1. };
            let dy = if y > h * 0.5 { -1. } else { 1. };
            let x = x + dx * pw * (0.43 + v(552 + j) * 0.26);
            let y = y + dy * ph * (0.33 + v(88 + j) * 0.35);
            let twist = -sign * (4. + 16. * rand(j + 925));
            add(
                &mut out,
                x,
                y,
                width,
                height,
                0.89 + rand(588 + j) * 0.11,
                twist,
                false,
            );
        }
    }
    if strip {
        let (x, y) = perimeter(phase + 0.18, size * 0.41);
        let side = x.min(w - x) < y.min(h - y);
        let (a, b) = (size * 0.40, size * 1.28);
        let (pw, ph) = if side { (a, b) } else { (b, a) };
        let angle = if rand(1741) < 0.5 { 17. } else { -19. };
        add(&mut out, x, y, pw, ph, 0.96, angle, true);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    fn recipe(count: usize) -> Recipe {
        Recipe {
            view: Size::new(1600, 900),
            mode: Mode::Prints,
            seed: 731,
            density: 55,
            count,
        }
    }
    #[test]
    fn repeatable_and_irregular() {
        let a = Layout::new(recipe(35));
        let b = Layout::new(recipe(35));
        let coords = |map: &Layout| {
            map.sheets
                .iter()
                .map(|s| (s.first, s.x, s.y, s.hw, s.hh, s.sin, s.spice))
                .collect::<Vec<_>>()
        };
        assert_eq!(coords(&a), coords(&b));
        assert_ne!(
            coords(&a),
            coords(&Layout::new(Recipe {
                seed: 732,
                ..recipe(35)
            }))
        );
        assert!(a.sheets.iter().any(|s| s.cells == 3));
        assert!(a.sheets.iter().any(|s| s.sin.abs() > 0.31));
        assert!(a.sheets.iter().any(|s| s.sin.abs() < 0.05));
        let sparse = Layout::new(Recipe {
            density: 0,
            ..recipe(90)
        });
        let full = Layout::new(Recipe {
            density: 100,
            ..recipe(90)
        });
        assert!(sparse.sheets.len() * 2 < full.sheets.len());
    }
    #[test]
    fn slots_are_unique_bounded_and_finite() {
        for mode in [Mode::Mosaic, Mode::Prints, Mode::Prism] {
            for count in 0..=MAX_PRINTS {
                for &(w, h) in &[(1, 1), (1280, 720), (800, 1200), (900, 900), (2222, 115)] {
                    let view = Size::new(w, h);
                    let map = Layout::new(Recipe {
                        view,
                        mode,
                        density: count as u8,
                        ..recipe(count)
                    });
                    let mut used = vec![false; count];
                    for sheet in &map.sheets {
                        assert!(sheet.x.is_finite() && sheet.y.is_finite());
                        assert!(sheet.cos > 0. && sheet.hw > 0. && sheet.hh > 0.);
                        for i in sheet.slots() {
                            assert!(!used[i]);
                            used[i] = true;
                        }
                    }
                    if count > 0 {
                        assert!(used[0]);
                    }
                }
            }
        }
    }
    #[test]
    fn whole_scanline_span_lies_inside_paper() {
        for s in &Layout::new(recipe(35)).sheets {
            for y in 0..900 {
                let span = s.opaque(y);
                if !span.is_empty() {
                    for x in [span.start, span.end - 1] {
                        let (u, v) = s.local(x as f32 + 0.5, y as f32 + 0.5);
                        assert!(u.abs() + 3.9 < s.hw && v.abs() + 3.9 < s.hh);
                    }
                }
            }
        }
    }
}
