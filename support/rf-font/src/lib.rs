//! TrueType/OpenType font parsing, kerning and anti-aliased rasterization.
//!
//! `rf-font` reads what a UI needs from an OpenType font: metrics, the
//! character map, outlines (TrueType `glyf` quadratics and CFF cubics,
//! including CID-keyed CJK fonts), pair kerning from `GPOS` or `kern`, and
//! colour emoji bitmaps from `CBDT`. Fonts in collections (`.ttc`) are
//! addressed by face index.
//!
//! Everything is bounds-checked: corrupt fonts produce errors or empty
//! glyphs, never panics. Hinting, shaping beyond pair kerning, and variable
//! font instancing are out of scope — variable fonts render their default
//! instance.
//!
//! ```no_run
//! use std::sync::Arc;
//! let data: Arc<[u8]> = std::fs::read("Nunito-Regular.ttf").unwrap().into();
//! let font = rf_font::Font::new(data, 0).unwrap();
//! let gid = font.glyph_index('a').unwrap();
//! let bitmap = font.rasterize(gid, 14.0, 0.25).unwrap();
//! assert_eq!(bitmap.coverage.len(), (bitmap.width * bitmap.height) as usize);
//! ```

mod cbdt;
mod cff;
mod cmap;
mod glyf;
mod gpos;
mod name;
mod raster;
mod reader;

use std::fmt;
use std::sync::{Arc, OnceLock};

pub use raster::Rasterizer;
use reader::{i16_at, i32_at, u16_at, u32_at};

/// Why a font could not be loaded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FontError {
    /// The data is neither an sfnt font nor a font collection.
    NotAFont,
    /// The collection has no face with the requested index.
    FaceIndexOutOfRange,
    /// A table the font cannot work without is absent.
    MissingTable(&'static str),
    /// A table is present but structurally invalid.
    Malformed(&'static str),
}

impl fmt::Display for FontError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            FontError::NotAFont => write!(f, "not an OpenType font"),
            FontError::FaceIndexOutOfRange => write!(f, "font face index out of range"),
            FontError::MissingTable(t) => write!(f, "font is missing the '{t}' table"),
            FontError::Malformed(t) => write!(f, "malformed '{t}' table"),
        }
    }
}

impl std::error::Error for FontError {}

/// A control-point bounding box in font units, y up.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct BBox {
    pub x_min: f32,
    pub y_min: f32,
    pub x_max: f32,
    pub y_max: f32,
}

/// Receives glyph outlines. Coordinates are font units with y pointing up.
pub trait OutlineSink {
    fn move_to(&mut self, x: f32, y: f32);
    fn line_to(&mut self, x: f32, y: f32);
    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32);
    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32);
    fn close(&mut self);
}

/// A rasterized glyph: an 8-bit coverage mask and its placement.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct GlyphBitmap {
    pub width: u32,
    pub height: u32,
    /// Pixels from the pen position to the bitmap's left edge.
    pub left: i32,
    /// Pixels from the baseline up to the bitmap's top row.
    pub top: i32,
    /// `width * height` coverage values, row-major, 0 = empty, 255 = full.
    pub coverage: Vec<u8>,
}

/// A colour glyph stored as a PNG image (CBDT emoji).
///
/// Metrics are in pixels of the strike, which has `ppem` pixels per em;
/// scale by `wanted_ppem / ppem` to draw at another size.
#[derive(Debug, Clone, Copy)]
pub struct ColorBitmap<'a> {
    pub png: &'a [u8],
    pub width: u16,
    pub height: u16,
    /// Pixels from the pen position to the image's left edge.
    pub bearing_x: i16,
    /// Pixels from the baseline up to the image's top edge.
    pub bearing_y: i16,
    pub advance: u16,
    pub ppem: u16,
}

/// Vertical metrics scaled to a pixel size.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LineMetrics {
    /// Height above the baseline, positive.
    pub ascent: f32,
    /// Depth below the baseline, positive.
    pub descent: f32,
    /// Extra spacing the font recommends between lines.
    pub line_gap: f32,
}

