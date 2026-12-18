//! Anti-aliased path rasterization by signed-area accumulation.
//!
//! Every edge deposits into a per-pixel buffer the signed area it sweeps
//! towards the right edge of the canvas, split exactly between the pixel
//! columns it crosses. A running sum along each row then gives the exact
//! coverage of every pixel for non-overlapping paths — one pass, no edge
//! sorting, no supersampling. This is the technique of font-rs and
//! stb_truetype v2.
//!
//! Overlapping subpaths accumulate past full coverage and are clamped, which
//! approximates the nonzero winding rule (exact in interiors, very slightly
//! off at edges where same-direction contours overlap).

/// An anti-aliased path filler producing an 8-bit coverage mask.
///
/// Coordinates are in pixels with y pointing down; geometry outside the
/// canvas is clipped correctly (it still contributes winding to the pixels
/// on its right).
pub struct Rasterizer {
    width: usize,
    height: usize,
    /// Row pitch of `acc`: two guard cells per row absorb deposits made at
    /// `x == width`, so rows never bleed into each other.
    stride: usize,
    acc: Vec<f32>,
    start: (f32, f32),
    cur: (f32, f32),
}

/// Flattening tolerance in pixels: the maximum distance between a curve
/// and the polyline that replaces it.
const TOLERANCE: f32 = 0.05;
/// Upper bound on line segments per curve, to bound work on absurd input.
const MAX_SEGMENTS: f32 = 1024.0;

impl Rasterizer {
    /// Creates an empty canvas of `width` × `height` pixels.
    pub fn new(width: usize, height: usize) -> Rasterizer {
        let stride = width + 2;
        Rasterizer {
            width,
            height,
            stride,
            acc: vec![0.0; stride * height],
            start: (0.0, 0.0),
            cur: (0.0, 0.0),
        }
    }

    pub fn width(&self) -> usize {
        self.width
    }

    pub fn height(&self) -> usize {
        self.height
    }

    /// Clears the canvas so the rasterizer can be reused for another path.
    pub fn reset(&mut self) {
        self.acc.iter_mut().for_each(|a| *a = 0.0);
        self.start = (0.0, 0.0);
        self.cur = (0.0, 0.0);
    }

    /// Starts a new subpath, implicitly closing the previous one.
    pub fn move_to(&mut self, x: f32, y: f32) {
        self.close();
        self.start = (x, y);
        self.cur = (x, y);
    }

    pub fn line_to(&mut self, x: f32, y: f32) {
        let (x0, y0) = self.cur;
        self.line(x0, y0, x, y);
        self.cur = (x, y);
    }

