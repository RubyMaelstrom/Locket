//! Small immediate-mode primitives for the floating controls. Measurements
//! are in surface coordinates. Rasterization and glyph caching use physical px.
use crate::{
    geometry::Size,
    pixels::{Raster, lerp},
};
use rf_font::{Font, GlyphBitmap};
use std::{collections::HashMap, fs, sync::Arc};

pub const MILK: u32 = 0xfffbf7fc;
pub const ROSE: u32 = 0xffffb6d6;
pub const FAINT: u32 = 0xffc4b9cb;
pub const MUTED: u32 = 0xff91879c;
pub const PLUM: u32 = 0xff351e34;

#[derive(Debug, Default, Clone, Copy, PartialEq)]
pub struct Box2 {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}
impl Box2 {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }
    pub fn cx(self) -> f32 {
        self.x + 0.5 * self.w
    }
    pub fn cy(self) -> f32 {
        self.y + 0.5 * self.h
    }
    pub fn bottom(self) -> f32 {
        self.y + self.h
    }
    pub fn end(self) -> f32 {
        self.x + self.w
    }
    pub fn pad(self, n: f32) -> Self {
        Self::new(self.x + n, self.y + n, self.w - 2. * n, self.h - 2. * n)
    }
    pub fn hit(self, (x, y): (f32, f32)) -> bool {
        x >= self.x && x < self.end() && y >= self.y && y < self.bottom()
    }
    fn scaled(self, s: f32) -> Self {
        Self::new(self.x * s, self.y * s, self.w * s, self.h * s)
    }
}

type GlyphKey = (usize, u16, u16, u8);
#[derive(Default)]
pub struct Fonts {
    faces: Vec<Font>,
    glyphs: HashMap<GlyphKey, Option<GlyphBitmap>>,
}
impl Fonts {
    /// Pick static weights if available. No fontconfig process at startup.
    pub fn load() -> Self {
        let mut faces = Vec::new();
        let regular = [
            "/usr/share/fonts/nunito/static/Nunito-SemiBold.ttf",
            "/usr/share/fonts/inter/Inter-Medium.ttf",
            "/usr/share/fonts/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/truetype/dejavu/DejaVuSans.ttf",
            "/usr/share/fonts/noto/NotoSans-Regular.ttf",
            "/usr/share/fonts/truetype/liberation2/LiberationSans-Regular.ttf",
            "/usr/share/fonts/TTF/DejaVuSans.ttf",
            "/usr/share/fonts/liberation/LiberationSans-Regular.ttf",
            "/usr/share/fonts/DejaVuSans.ttf",
        ];
        let path = std::env::var("LOCKET_FONT").ok();
        let load = |s: &str| {
            if fs::metadata(s).ok()?.len() > 16 << 20 {
                return None;
            }
            let data: Arc<[u8]> = fs::read(s).ok()?.into();
            Font::new(data, 0).ok()
        };
        for p in path.as_deref().into_iter().chain(regular) {
            let Some(font) = load(p) else { continue };
            if faces.is_empty() {
                let heavy = p
                    .replace("SemiBold.ttf", "ExtraBold.ttf")
                    .replace("-Regular.ttf", "-Bold.ttf")
                    .replace("Sans.ttf", "Sans-Bold.ttf");
                let bold = if heavy != p { load(&heavy) } else { None };
                faces.push(font.clone());
                faces.push(bold.unwrap_or(font));
            } else {
                faces.push(font);
                break;
            }
        }
        if faces.is_empty() {
            // Other distributions may store the default sans elsewhere.
            if let Ok(out) = std::process::Command::new("fc-match")
                .args(["-f", "%{file}", "sans-serif"])
                .output()
                && let Ok(p) = std::str::from_utf8(&out.stdout)
                && let Some(font) = load(p)
            {
                faces.extend([font.clone(), font]);
            } else {
                eprintln!("locket: set LOCKET_FONT to a readable TrueType/OpenType font");
            }
        }
        Self {
            faces,
            glyphs: HashMap::new(),
        }
    }
    fn face(&self, c: char, bold: bool) -> Option<(usize, u16)> {
        let n = usize::from(bold);
        let primary = self.faces.get(n)?;
        primary
            .glyph_index(c)
            .map(|id| (n, id))
            .or_else(|| self.faces.get(2)?.glyph_index(c).map(|id| (2, id)))
            .or_else(|| {
                Some((
                    n,
                    primary
                        .glyph_index('�')
                        .or_else(|| primary.glyph_index('?'))?,
                ))
            })
    }
    fn advance(&self, face: usize, gid: u16, px: f32) -> f32 {
        let f = &self.faces[face];
        f.advance_width(gid) as f32 * px / f.units_per_em() as f32
    }
    fn measure(&self, s: &str, px: f32, bold: bool) -> f32 {
        s.chars()
            .filter_map(|c| self.face(c, bold))
            .map(|(f, g)| self.advance(f, g, px))
            .sum()
    }
    pub fn elide(&self, s: &str, px: f32, bold: bool, limit: f32) -> String {
        let mut text = String::new();
        let mut width = 0.;
        let ellipsis = self.measure("…", px, bold);
        let mut cut = 0;
        for ch in s.chars() {
            let ch = if ch.is_control() { ' ' } else { ch };
            if let Some((f, g)) = self.face(ch, bold) {
                width += self.advance(f, g, px);
            }
            if width > limit {
                text.truncate(cut);
                if limit >= ellipsis {
                    text.push('…');
                }
                return text;
            }
            text.push(ch);
            if width + ellipsis <= limit {
                cut = text.len();
            }
        }
        text
    }
}