impl LineMetrics {
    /// Baseline-to-baseline distance.
    pub fn line_height(&self) -> f32 {
        self.ascent + self.descent + self.line_gap
    }
}

/// Number of faces in `data`: the face count of a collection, 1 for a
/// plain font file, 0 if the data is not a font at all.
pub fn collection_len(data: &[u8]) -> u32 {
    match data.get(0..4) {
        Some(b"ttcf") => u32_at(data, 8).unwrap_or(0),
        Some(&[0, 1, 0, 0]) | Some(b"OTTO") | Some(b"true") => 1,
        _ => 0,
    }
}

/// A parsed font face. Cheap to clone and shareable between threads.
#[derive(Clone)]
pub struct Font {
    inner: Arc<Inner>,
}

#[derive(Clone, Copy, Debug)]
struct Range {
    start: usize,
    end: usize,
}

#[derive(Default)]
struct Tables {
    head: Option<Range>,
    hhea: Option<Range>,
    maxp: Option<Range>,
    hmtx: Option<Range>,
    os2: Option<Range>,
    name: Option<Range>,
    post: Option<Range>,
    cmap: Option<Range>,
    loca: Option<Range>,
    glyf: Option<Range>,
    cff: Option<Range>,
    gpos: Option<Range>,
    kern: Option<Range>,
    cblc: Option<Range>,
    cbdt: Option<Range>,
}

struct Inner {
    data: Arc<[u8]>,
    tables: Tables,
    units_per_em: u16,
    num_glyphs: u16,
    long_loca: bool,
    num_hmetrics: u16,
    ascender: i16,
    descender: i16,
    line_gap: i16,
    x_height: Option<i16>,
    cap_height: Option<i16>,
    weight_class: u16,
    italic: bool,
    italic_angle: f32,
    cmap: Option<cmap::Subtable>,
    cff: Option<cff::Cff>,
    kerning: OnceLock<gpos::Kerning>,
}

/// Largest glyph bitmap we are willing to allocate (pixels).
const MAX_BITMAP_PIXELS: i64 = 1 << 24;