    /// A quadratic Bézier from the current point through control `(cx, cy)`.
    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x0, y0) = self.cur;
        // Uniform subdivision into n pieces deviates from the curve by at
        // most |p0 - 2p1 + p2| / (4n²).
        let ddx = x0 - 2.0 * cx + x;
        let ddy = y0 - 2.0 * cy + y;
        let dd = (ddx * ddx + ddy * ddy).sqrt();
        let n = segments(dd / (4.0 * TOLERANCE));
        let step = 1.0 / n as f32;
        let (mut px, mut py) = (x0, y0);
        for i in 1..n {
            let t = i as f32 * step;
            let mt = 1.0 - t;
            let qx = mt * mt * x0 + 2.0 * mt * t * cx + t * t * x;
            let qy = mt * mt * y0 + 2.0 * mt * t * cy + t * t * y;
            self.line(px, py, qx, qy);
            px = qx;
            py = qy;
        }
        self.line(px, py, x, y);
        self.cur = (x, y);
    }

    /// A cubic Bézier from the current point with controls `c1` and `c2`.
    pub fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let (x0, y0) = self.cur;
        // The second derivative is bounded by 6·max|second differences|, so
        // n uniform pieces deviate by at most 0.75·dd / n².
        let d1 = ((x0 - 2.0 * c1x + c2x).powi(2) + (y0 - 2.0 * c1y + c2y).powi(2)).sqrt();
        let d2 = ((c1x - 2.0 * c2x + x).powi(2) + (c1y - 2.0 * c2y + y).powi(2)).sqrt();
        let n = segments(0.75 * d1.max(d2) / TOLERANCE);
        let step = 1.0 / n as f32;
        let (mut px, mut py) = (x0, y0);
        for i in 1..n {
            let t = i as f32 * step;
            let mt = 1.0 - t;
            let a = mt * mt * mt;
            let b = 3.0 * mt * mt * t;
            let c = 3.0 * mt * t * t;
            let d = t * t * t;
            let qx = a * x0 + b * c1x + c * c2x + d * x;
            let qy = a * y0 + b * c1y + c * c2y + d * y;
            self.line(px, py, qx, qy);
            px = qx;
            py = qy;
        }
        self.line(px, py, x, y);
        self.cur = (x, y);
    }

    /// Closes the current subpath with a straight line to its start.
    pub fn close(&mut self) {
        let (x0, y0) = self.cur;
        let (x1, y1) = self.start;
        if x0 != x1 || y0 != y1 {
            self.line(x0, y0, x1, y1);
        }
        self.cur = self.start;
    }

    /// Finishes filling (closing any open subpath) and returns the coverage
    /// mask, `width * height` bytes, row-major. Nonzero-style fill.
    pub fn finish(mut self) -> Vec<u8> {
        self.close();
        self.resolve(|a| a.abs().min(1.0))
    }

    /// Like [`finish`](Self::finish) but with the even-odd fill rule.
    pub fn finish_even_odd(mut self) -> Vec<u8> {
        self.close();
        self.resolve(|a| {
            let a = a.abs() % 2.0;
            if a > 1.0 { 2.0 - a } else { a }
        })
    }

    fn resolve(&self, cover: impl Fn(f32) -> f32) -> Vec<u8> {
        let mut out = Vec::with_capacity(self.width * self.height);
        for row in self.acc.chunks_exact(self.stride) {
            let mut sum = 0.0f32;
            for &a in &row[..self.width] {
                sum += a;
                out.push((cover(sum) * 255.0 + 0.5) as u8);
            }
        }
        out
    }

    /// Adds one straight edge, clipping it horizontally to the canvas.
    fn line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if !(x0.is_finite() && y0.is_finite() && x1.is_finite() && y1.is_finite()) {
            return;
        }
        let w = self.width as f32;
        if (0.0..=w).contains(&x0) && (0.0..=w).contains(&x1) {
            self.edge(x0, y0, x1, y1);
            return;
        }
        // Split where the edge crosses x = 0 and x = w. Pieces outside the
        // canvas collapse onto its border as vertical edges, which keeps
        // their winding contribution for everything to their right.
        let mut ts = [0.0f32, 1.0, 1.0, 1.0];
        let mut n = 1;
        let dx = x1 - x0;
        for edge_x in [0.0, w] {
            if (x0 < edge_x) != (x1 < edge_x) {
                let t = (edge_x - x0) / dx;
                if t > 0.0 && t < 1.0 {
                    ts[n] = t;
                    n += 1;
                }
            }
        }
        ts[n] = 1.0;
        ts[..=n].sort_unstable_by(f32::total_cmp);
        let dy = y1 - y0;
        for k in 0..n {
            let (ta, tb) = (ts[k], ts[k + 1]);
            let xa = (x0 + dx * ta).clamp(0.0, w);
            let xb = (x0 + dx * tb).clamp(0.0, w);
            self.edge(xa, y0 + dy * ta, xb, y0 + dy * tb);
        }
    }

    /// Deposits the area of an edge already clipped to `0 <= x <= width`.
    fn edge(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if y0 == y1 {
            return;
        }
        let (dir, x0, y0, x1, y1) = if y0 < y1 {
            (1.0f32, x0, y0, x1, y1)
        } else {
            (-1.0f32, x1, y1, x0, y0)
        };
        let w = self.width as f32;
        let dxdy = (x1 - x0) / (y1 - y0);
        let mut x = x0;
        if y0 < 0.0 {
            x -= y0 * dxdy;
        }
        let row_start = y0.max(0.0) as usize;
        let row_end = (y1.ceil().max(0.0) as usize).min(self.height);
        for y in row_start..row_end {
            let line = y * self.stride;
            let dy = ((y + 1) as f32).min(y1) - (y as f32).max(y0);
            // Clamping only absorbs float error; the edge is within the canvas.
            let xcur = x.clamp(0.0, w);
            x += dxdy * dy;
            let xnext = x.clamp(0.0, w);
            let d = dy * dir;
            let (xa, xb) = if xcur < xnext {
                (xcur, xnext)
            } else {
                (xnext, xcur)
            };
            let xa_floor = xa.floor();
            let xa_i = xa_floor as usize;
            let xb_ceil = xb.ceil();
            let xb_i = xb_ceil as usize;
            let acc = &mut self.acc[line..line + self.stride];
            if xb_i <= xa_i + 1 {
                // The edge stays within one pixel column in this row: split
                // its area at the average x.
                let xmf = 0.5 * (xcur + xnext) - xa_floor;
                acc[xa_i] += d - d * xmf;
                acc[xa_i + 1] += d * xmf;
            } else {
                // The edge spans several columns: a triangle in the first,
                // trapezoids in between, a triangle in the last.
                let s = (xb - xa).recip();
                let xa_f = xa - xa_floor;
                let a0 = 0.5 * s * (1.0 - xa_f) * (1.0 - xa_f);
                let xb_f = xb - xb_ceil + 1.0;
                let am = 0.5 * s * xb_f * xb_f;
                acc[xa_i] += d * a0;
                if xb_i == xa_i + 2 {
                    acc[xa_i + 1] += d * (1.0 - a0 - am);
                } else {
                    let a1 = s * (1.5 - xa_f);
                    acc[xa_i + 1] += d * (a1 - a0);
                    for cell in &mut acc[xa_i + 2..xb_i - 1] {
                        *cell += d * s;
                    }
                    let a2 = a1 + (xb_i - xa_i - 3) as f32 * s;
                    acc[xb_i - 1] += d * (1.0 - a2 - am);
                }
                acc[xb_i] += d * am;
            }
        }
    }
}