pub struct Canvas<'a> {
    data: &'a mut [u32],
    size: Size,
    pub scale: f32,
    clip: (usize, usize),
    pub fonts: &'a mut Fonts,
}
impl<'a> Canvas<'a> {
    pub fn new(data: &'a mut [u32], size: Size, scale: f32, fonts: &'a mut Fonts) -> Self {
        Self {
            data,
            size,
            scale,
            fonts,
            clip: (0, size.h as usize),
        }
    }
    pub fn clip(&mut self, y: f32, h: f32) {
        self.clip = ((y * self.scale) as usize, ((y + h) * self.scale) as usize);
    }
    pub fn w(&self) -> f32 {
        self.size.w as f32 / self.scale
    }
    pub fn h(&self) -> f32 {
        self.size.h as f32 / self.scale
    }

    /// A short, compositor-paced fade touches only the area below the picture.
    pub fn fade(&mut self, y: f32, t: f32, draw: impl FnOnce(&mut Self)) {
        if t >= 1. {
            draw(self);
            return;
        }
        let start = ((y * self.scale) as usize).min(self.size.h as usize) * self.size.w as usize;
        let save = self.data[start..].to_vec();
        draw(self);
        let alpha = (t * 256.) as u32;
        for (new, old) in self.data[start..].iter_mut().zip(save) {
            *new = lerp(old, *new, alpha);
        }
    }

    pub(super) fn paint(&mut self, area: Box2, mut f: impl FnMut(f32, f32, u32) -> u32) {
        let area = area.scaled(self.scale);
        let x0 = area.x.floor() as usize;
        let x1 = (area.end().ceil() as usize).min(self.size.w as usize);
        let y0 = (area.y.floor() as usize).max(self.clip.0);
        let y1 = (area.bottom().ceil() as usize)
            .min(self.size.h as usize)
            .min(self.clip.1);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let w = self.size.w as usize;
        for y in y0..y1 {
            for (i, out) in self.data[y * w + x0..y * w + x1].iter_mut().enumerate() {
                *out = f((x0 + i) as f32 + 0.5, y as f32 + 0.5, *out);
            }
        }
    }
    pub fn rect(&mut self, b: Box2, r: f32, color: u32, alpha: u32) {
        let rect = b.scaled(self.scale);
        let r = r.min(0.5 * b.w.min(b.h)).max(0.) * self.scale;
        self.paint(b.pad(-1.), |x, y, p| {
            let a = coverage(distance(rect, r, x, y));
            lerp(p, color, (a * alpha as f32) as u32)
        });
    }
    pub fn ring(&mut self, b: Box2, r: f32, thick: f32, color: u32, alpha: u32) {
        let rect = b.scaled(self.scale);
        let r = r * self.scale;
        let width = thick * self.scale;
        self.paint(b.pad(-1.), |x, y, p| {
            let d = distance(rect, r, x, y);
            lerp(
                p,
                color,
                (coverage(d).min(coverage(-d - width)) * alpha as f32) as u32,
            )
        });
    }
    pub fn disk(&mut self, x: f32, y: f32, r: f32, color: u32) {
        self.rect(Box2::new(x - r, y - r, r * 2., r * 2.), r, color, 256)
    }
    pub fn line(&mut self, a: (f32, f32), b: (f32, f32), width: f32, color: u32) {
        let bounds = Box2::new(
            a.0.min(b.0),
            a.1.min(b.1),
            (b.0 - a.0).abs(),
            (b.1 - a.1).abs(),
        )
        .pad(-1. - width);
        let sc = self.scale;
        let r = width * sc * 0.5;
        let (x0, y0) = (a.0 * sc, a.1 * sc);
        let (u, v) = ((b.0 - a.0) * sc, (b.1 - a.1) * sc);
        let k = 1. / (u * u + v * v).max(0.0001);
        self.paint(bounds, |x, y, p| {
            let (x, y) = (x - x0, y - y0);
            let q = ((x * u + y * v) * k).clamp(0., 1.);
            let d = ((x - u * q).powi(2) + (y - v * q).powi(2)).sqrt() - r;
            lerp(p, color, (256. * coverage(d)) as u32)
        });
    }
    /// Downsample the backdrop into a small colour field for frosted glass.
    /// Interpolation keeps sharp faces and text from competing with controls.
    pub fn glass(&mut self, b: Box2, r: f32, menu: bool) {
        let sc = self.scale;
        let rect = b.scaled(sc);
        let pitch = 22. * sc;
        let size = Size::new(
            (rect.w / pitch).ceil() as u32 + 2,
            (rect.h / pitch).ceil() as u32 + 2,
        );
        let mut blur = Raster::new(size, 0);
        for j in 0..size.h {
            for i in 0..size.w {
                let mut sum = [0; 3];
                for yy in [-1., 0., 1.] {
                    for xx in [-1., 0., 1.] {
                        let x =
                            ((rect.x + (i as f32 + xx * 0.52) * pitch) as u32).min(self.size.w - 1);
                        let y =
                            ((rect.y + (j as f32 + yy * 0.52) * pitch) as u32).min(self.size.h - 1);
                        let p = self.data[(y * self.size.w + x) as usize];
                        sum[0] += p >> 16 & 255;
                        sum[1] += p >> 8 & 255;
                        sum[2] += p & 255;
                    }
                }
                blur.data[(j * size.w + i) as usize] =
                    crate::pixels::rgb(sum[0] / 9, sum[1] / 9, sum[2] / 9);
            }
        }
        self.paint(b.pad(-24.), |x, y, p| {
            let d = distance(rect, r * sc, x, y);
            if d >= 0.5 {
                let t = distance(rect, r * sc, x, y - sc * 4.).max(0.) / (sc * 9.);
                let k = (0.36 - t * 0.135).max(0.) / (1. + t * t);
                return lerp(p, 0x070410, (256. * k) as u32);
            }
            let u = (x - rect.x) / pitch;
            let v = (y - rect.y) / pitch;
            let q = ((y - rect.y) / rect.h).clamp(0., 1.);
            let tint = lerp(0x221e2a, 0x14111d, (q * 256.) as u32);
            let mut c = lerp(tint, blur.sample(u, v), if menu { 13 } else { 32 });
            if d > -1.6 * sc {
                let k = coverage(-d - sc);
                c = lerp(c, 0xfff0fe, ((43. + 23. * (1. - q)) * k) as u32);
            }
            lerp(p, c, (256. * coverage(d)) as u32)
        });
    }