impl Font {
    /// Parses face `index` of `data` (0 for plain font files).
    ///
    /// Only the table directory and a few small headers are read here;
    /// everything else is read lazily, so this is cheap even for large
    /// collections.
    pub fn new(data: Arc<[u8]>, index: u32) -> Result<Font, FontError> {
        let d: &[u8] = &data;
        let dir = match d.get(0..4) {
            Some(b"ttcf") => {
                let faces = u32_at(d, 8).ok_or(FontError::NotAFont)?;
                if index >= faces {
                    return Err(FontError::FaceIndexOutOfRange);
                }
                u32_at(d, 12 + 4 * index as usize).ok_or(FontError::Malformed("ttcf"))? as usize
            }
            _ if index != 0 => return Err(FontError::FaceIndexOutOfRange),
            _ => 0,
        };
        match u32_at(d, dir) {
            Some(0x0001_0000 | 0x4F54_544F | 0x7472_7565) => {}
            _ => return Err(FontError::NotAFont),
        }
        let count = u16_at(d, dir + 4).ok_or(FontError::NotAFont)? as usize;
        let mut t = Tables::default();
        for i in 0..count {
            let rec = dir + 12 + 16 * i;
            let tag = d
                .get(rec..rec + 4)
                .ok_or(FontError::Malformed("table directory"))?;
            let off = u32_at(d, rec + 8).ok_or(FontError::Malformed("table directory"))? as usize;
            let len = u32_at(d, rec + 12).ok_or(FontError::Malformed("table directory"))? as usize;
            if off >= d.len() {
                continue;
            }
            // Be lenient about tables whose declared length overruns the file.
            let range = Some(Range {
                start: off,
                end: off.saturating_add(len).min(d.len()),
            });
            match tag {
                b"head" => t.head = range,
                b"hhea" => t.hhea = range,
                b"maxp" => t.maxp = range,
                b"hmtx" => t.hmtx = range,
                b"OS/2" => t.os2 = range,
                b"name" => t.name = range,
                b"post" => t.post = range,
                b"cmap" => t.cmap = range,
                b"loca" => t.loca = range,
                b"glyf" => t.glyf = range,
                b"CFF " => t.cff = range,
                b"GPOS" => t.gpos = range,
                b"kern" => t.kern = range,
                b"CBLC" => t.cblc = range,
                b"CBDT" => t.cbdt = range,
                _ => {}
            }
        }
        let slice = |r: Option<Range>| r.map(|r| &d[r.start..r.end]);

        let head = slice(t.head).ok_or(FontError::MissingTable("head"))?;
        let units_per_em = u16_at(head, 18).ok_or(FontError::Malformed("head"))?;
        if !(16..=16384).contains(&units_per_em) {
            return Err(FontError::Malformed("head"));
        }
        let mac_style = u16_at(head, 44).unwrap_or(0);
        let long_loca = i16_at(head, 50).unwrap_or(0) == 1;
        let maxp = slice(t.maxp).ok_or(FontError::MissingTable("maxp"))?;
        let num_glyphs = u16_at(maxp, 4).ok_or(FontError::Malformed("maxp"))?;
        let hhea = slice(t.hhea).ok_or(FontError::MissingTable("hhea"))?;
        let num_hmetrics = u16_at(hhea, 34).ok_or(FontError::Malformed("hhea"))?;

        let os2 = slice(t.os2).unwrap_or(&[]);
        let fs_selection = u16_at(os2, 62).unwrap_or(0);
        let typo = match (i16_at(os2, 68), i16_at(os2, 70), i16_at(os2, 72)) {
            (Some(a), Some(d), Some(g)) if a != 0 || d != 0 => Some((a, d, g)),
            _ => None,
        };
        let hhea_metrics = (
            i16_at(hhea, 4).unwrap_or(0),
            i16_at(hhea, 6).unwrap_or(0),
            i16_at(hhea, 8).unwrap_or(0),
        );
        let win = match (u16_at(os2, 74), u16_at(os2, 76)) {
            (Some(a), Some(d)) if a != 0 || d != 0 => Some((a as i16, -(d as i16), 0)),
            _ => None,
        };
        const USE_TYPO_METRICS: u16 = 1 << 7;
        let (ascender, descender, line_gap) = match typo {
            Some(m) if fs_selection & USE_TYPO_METRICS != 0 => m,
            _ if hhea_metrics.0 != 0 || hhea_metrics.1 != 0 => hhea_metrics,
            _ => typo.or(win).unwrap_or((
                (units_per_em as f32 * 0.8) as i16,
                -((units_per_em as f32 * 0.2) as i16),
                0,
            )),
        };
        let os2_version = u16_at(os2, 0).unwrap_or(0);
        let nonzero = |v: Option<i16>| v.filter(|&v| v != 0);
        let (x_height, cap_height) = if os2_version >= 2 {
            (nonzero(i16_at(os2, 86)), nonzero(i16_at(os2, 88)))
        } else {
            (None, None)
        };
        let weight_class = u16_at(os2, 4)
            .filter(|w| (1..=1000).contains(w))
            .unwrap_or(400);
        let italic = fs_selection & 0x0201 != 0 || mac_style & 0x02 != 0;
        let italic_angle = slice(t.post)
            .and_then(|p| i32_at(p, 4))
            .map_or(0.0, |v| v as f32 / 65536.0);

        let cmap = slice(t.cmap).and_then(cmap::select);
        let cff = slice(t.cff).and_then(|c| cff::Cff::parse(c, units_per_em));

        Ok(Font {
            inner: Arc::new(Inner {
                data: data.clone(),
                tables: t,
                units_per_em,
                num_glyphs,
                long_loca,
                num_hmetrics,
                ascender,
                descender,
                line_gap,
                x_height,
                cap_height,
                weight_class,
                italic,
                italic_angle,
                cmap,
                cff,
                kerning: OnceLock::new(),
            }),
        })
    }

    fn table(&self, r: Option<Range>) -> Option<&[u8]> {
        r.map(|r| &self.inner.data[r.start..r.end])
    }

