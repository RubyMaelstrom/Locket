//! A tabletop made of immutable, lazily painted tiles. Foreground pixels,
//! dimming, the edge treatment, hover and controls never enter this cache.
use crate::{
    cache::Image,
    config::Mode,
    files::{Photo, Photos},
    geometry::{Rect, Size},
    layout::{Layout, Sheet},
    media::Picture,
    pixels::{Raster, lerp, shade},
};
use std::sync::Arc;

const TILE: u32 = 128;
const EMPTY: u8 = u8::MAX;
pub const DESK: u32 = 0xff18151f;
pub const DARK: u32 = 0xff060609;

#[derive(Clone)]
pub struct Plan {
    pub layout: Arc<Layout>,
    pub photos: Photos,
    pub images: Vec<Option<Image>>,
    pub picture: Rect,
}

struct Tile {
    colors: Vec<u32>,
    owners: Vec<u8>,
}
impl Tile {
    fn new(rect: Rect) -> Self {
        let len = rect.size().pixels();
        Self {
            colors: vec![DESK; len],
            owners: vec![EMPTY; len],
        }
    }
}

pub struct Board {
    pub plan: Plan,
    tiles: Vec<Option<Arc<Tile>>>,
}

impl Board {
    /// Keep unchanged tiles even when more of the pile is covered. A new
    /// thumbnail only invalidates the bounds of the paper that owns it.
    pub fn build(plan: Plan, prev: Option<&Board>, stale: impl Fn() -> bool) -> Option<Self> {
        let view = plan.layout.recipe.view;
        let prev = prev.filter(|p| Arc::ptr_eq(&p.plan.layout, &plan.layout));
        let mut changed = vec![true; plan.images.len()];
        if let Some(old) = prev {
            for (i, flag) in changed.iter_mut().enumerate() {
                *flag = match (&plan.images[i], old.plan.images.get(i)) {
                    (None, Some(None)) => false,
                    (Some(new), Some(Some(before))) => !Arc::ptr_eq(before, new),
                    _ => true,
                }
            }
        }
        let mut tiles = Vec::new();
        let mut cover = vec![0u8; (TILE * TILE) as usize];
        let mode = plan.layout.recipe.mode;
        let dirty: Vec<_> = plan
            .layout
            .sheets
            .iter()
            .filter(|s| s.slots().any(|i| changed[i]))
            .collect();
        let ready: Vec<_> = plan
            .layout
            .sheets
            .iter()
            .filter(|s| s.slots().all(|i| plan.images[i].is_some()))
            .collect();
        for y in (0..view.h).step_by(TILE as usize) {
            for x in (0..view.w).step_by(TILE as usize) {
                if stale() {
                    return None;
                }
                let rect = Rect {
                    x,
                    y,
                    w: TILE.min(view.w - x),
                    h: TILE.min(view.h - y),
                };
                if let Some(old) = prev
                    && let Some(tile) = &old.tiles[tiles.len()]
                    && !dirty.iter().any(|s| s.bounds.intersects(rect))
                {
                    tiles.push(Some(tile.clone()));
                } else if plan.picture.covers(rect) {
                    tiles.push(None);
                } else {
                    let mut tile = Tile::new(rect);
                    // A row-span prepass rejects buried photo samples, while
                    // the actual painter still resolves all edge and shadow
                    // blending back-to-front. 128² bytes fit comfortably in L1.
                    let overlap = || {
                        ready
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| s.bounds.intersects(rect))
                    };
                    cover[..rect.size().pixels()].fill(0);
                    if mode == Mode::Prints {
                        for (z, s) in overlap() {
                            // Leave the underlying paper visible through
                            // sprocket holes in the film strips.
                            if s.cells > 1 {
                                continue;
                            }
                            for y in rect.y.max(s.bounds.y)..rect.bottom().min(s.bounds.bottom()) {
                                let span = s.opaque(y);
                                let (left, right) =
                                    (span.start.max(rect.x), span.end.min(rect.right()));
                                if left < right {
                                    let i = ((y - rect.y) * rect.w + left - rect.x) as usize;
                                    cover[i..i + (right - left) as usize].fill(z as u8);
                                }
                            }
                        }
                    }
                    for (z, s) in overlap() {
                        paint_sheet(&mut tile, rect, s, mode, &plan.images, &cover, z as u8);
                    }
                    tiles.push(Some(Arc::new(tile)));
                }
            }
        }
        Some(Self { plan, tiles })
    }
    pub fn view(&self) -> Size {
        self.plan.layout.recipe.view
    }
    pub fn shows_print(&self, picture: Rect) -> bool {
        let view = self.view();
        let cols = view.w.div_ceil(TILE);
        let rim = picture.rim(view) + 1;
        let covered = Rect {
            x: picture.x.saturating_sub(rim),
            y: picture.y.saturating_sub(rim),
            w: picture.w + rim + picture.x.min(rim),
            h: picture.h + rim + picture.y.min(rim),
        };
        for (i, tile) in self.tiles.iter().enumerate() {
            let Some(t) = tile else { continue };
            let x = i as u32 % cols * TILE;
            let y = i as u32 / cols * TILE;
            let stride = TILE.min(view.w - x) as usize;
            if covered.covers(Rect {
                x,
                y,
                w: stride as u32,
                h: TILE.min(view.h - y),
            }) {
                continue;
            }
            if t.owners.iter().enumerate().any(|(j, &id)| {
                id != EMPTY && !covered.contains(x + (j % stride) as u32, y + (j / stride) as u32)
            }) {
                return true;
            }
        }
        false
    }
    fn id(&self, x: u32, y: u32) -> u8 {
        let view = self.view();
        if x >= view.w || y >= view.h {
            return EMPTY;
        }
        let index = (y / TILE) * view.w.div_ceil(TILE) + x / TILE;
        let stride = TILE.min(view.w - (x / TILE) * TILE);
        self.tiles[index as usize].as_ref().map_or(EMPTY, |t| {
            t.owners[((y % TILE) * stride + x % TILE) as usize]
        })
    }
    /// The owner plane is written in paint order, so a rotated, partially
    /// buried card can only be picked in its visible area. Shadows don't hit.
    pub fn hit(&self, x: u32, y: u32, rect: Rect, main: &Photo) -> Option<(u8, Photo)> {
        if rect.contains(x, y) {
            return None;
        }
        let i = self.id(x, y);
        let item = self.plan.photos.get(i as usize)?;
        (item != main).then(|| (i, item.clone()))
    }
}