fn segments(n: f32) -> usize {
    if n.is_finite() {
        n.sqrt().ceil().clamp(1.0, MAX_SEGMENTS) as usize
    } else {
        1
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rect(r: &mut Rasterizer, x0: f32, y0: f32, x1: f32, y1: f32) {
        r.move_to(x0, y0);
        r.line_to(x1, y0);
        r.line_to(x1, y1);
        r.line_to(x0, y1);
        r.close();
    }

    #[test]
    fn exact_rectangle_coverage() {
        let mut r = Rasterizer::new(5, 5);
        rect(&mut r, 1.5, 1.5, 3.5, 3.5);
        let c = r.finish();
        let at = |x: usize, y: usize| c[y * 5 + x];
        assert_eq!(at(0, 0), 0);
        assert_eq!(at(1, 1), 64); // a quarter pixel
        assert_eq!(at(2, 1), 128); // half
        assert_eq!(at(2, 2), 255);
        assert_eq!(at(3, 3), 64);
        assert_eq!(at(4, 4), 0);
    }

    #[test]
    fn winding_direction_does_not_matter() {
        let mut a = Rasterizer::new(8, 8);
        rect(&mut a, 1.2, 1.7, 6.3, 5.1);
        let mut b = Rasterizer::new(8, 8);
        b.move_to(1.2, 1.7);
        b.line_to(1.2, 5.1);
        b.line_to(6.3, 5.1);
        b.line_to(6.3, 1.7);
        b.close();
        assert_eq!(a.finish(), b.finish());
    }

    #[test]
    fn hole_with_opposite_winding() {
        let mut r = Rasterizer::new(10, 10);
        rect(&mut r, 1.0, 1.0, 9.0, 9.0);
        r.move_to(3.0, 3.0);
        r.line_to(3.0, 7.0);
        r.line_to(7.0, 7.0);
        r.line_to(7.0, 3.0);
        r.close();
        let c = r.finish();
        assert_eq!(c[2 * 10 + 2], 255);
        assert_eq!(c[5 * 10 + 5], 0);
    }

    #[test]
    fn clipping_keeps_winding() {
        // A rectangle sticking out on every side fills the whole canvas.
        let mut r = Rasterizer::new(6, 4);
        rect(&mut r, -10.0, -3.0, 20.0, 9.0);
        assert!(r.finish().iter().all(|&c| c == 255));
        // Half outside on the left: the visible part is still exact.
        let mut r = Rasterizer::new(6, 4);
        rect(&mut r, -5.0, 0.0, 2.5, 4.0);
        let c = r.finish();
        assert_eq!(&c[0..4], &[255, 255, 128, 0]);
        // A slanted edge crossing the left border.
        let mut r = Rasterizer::new(4, 4);
        r.move_to(-4.0, 0.0);
        r.line_to(4.0, 4.0);
        r.line_to(-4.0, 4.0);
        r.close();
        let c = r.finish();
        let mut reference = Rasterizer::new(12, 4);
        reference.move_to(0.0, 0.0);
        reference.line_to(8.0, 4.0);
        reference.line_to(0.0, 4.0);
        reference.close();
        let full = reference.finish();
        for y in 0..4 {
            assert_eq!(&c[y * 4..y * 4 + 4], &full[y * 12 + 4..y * 12 + 8]);
        }
    }

    #[test]
    fn circle_area_is_accurate() {
        let mut r = Rasterizer::new(40, 40);
        // Four cubic arcs approximating a circle of radius 15.
        let (cx, cy, rad) = (20.0f32, 20.0f32, 15.0f32);
        let k = 0.552_284_8 * rad;
        r.move_to(cx + rad, cy);
        r.cubic_to(cx + rad, cy + k, cx + k, cy + rad, cx, cy + rad);
        r.cubic_to(cx - k, cy + rad, cx - rad, cy + k, cx - rad, cy);
        r.cubic_to(cx - rad, cy - k, cx - k, cy - rad, cx, cy - rad);
        r.cubic_to(cx + k, cy - rad, cx + rad, cy - k, cx + rad, cy);
        let area: f32 = r.finish().iter().map(|&c| c as f32 / 255.0).sum();
        let expected = std::f32::consts::PI * rad * rad;
        // Chords cut inside convex curves by at most TOLERANCE pixels.
        assert!(
            (area - expected).abs() / expected < 0.004,
            "{area} vs {expected}"
        );
    }

    #[test]
    fn even_odd_fills_overlap_as_hole() {
        let mut r = Rasterizer::new(10, 4);
        rect(&mut r, 0.0, 0.0, 6.0, 4.0);
        rect(&mut r, 4.0, 0.0, 10.0, 4.0);
        let c = r.finish_even_odd();
        assert_eq!(&c[0..10], &[255, 255, 255, 255, 0, 0, 255, 255, 255, 255]);
    }

    #[test]
    fn degenerate_input_is_harmless() {
        let mut r = Rasterizer::new(3, 3);
        r.move_to(f32::NAN, 1.0);
        r.line_to(f32::INFINITY, 2.0);
        r.quad_to(1e30, -1e30, 2.0, 2.0);
        r.cubic_to(f32::NAN, 0.0, 1.0, 1.0, 1.0, 1.0);
        let _ = r.finish();
        let _ = Rasterizer::new(0, 0).finish();
    }
}