    /// The glyph for `c`, or `None` if the font does not map it.
    pub fn glyph_index(&self, c: char) -> Option<u16> {
        let st = self.inner.cmap.as_ref()?;
        let gid = cmap::lookup(self.table(self.inner.tables.cmap)?, st, c as u32);
        (gid != 0 && gid < self.inner.num_glyphs).then_some(gid)
    }

    pub fn num_glyphs(&self) -> u16 {
        self.inner.num_glyphs
    }

    pub fn units_per_em(&self) -> u16 {
        self.inner.units_per_em
    }

    /// Horizontal advance of `gid` in font units.
    pub fn advance_width(&self, gid: u16) -> u16 {
        let Some(hmtx) = self.table(self.inner.tables.hmtx) else {
            return 0;
        };
        let n = self.inner.num_hmetrics as usize;
        if n == 0 {
            return 0;
        }
        // Glyphs past numberOfHMetrics share the last advance.
        let i = (gid as usize).min(n - 1);
        u16_at(hmtx, 4 * i).unwrap_or(0)
    }

    /// Left side bearing of `gid` in font units.
    pub fn left_side_bearing(&self, gid: u16) -> i16 {
        let Some(hmtx) = self.table(self.inner.tables.hmtx) else {
            return 0;
        };
        let n = self.inner.num_hmetrics as usize;
        let gid = gid as usize;
        if gid < n {
            i16_at(hmtx, 4 * gid + 2).unwrap_or(0)
        } else {
            i16_at(hmtx, 4 * n + 2 * (gid - n)).unwrap_or(0)
        }
    }

    /// Typographic ascender in font units (positive, above the baseline).
    pub fn ascender(&self) -> i16 {
        self.inner.ascender
    }

    /// Typographic descender in font units (negative, below the baseline).
    pub fn descender(&self) -> i16 {
        self.inner.descender
    }

    pub fn line_gap(&self) -> i16 {
        self.inner.line_gap
    }

    /// Ascent, descent and line gap scaled to `px_per_em`.
    pub fn line_metrics(&self, px_per_em: f32) -> LineMetrics {
        let s = px_per_em / self.inner.units_per_em as f32;
        LineMetrics {
            ascent: self.inner.ascender as f32 * s,
            descent: -(self.inner.descender as f32) * s,
            line_gap: self.inner.line_gap.max(0) as f32 * s,
        }
    }

    pub fn x_height(&self) -> Option<i16> {
        self.inner.x_height
    }

    pub fn cap_height(&self) -> Option<i16> {
        self.inner.cap_height
    }

    /// OS/2 weight class: 400 regular, 700 bold.
    pub fn weight_class(&self) -> u16 {
        self.inner.weight_class
    }

    pub fn is_italic(&self) -> bool {
        self.inner.italic
    }

    /// Italic angle in degrees counter-clockwise from vertical (negative
    /// for fonts leaning right), from the `post` table.
    pub fn italic_angle(&self) -> f32 {
        self.inner.italic_angle
    }

    /// The (typographic) family name, e.g. "Nunito".
    pub fn family_name(&self) -> Option<String> {
        name::find(self.table(self.inner.tables.name)?, &[16, 1])
    }

    /// The (typographic) style name, e.g. "Bold Italic".
    pub fn subfamily_name(&self) -> Option<String> {
        name::find(self.table(self.inner.tables.name)?, &[17, 2])
    }

    pub fn full_name(&self) -> Option<String> {
        name::find(self.table(self.inner.tables.name)?, &[4])
    }

    /// Whether glyphs have vector outlines (`glyf` or `CFF`).
    pub fn has_outlines(&self) -> bool {
        (self.inner.tables.glyf.is_some() && self.inner.tables.loca.is_some())
            || self.inner.cff.is_some()
    }

    /// Kerning between two glyphs in font units (usually negative, to pull
    /// them together). Uses `GPOS`, or the legacy `kern` table without it.
    pub fn kerning(&self, left: u16, right: u16) -> i16 {
        let t = &self.inner.tables;
        let k = self
            .inner
            .kerning
            .get_or_init(|| gpos::Kerning::build(self.table(t.gpos), self.table(t.kern)));
        let gpos = self.table(t.gpos).unwrap_or(&[]);
        let kern = self.table(t.kern).unwrap_or(&[]);
        k.get(gpos, kern, left, right)
            .clamp(i16::MIN as i32, i16::MAX as i32) as i16
    }