    pub fn text(&mut self, s: &str, x: f32, cy: f32, size: f32, bold: bool, color: u32) {
        let px4 = (size * self.scale * 4.).round() as u16;
        let px = px4 as f32 * 0.25;
        let mut x = x * self.scale;
        let baseline = (cy * self.scale + px * 0.347).round() as i32;
        for ch in s.chars() {
            let Some((face, gid)) = self.fonts.face(ch, bold) else {
                continue;
            };
            let pen = (x * 4.).round() as i32;
            let shift = (pen & 3) as u8;
            let advance = self.fonts.advance(face, gid, px);
            if self.fonts.glyphs.len() > 2048 {
                self.fonts.glyphs.clear();
            }
            let glyph = self
                .fonts
                .glyphs
                .entry((face, gid, px4, shift))
                .or_insert_with(|| self.fonts.faces[face].rasterize(gid, px, shift as f32 * 0.25));
            if let Some(g) = glyph
                && g.width > 0
            {
                let left = (pen >> 2) + g.left;
                let y0 = baseline - g.top;
                for (y, row) in g.coverage.chunks_exact(g.width as usize).enumerate() {
                    let py = y0 + y as i32;
                    if py < self.clip.0 as i32
                        || py >= self.clip.1 as i32
                        || py >= self.size.h as i32
                    {
                        continue;
                    }
                    for (i, &a) in row.iter().enumerate() {
                        let px = left + i as i32;
                        if a == 0 || px < 0 || px >= self.size.w as i32 {
                            continue;
                        }
                        let p = &mut self.data[py as usize * self.size.w as usize + px as usize];
                        let t = u32::from(a);
                        *p = lerp(*p, color, (t + t * (255 - t) / 750).min(256));
                    }
                }
            }
            x += advance;
        }
    }
    pub fn width(&self, s: &str, size: f32, bold: bool) -> f32 {
        self.fonts.measure(s, size, bold)
    }
    pub fn center(&mut self, s: &str, x: f32, y: f32, px: f32, bold: bool, color: u32) {
        self.text(s, x - self.width(s, px, bold) * 0.5, y, px, bold, color);
    }
    pub fn right(&mut self, s: &str, x: f32, y: f32, px: f32, bold: bool, color: u32) {
        self.text(s, x - self.width(s, px, bold), y, px, bold, color);
    }
    pub fn label(&mut self, s: &str, b: Box2, px: f32, bold: bool, color: u32) {
        let text = self.fonts.elide(s, px, bold, b.w);
        self.text(&text, b.x, b.cy(), px, bold, color);
    }
}

fn coverage(d: f32) -> f32 {
    (0.5 - d).clamp(0., 1.)
}
fn distance(b: Box2, r: f32, x: f32, y: f32) -> f32 {
    let dx = (x - b.cx()).abs() - b.w * 0.5 + r;
    let dy = (y - b.cy()).abs() - b.h * 0.5 + r;
    if dx > 0. && dy > 0. {
        (dx * dx + dy * dy).sqrt() - r
    } else {
        dx.max(dy) - r
    }
}