struct Crop<'a> {
    raster: &'a Raster,
    scale: f32,
    x0: f32,
    y0: f32,
}
impl<'a> Crop<'a> {
    fn new(img: &'a Raster, w: f32, h: f32) -> Self {
        let (iw, ih) = (img.size.w as f32, img.size.h as f32);
        let scale = (iw / w.max(1.)).min(ih / h.max(1.));
        Self {
            raster: img,
            scale,
            x0: (iw - 1.) * 0.5,
            y0: (ih - 1.) * 0.5,
        }
    }
    #[inline]
    fn sample(&self, x: f32, y: f32) -> u32 {
        self.raster
            .sample(x * self.scale + self.x0, y * self.scale + self.y0)
    }
}

fn paint_sheet(
    tile: &mut Tile,
    region: Rect,
    s: &Sheet,
    mode: Mode,
    images: &[Option<Image>],
    cover: &[u8],
    z: u8,
) {
    let x0 = region.x.max(s.bounds.x);
    let x1 = region.right().min(s.bounds.right());
    let y0 = region.y.max(s.bounds.y);
    let y1 = region.bottom().min(s.bounds.bottom());
    let strip = s.cells > 1;
    let across = strip && s.hw > s.hh;
    let iw = (s.hw * 2. - s.edge * 2.).max(1.);
    let ih = (s.hh * 2. - s.edge - s.foot).max(1.);
    let gap = if strip { s.edge * 0.7 } else { 0. };
    let cw = if across {
        (iw + gap) / s.cells as f32 - gap
    } else {
        iw
    };
    let ch = if !across && strip {
        (ih + gap) / s.cells as f32 - gap
    } else {
        ih
    };
    let picture = |id: usize| &images[id].as_ref().unwrap().raster;
    let crops: [Option<Crop>; 3] =
        std::array::from_fn(|i| (i < s.cells).then(|| Crop::new(picture(s.first + i), cw, ch)));
    let row = region.w as usize;
    let corner = (s.edge * 0.17).clamp(0.45, 1.45);
    let lift = 1.4 + s.depth * 3.0;
    let ambient = ((1.0 - s.depth) * 58.).round() as u32;
    let gloss = 0.052 + ((s.spice >> 28) as f32) * 0.004;
    let (gx, gy) = (-0.43 / s.hw, -0.57 / s.hh);
    let tilt_x = 0.36 * lift * s.cos + lift * s.sin;
    let tilt_y = lift * s.cos - 0.36 * lift * s.sin;
    let dark = s.paper & 0x00ff_ffff < 0x00808080;
    let glint = s.spice % 5 <= 1 && s.foot > 13. && !strip;
    let stamp = s.spice % 7 == 2 && s.foot > 18. && !strip;
    let deckle = s.spice % 9 == 2 && s.edge > 5. && !strip && !dark;
    for y in y0..y1 {
        let index = (y - region.y) as usize * row;
        let (start_u, start_v) = s.local(x0 as f32 + 0.5, y as f32 + 0.5);
        for x in x0..x1 {
            let u = start_u + (x - x0) as f32 * s.cos;
            let v = start_v - (x - x0) as f32 * s.sin;
            let i = index + (x - region.x) as usize;
            if cover[i] > z {
                continue;
            }
            let (a, b) = (s.hw - u.abs(), s.hh - v.abs());
            if mode != Mode::Prints {
                if a < 0. || b < 0. {
                    continue;
                }
                let c = crops[0].as_ref().unwrap();
                tile.colors[i] = if mode == Mode::Prism {
                    let (x, y) = ((u / s.hw).abs(), (v / s.hh).abs());
                    let (major, minor) = (x.max(y), x.min(y));
                    let scale = c.raster.size.w.min(c.raster.size.h) as f32 * 0.70;
                    c.raster.sample(
                        c.x0 + (major - 0.505) * scale,
                        c.y0 + (minor - 0.47) * scale,
                    )
                } else if a < 1. && u > 0. || b < 1. && v > 0. {
                    DESK
                } else {
                    c.sample(u, v)
                };
                tile.owners[i] = s.first as u8;
                continue;
            }
            let mut edge = if a < corner && b < corner {
                corner - ((a - corner).powi(2) + (b - corner).powi(2)).sqrt()
            } else {
                a.min(b)
            };
            if deckle && edge < 4.0 {
                let t = if a < b { v + s.hh } else { u + s.hw };
                let period = (s.edge * 0.77).clamp(5., 10.);
                let q = (t / period).fract() - 0.5;
                edge -= period * q * q * 0.91;
            }
            // A tight contact seam plus a soft offset shadow. The curved
            // corner distance keeps the shadow from looking like a bevel.
            let mut under = tile.colors[i];
            if edge < 0.5 {
                let dx = ((u - tilt_x).abs() - s.hw).max(0.);
                let dy = ((v - tilt_y).abs() - s.hh).max(0.);
                let d2 = dx * dx + dy * dy;
                if d2 > 472. {
                    continue;
                }
                let outer = (1. - d2 / 472.) / (1. + d2 * 0.022);
                let contact = 1. / (1. + edge.min(0.).powi(2) * 0.4);
                let k = 1. - (1. - 0.48 * outer) * (1. - 0.48 * contact);
                under = lerp(under, 0x090511, (k * 256.) as u32);
                if edge < -0.5 {
                    tile.colors[i] = under;
                    continue;
                }
            }
            let (mut px, mut py) = (u + iw * 0.5, v + s.hh - s.edge);
            let cell = if strip {
                let lane = if across { &mut px } else { &mut py };
                let step = if across { cw + gap } else { ch + gap };
                let n = ((*lane / step) as usize).min(s.cells - 1);
                *lane -= n as f32 * step;
                n
            } else {
                0
            };
            let inner = px.min(cw - px).min(py.min(ch - py));
            let mut cut = false;
            let mut color = if inner >= 0.5 {
                crops[cell]
                    .as_ref()
                    .unwrap()
                    .sample(px - cw * 0.5, py - ch * 0.5)
            } else {
                // Subtle tooth, a warm paper stock and a highlight on the
                // two edges facing the light. Printed area remains clean.
                let texture = (x.wrapping_mul(314159).wrapping_add(y.wrapping_mul(271828))
                    ^ s.spice)
                    .wrapping_mul(0x9e3779b9);
                let mut p = shade(s.paper, (248 + (texture >> 29)).min(256));
                if strip && dark {
                    let (depth, run) = if across { (b, u + s.hw) } else { (a, v + s.hh) };
                    let pitch = 1.18 * s.edge;
                    let hole = ((depth - 0.49 * s.edge).abs() - 0.195 * s.edge)
                        .max(((run / pitch).fract() - 0.5).abs() * pitch - 0.31 * s.edge);
                    if hole < 1. {
                        let recessed = lerp(under, 0x1f0b11, 82);
                        p = lerp(p, recessed, ((1. - hole).min(1.) * 256.) as u32);
                        cut = hole < 0.5;
                    }
                }
                if stamp && s.foot > 0. {
                    let dx = (u + s.hw - s.foot * 0.94) / s.foot;
                    let dy = (v - s.hh + s.foot * 0.49) / s.foot;
                    if dx.abs() < 0.35 && dy.abs() < 0.35 {
                        let r = (dx * dx + dy * dy).sqrt();
                        let petals = (5. * dy.atan2(dx)).sin() * 0.054 + 0.198;
                        let k = ((petals - r) * s.foot + 0.5).clamp(0., 1.);
                        p = lerp(
                            p,
                            if r < 0.065 { 0xffffd684 } else { 0xffc07483 },
                            (k * 215.) as u32,
                        );
                    }
                }
                if edge < 1.4 {
                    p = if (a < b && u < 0.) || (a >= b && v < 0.) {
                        lerp(p, 0xfffafa, if dark { 48 } else { 130 })
                    } else {
                        shade(p, 208)
                    };
                }
                if inner > -0.8 {
                    p = shade(p, 220);
                    if inner > -0.5 {
                        let photo = crops[cell]
                            .as_ref()
                            .unwrap()
                            .sample(px - cw * 0.5, py - ch * 0.5);
                        p = lerp(p, photo, ((inner + 0.5) * 256.) as u32);
                    }
                }
                if glint {
                    let x = (u - s.hw + s.foot * 0.83).abs();
                    let y = (v - s.hh + s.foot * 0.5).abs();
                    if x + y < 10. {
                        let d = x * y * 0.72 + 0.16 * (x + y);
                        p = lerp(
                            p,
                            if dark { 0xffffd591 } else { 0xffc08642 },
                            ((1. - d * 0.74).clamp(0., 1.) * 256.) as u32,
                        );
                    }
                }
                p
            };
            if !cut {
                // A little skylight across glossy stock. The plum shadow
                // gets stronger farther down the stack, without touching
                // the foreground or changing as the user pages.
                let shine = (u * gx + v * gy - 0.28).max(0.);
                if shine > 0. {
                    color = lerp(color, 0xffe8df, (shine * shine * gloss * 470.) as u32);
                }
                color = lerp(color, 0x180f20, ambient);
            }
            if edge < 0.5 {
                color = lerp(under, color, ((edge + 0.5) * 256.) as u32);
            }
            tile.colors[i] = color;
            if edge >= 0. && !cut {
                tile.owners[i] = (s.first + cell) as u8;
            }
        }
    }
}