    /// Whether the font carries colour bitmap glyphs (`CBDT`/`CBLC`).
    pub fn has_color_bitmaps(&self) -> bool {
        self.inner.tables.cblc.is_some() && self.inner.tables.cbdt.is_some()
    }

    /// The colour bitmap for `gid` from the strike best suited to `ppem`.
    pub fn color_bitmap(&self, gid: u16, ppem: u16) -> Option<ColorBitmap<'_>> {
        let t = &self.inner.tables;
        cbdt::lookup(self.table(t.cblc)?, self.table(t.cbdt)?, gid, ppem)
    }

    /// Emits the outline of `gid` (font units, y up) and returns its control
    /// box. `None` for glyphs without an outline and for malformed ones; the
    /// sink receives nothing in that case.
    pub fn outline(&self, gid: u16, sink: &mut dyn OutlineSink) -> Option<BBox> {
        let path = self.record(gid)?;
        path.replay(sink);
        Some(path.bbox)
    }

    fn record(&self, gid: u16) -> Option<Path> {
        if gid >= self.inner.num_glyphs {
            return None;
        }
        let t = &self.inner.tables;
        let mut path = Path::default();
        if let (Some(loca), Some(glyf)) = (self.table(t.loca), self.table(t.glyf)) {
            let g = glyf::Glyf {
                loca,
                glyf,
                long_offsets: self.inner.long_loca,
                num_glyphs: self.inner.num_glyphs,
            };
            g.outline(gid, &mut path)?;
        } else if let Some(cff) = &self.inner.cff {
            cff.outline(self.table(t.cff)?, gid, &mut path)?;
        } else {
            return None;
        }
        (!path.cmds.is_empty() && path.bbox.x_min <= path.bbox.x_max).then_some(path)
    }

    /// Renders `gid` at `px_per_em` pixels per em, shifted right by
    /// `subpixel_x` (0..1) pixels for subpixel positioning. `None` for empty
    /// glyphs such as the space.
    pub fn rasterize(&self, gid: u16, px_per_em: f32, subpixel_x: f32) -> Option<GlyphBitmap> {
        self.rasterize_emboldened(gid, px_per_em, subpixel_x, 0.0)
    }

    /// Like [`rasterize`](Self::rasterize), but thickens strokes
    /// horizontally by `embolden` pixels — a synthetic bold for fonts that
    /// lack a real bold face. The caller should widen the advance by the
    /// same amount.
    pub fn rasterize_emboldened(
        &self,
        gid: u16,
        px_per_em: f32,
        subpixel_x: f32,
        embolden: f32,
    ) -> Option<GlyphBitmap> {
        if !(px_per_em.is_finite() && px_per_em > 0.0) {
            return None;
        }
        let path = self.record(gid)?;
        let s = px_per_em / self.inner.units_per_em as f32;
        let sub = if subpixel_x.is_finite() {
            subpixel_x
        } else {
            0.0
        };
        let embolden = if embolden.is_finite() {
            embolden.clamp(0.0, px_per_em)
        } else {
            0.0
        };
        let b = path.bbox;
        let left = (b.x_min * s + sub).floor();
        let right = (b.x_max * s + sub + embolden).ceil();
        let top = (-b.y_max * s).floor();
        let bottom = (-b.y_min * s).ceil();
        if ![left, right, top, bottom]
            .iter()
            .all(|v| v.is_finite() && v.abs() < 1e7)
        {
            return None;
        }
        let (w, h) = ((right - left) as i64, (bottom - top) as i64);
        if w <= 0 || h <= 0 || w * h > MAX_BITMAP_PIXELS {
            return None;
        }
        let mut r = Rasterizer::new(w as usize, h as usize);
        let mut passes = vec![sub - left];
        if embolden > 0.0 {
            // Overlapping copies merge into one thicker shape. Intermediate
            // copies keep strokes solid for strengths above one pixel.
            let steps = embolden.ceil() as usize;
            passes.extend((1..=steps).map(|i| sub - left + embolden * i as f32 / steps as f32));
        }
        for dx in passes {
            path.fill(&mut r, s, dx, -top);
        }
        Some(GlyphBitmap {
            width: w as u32,
            height: h as u32,
            left: left as i32,
            top: -top as i32,
            coverage: r.finish(),
        })
    }
}