/// Draw only uncovered pixels. Shadow and two keylines are clipped to the
/// margins. The foreground is copied last, with no blending or adjustment.
pub struct Scene<'a> {
    pub view: Size,
    pub foreground: &'a Picture,
    pub frame: Option<&'a Raster>,
    pub board: Option<&'a Board>,
    pub main: &'a Photo,
    pub light: u8,
    pub hover: Option<u8>,
    pub dark: bool,
}
impl Scene<'_> {
    pub fn render(&self, dest: &mut [u32]) {
        let view = self.view;
        let rect = view.fit(self.foreground.original);
        if rect.size() != view {
            if self.dark {
                dest.fill(DARK);
            } else {
                self.margins(dest, rect);
            }
        }
        self.frame
            .unwrap_or(&self.foreground.raster)
            .blit_fit(dest, view, rect);
    }
    fn margins(&self, dest: &mut [u32], rect: Rect) {
        let view = self.view;
        let sides = rect.w < view.w;
        let ink = if sides {
            self.foreground.sides
        } else {
            self.foreground.bands
        };
        let rim = rect.rim(view);
        let gap = rect.gap(view);
        let board = self.board.filter(|b| b.view() == view);
        if board.is_none() {
            // First frame and an absent/empty library need no tile walk.
            for (y, row) in dest.chunks_exact_mut(view.w as usize).enumerate() {
                let y = y as u32;
                if sides {
                    let (before, rest) = row.split_at_mut(rect.x as usize);
                    let after = &mut rest[rect.w as usize..];
                    for side in [&mut *before, &mut *after] {
                        side.fill(DESK);
                    }
                    for (i, p) in before.iter_mut().rev().take(rim as usize + 1).enumerate() {
                        *p = if i < rim as usize {
                            ink.accent
                        } else {
                            ink.key
                        };
                    }
                    for (i, p) in after.iter_mut().take(rim as usize + 1).enumerate() {
                        *p = if i < rim as usize {
                            ink.accent
                        } else {
                            ink.key
                        };
                    }
                } else if y < rect.y || y >= rect.bottom() {
                    let d = if y < rect.y {
                        rect.y - y
                    } else {
                        y - rect.bottom() + 1
                    };
                    row.fill(if d <= rim {
                        ink.accent
                    } else if d == rim + 1 {
                        ink.key
                    } else {
                        DESK
                    });
                }
            }
            return;
        }
        let duplicate = board
            .and_then(|b| b.plan.photos.iter().position(|p| p == self.main))
            .map(|i| i as u8)
            .unwrap_or(EMPTY);
        let w = view.w as usize;
        let light = self.light as f32 * 2.56;
        let last = if sides { rect.right() } else { rect.bottom() };
        let first = if sides { rect.x } else { rect.y };
        let dim: Vec<_> = (0..=gap.div_ceil(2))
            .map(|d| {
                let a = d as f32 / (view.w.min(view.h) as f32 * 0.020).max(4.);
                let halo =
                    (1. - 0.64 / (1. + a * a)) * (1. - 0.10 * (d as f32 * 2. / gap as f32).powi(2));
                ((halo * light + 0.5) as u32, (halo * 249.) as u32)
            })
            .collect();
        let tiles_x = view.w.div_ceil(TILE);
        for (j, y) in (0..view.h).step_by(TILE as usize).enumerate() {
            for (i, x) in (0..view.w).step_by(TILE as usize).enumerate() {
                let chunk = Rect {
                    x,
                    y,
                    w: TILE.min(view.w - x),
                    h: TILE.min(view.h - y),
                };
                if rect.covers(chunk) {
                    continue;
                }
                let tile = board.and_then(|b| b.tiles[j * tiles_x as usize + i].as_deref());
                for py in y..chunk.bottom() {
                    if !sides && (first..last).contains(&py) {
                        continue;
                    }
                    let out = &mut dest[py as usize * w + x as usize..][..chunk.w as usize];
                    let start = ((py - y) * chunk.w) as usize;
                    for (offset, p) in out.iter_mut().enumerate() {
                        let coord = if sides { x + offset as u32 } else { py };
                        let d = if coord < first {
                            first - coord
                        } else if coord >= last {
                            coord - last + 1
                        } else {
                            continue;
                        };
                        if d <= rim {
                            *p = ink.accent;
                            continue;
                        }
                        if d == rim + 1 {
                            *p = ink.key;
                            continue;
                        }
                        let Some(t) = tile else {
                            *p = DESK;
                            continue;
                        };
                        let k = start + offset;
                        let id = t.owners[k];
                        if id == duplicate && duplicate != EMPTY {
                            *p = DESK;
                            continue;
                        }
                        let (normal, hover) = dim[d as usize];
                        *p = shade(
                            t.colors[k],
                            if self.hover == Some(id) {
                                hover
                            } else {
                                normal
                            },
                        );
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Recipe;
    use crate::pixels::Ink;
    use std::path::Path;
    fn picture(size: Size, p: u32) -> Picture {
        Picture {
            motion: Default::default(),
            original: size,
            identity: (1, p as u64),
            raster: Raster::new(size, p),
            sides: Ink {
                accent: 0xffabcabc,
                key: 0xffabcdef,
            },
            bands: Ink {
                accent: 0xffbacbac,
                key: 0xff123456,
            },
        }
    }
    fn plan(view: Size, rect: Rect) -> Plan {
        let count = 35;
        let photos = Arc::new(
            (0..count)
                .map(|i| Photo::from(Path::new(&format!("{i}.png"))))
                .collect(),
        );
        let images = (0..count)
            .map(|i| Some(Arc::new(picture(Size::new(3, 2), 0xff776655 + i as u32))))
            .collect();
        Plan {
            layout: Layout::new(Recipe {
                view,
                seed: 731,
                mode: Mode::Prints,
                density: 55,
                count,
            }),
            photos,
            images,
            picture: rect,
        }
    }
    #[test]
    fn exact_fit_no_outline_even_if_a_board_is_present() {
        let view = Size::new(128, 72);
        let main = Photo::from(Path::new("main"));
        let board = Board::build(plan(view, Rect::default()), None, || false).unwrap();
        let mut dest = vec![0; view.pixels()];
        for gap in 0..=7 {
            let pic = picture(Size::new(128 - gap, 72), 0xffa05070);
            let scene = Scene {
                frame: None,
                view,
                foreground: &pic,
                board: Some(&board),
                main: &main,
                light: 15,
                hover: Some(5),
                dark: false,
            };
            scene.render(&mut dest);
            let rect = view.fit(pic.original);
            for y in 0..view.h {
                for x in 0..view.w {
                    let pixel = dest[(y * view.w + x) as usize];
                    if rect.contains(x, y) {
                        assert_eq!(pixel, 0xffa05070);
                    } else if x + 1 == rect.x || x == rect.right() {
                        assert_eq!(pixel, pic.sides.accent);
                    }
                }
            }
        }
    }
    #[test]
    fn hit_test_respects_z_rotation_and_foreground_occlusion() {
        let view = Size::new(640, 360);
        let rect = view.fit(Size::new(2, 3));
        let main = Photo::from(Path::new("main"));
        let board = Board::build(plan(view, rect), None, || false).unwrap();
        assert!(board.shows_print(rect));
        let mut overlaps = 0;
        for x in (0..view.w).step_by(4) {
            for y in (0..view.h).step_by(4) {
                let hit = board.hit(x, y, rect, &main);
                if rect.contains(x, y) {
                    assert_eq!(hit, None);
                    continue;
                }
                let mut cards = board.plan.layout.sheets.iter().rev().filter_map(|s| {
                    let (u, v) = s.local(x as f32 + 0.5, y as f32 + 0.5);
                    let edge = (s.hw - u.abs()).min(s.hh - v.abs());
                    (edge >= 0.).then_some((s, edge))
                });
                if let Some((s, edge)) = cards.next()
                    && edge > 4.
                    && s.cells == 1
                    && cards.next().is_some()
                {
                    let (id, file) = hit.unwrap();
                    assert!(s.slots().contains(&usize::from(id)));
                    assert_eq!(file, board.plan.photos[id as usize]);
                    overlaps += 1;
                }
            }
        }
        assert!(overlaps > 2000);
    }
    #[test]
    fn film_cells_hit_separately_and_perforations_pass_through() {
        let view = Size::new(1600, 900);
        let mut p = plan(view, Rect::default());
        let s = p
            .layout
            .sheets
            .iter()
            .find(|s| s.cells == 3)
            .unwrap()
            .clone();
        // A film strip isolated on bare desk. The same points must not
        // select a frame through a perforation in the strip.
        p.layout = Arc::new(Layout {
            recipe: p.layout.recipe,
            sheets: vec![s.clone()],
        });
        let table = Board::build(p, None, || false).unwrap();
        assert!(s.hh > s.hw);
        let project = |u: f32, v: f32| {
            (
                (s.x + u * s.cos - v * s.sin) as u32,
                (s.y + v * s.cos + u * s.sin) as u32,
            )
        };
        let main = Photo::from(Path::new("main"));
        for i in 0..3 {
            let (x, y) = project(0., (i as f32 - 1.) * s.hh * 2. / 3.);
            let hit = table.hit(x, y, Rect::default(), &main).unwrap();
            assert_eq!(hit.0 as usize, s.first + i);
            assert_eq!(hit.1, table.plan.photos[s.first + i]);
        }
        let pitch = 1.18 * s.edge;
        let (x, y) = project(-s.hw + 0.49 * s.edge, -s.hh + 8.5 * pitch);
        assert!(table.hit(x, y, Rect::default(), &main).is_none());
        let (x, y) = project(-s.hw + 0.49 * s.edge, -s.hh + 8. * pitch);
        assert!(table.hit(x, y, Rect::default(), &main).is_some());
    }

    #[test]
    fn changing_aspect_reveals_the_same_pile() {
        let view = Size::new(800, 480);
        let a = view.fit(Size::new(1, 2));
        let b = view.fit(Size::new(4, 1));
        let first = Board::build(plan(view, a), None, || false).unwrap();
        let mut next = first.plan.clone();
        next.picture = b;
        let second = Board::build(next, Some(&first), || false).unwrap();
        let top_left = |board: &Board| board.tiles[0].clone().unwrap();
        assert!(Arc::ptr_eq(&top_left(&first), &top_left(&second)));
        let third = Board::build(first.plan.clone(), Some(&second), || false).unwrap();
        let again = Board::build(third.plan.clone(), None, || false).unwrap();
        for (old, new) in third.tiles.iter().zip(again.tiles.iter()) {
            if let Some(tile) = new {
                assert_eq!(tile.colors, old.as_ref().unwrap().colors);
                assert_eq!(tile.owners, old.as_ref().unwrap().owners);
            }
        }
    }
    #[test]
    fn changed_print_dirties_only_intersecting_tiles() {
        let view = Size::new(768, 432);
        let rect = view.fit(Size::new(1, 2));
        let first = Board::build(plan(view, rect), None, || false).unwrap();
        let mut next = first.plan.clone();
        let slot = next.layout.visible(rect)[0];
        next.images[slot] = Some(Arc::new(picture(Size::new(10, 12), 0xff994122)));
        let second = Board::build(next.clone(), Some(&first), || false).unwrap();
        let fresh = Board::build(next, None, || false).unwrap();
        let mut reused = 0;
        let mut changed = 0;
        for ((a, b), c) in first
            .tiles
            .iter()
            .zip(second.tiles.iter())
            .zip(fresh.tiles.iter())
        {
            if let (Some(a), Some(b), Some(c)) = (a, b, c) {
                if Arc::ptr_eq(a, b) {
                    reused += 1;
                } else {
                    changed += 1;
                }
                assert_eq!(b.colors, c.colors);
                assert_eq!(b.owners, c.owners);
            }
        }
        assert!(reused > 0 && changed > 0);
        assert!(Board::build(first.plan.clone(), None, || true).is_none());
    }
}