impl fmt::Debug for Font {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("Font")
            .field("family", &self.family_name())
            .field("style", &self.subfamily_name())
            .field("glyphs", &self.inner.num_glyphs)
            .field("units_per_em", &self.inner.units_per_em)
            .finish()
    }
}

#[derive(Clone, Copy)]
enum Cmd {
    Move(f32, f32),
    Line(f32, f32),
    Quad(f32, f32, f32, f32),
    Cubic(f32, f32, f32, f32, f32, f32),
    Close,
}

/// A recorded outline, so malformed glyphs can be rejected before anything
/// reaches the caller, and so glyphs can be filled more than once.
struct Path {
    cmds: Vec<Cmd>,
    bbox: BBox,
}

impl Default for Path {
    fn default() -> Self {
        Path {
            cmds: Vec::new(),
            bbox: BBox {
                x_min: f32::MAX,
                y_min: f32::MAX,
                x_max: f32::MIN,
                y_max: f32::MIN,
            },
        }
    }
}

impl Path {
    fn grow(&mut self, x: f32, y: f32) {
        self.bbox.x_min = self.bbox.x_min.min(x);
        self.bbox.y_min = self.bbox.y_min.min(y);
        self.bbox.x_max = self.bbox.x_max.max(x);
        self.bbox.y_max = self.bbox.y_max.max(y);
    }

    fn replay(&self, sink: &mut dyn OutlineSink) {
        for &c in &self.cmds {
            match c {
                Cmd::Move(x, y) => sink.move_to(x, y),
                Cmd::Line(x, y) => sink.line_to(x, y),
                Cmd::Quad(x1, y1, x, y) => sink.quad_to(x1, y1, x, y),
                Cmd::Cubic(x1, y1, x2, y2, x, y) => sink.curve_to(x1, y1, x2, y2, x, y),
                Cmd::Close => sink.close(),
            }
        }
    }

    /// Fills the path into `r` with scale `s`, flipping y, then translating.
    fn fill(&self, r: &mut Rasterizer, s: f32, dx: f32, dy: f32) {
        let x = |v: f32| v * s + dx;
        let y = |v: f32| -v * s + dy;
        for &c in &self.cmds {
            match c {
                Cmd::Move(px, py) => r.move_to(x(px), y(py)),
                Cmd::Line(px, py) => r.line_to(x(px), y(py)),
                Cmd::Quad(x1, y1, px, py) => r.quad_to(x(x1), y(y1), x(px), y(py)),
                Cmd::Cubic(x1, y1, x2, y2, px, py) => {
                    r.cubic_to(x(x1), y(y1), x(x2), y(y2), x(px), y(py))
                }
                Cmd::Close => r.close(),
            }
        }
        r.close();
    }
}

impl OutlineSink for Path {
    fn move_to(&mut self, x: f32, y: f32) {
        self.grow(x, y);
        self.cmds.push(Cmd::Move(x, y));
    }

    fn line_to(&mut self, x: f32, y: f32) {
        self.grow(x, y);
        self.cmds.push(Cmd::Line(x, y));
    }

    fn quad_to(&mut self, x1: f32, y1: f32, x: f32, y: f32) {
        self.grow(x1, y1);
        self.grow(x, y);
        self.cmds.push(Cmd::Quad(x1, y1, x, y));
    }

    fn curve_to(&mut self, x1: f32, y1: f32, x2: f32, y2: f32, x: f32, y: f32) {
        self.grow(x1, y1);
        self.grow(x2, y2);
        self.grow(x, y);
        self.cmds.push(Cmd::Cubic(x1, y1, x2, y2, x, y));
    }

    fn close(&mut self) {
        self.cmds.push(Cmd::Close);
    }
}
