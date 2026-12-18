use super::{Action as A, Hud, Panel, draw::*, icons::Icon};
use crate::{config::Mode, files::name, viewer::Viewer};

impl Hud {
    pub(super) fn strip(&mut self, c: &mut Canvas, v: &Viewer, offset: f32) {
        let narrow = c.w() < 535.;
        let tiny = c.w() < 354.;
        let book = v.book();
        let pos = if book.list.is_empty() {
            0
        } else {
            book.pos + 1
        };
        let cur = format!("{pos:02}");
        let total = if book.pending {
            "…".into()
        } else {
            format!("{:02}", book.list.len())
        };
        let px: f32 = if narrow { 12.5 } else { 14. };
        let more = ((cur.len() + total.len()).saturating_sub(5) as f32 * 7.5).min(
            (c.w()
                - if tiny {
                    291.
                } else if narrow {
                    337.
                } else {
                    486.
                })
            .max(0.),
        );
        let (w, h, pad) = if narrow {
            (if tiny { 268. } else { 322. }, 50., 13.)
        } else {
            (478., 58., 21.)
        };
        let w = (w + more).min(c.w() - 6.);
        let b = Box2::new(((c.w() - w) * 0.5).round(), c.h() - h - pad + offset, w, h);
        self.bar = b;
        self.hits.push((A::Pad, b));
        c.glass(b, if narrow { 17. } else { 20. }, false);
        let y = b.cy();
        let sep = |c: &mut Canvas, x: f32| c.rect(Box2::new(x, y - 10., 1., 20.), 0.5, MILK, 47);
        let mut x = b.x + if narrow { 5. } else { 8. };
        let btn = |x: f32, width: f32| Box2::new(x, y - 19., width, 38.);
        let tool = self.menu.is_none();
        let flower = btn(x, if narrow { 38. } else { 60. });
        self.button(c, flower, A::Files, self.menu == Some(Panel::Files), tool);
        c.icon(
            Icon::Flower,
            x + if narrow { 19. } else { 22. },
            y + 0.7,
            if narrow { 28. } else { 31. },
            ROSE,
        );
        if !narrow {
            c.icon(Icon::Down, x + 46.5, y, 13., FAINT);
        }
        x = flower.end() + if narrow { 4. } else { 9. };
        sep(c, x);
        x += if narrow { 4. } else { 9. };
        let active = book.list.len() > 1;
        let fg = if active { MILK } else { MUTED };
        let width = if narrow { 30. } else { 37. };
        for (a, icon) in [(A::Prev, Icon::Prev), (A::Next, Icon::Next)] {
            let area = btn(x, width);
            if active {
                self.button(c, area, a, false, tool);
            }
            c.icon(icon, area.cx(), y, 20., fg);
            x += width;
            if a == A::Prev {
                let count = (if narrow { 64. } else { 76. }) + more;
                let px = px.min((count - 18.) * 1.52 / (cur.len() + total.len()) as f32);
                let center =
                    x + count * 0.5 + (c.width(&cur, px, true) - c.width(&total, px, false)) * 0.5;
                c.right(&cur, center - 9., y, px, true, MILK);
                c.center("/", center, y - 0.4, px - 0.8, false, MUTED);
                c.text(&total, center + 9., y, px, false, FAINT);
                x += count;
            }
        }
        x += if narrow { 4. } else { 9. };
        sep(c, x);
        x += if narrow { 4. } else { 9. };
        let styles = btn(x, if narrow { 38. } else { 121. });
        self.button(c, styles, A::Style, self.menu == Some(Panel::Style), tool);
        let (icon, style_name) = if v.nav.here.dark {
            (Icon::Moon, "Lights Out")
        } else {
            (v.style().mode.into(), v.style().mode.name())
        };
        c.icon(icon, x + 19., y, 20., ROSE);
        if !narrow {
            c.text(style_name, x + 38., y, 14., true, MILK);
            c.icon(Icon::Down, styles.end() - 13., y, 13., FAINT);
        }
        x = styles.end() + if narrow { 1. } else { 3. };
        let shuffle = btn(x, if narrow { 36. } else { 39. });
        self.button(c, shuffle, A::Shuffle, false, tool);
        c.icon(Icon::Shuffle, shuffle.cx(), y, 20., MILK);
        if !tiny {
            x = shuffle.end() + if narrow { 3. } else { 7. };
            sep(c, x);
            let full = btn(x + (b.end() - x - 42.) * 0.5, 38.);
            self.button(c, full, A::Fullscreen, self.full, tool);
            c.icon(
                if self.full {
                    Icon::Collapse
                } else {
                    Icon::Expand
                },
                full.cx(),
                y,
                20.,
                MILK,
            );
        }
        let top = if self.menu.is_none() {
            self.playback(c, v, b)
        } else {
            b.y
        };
        if let Some(panel) = self.menu {
            self.draw_panel(c, v, panel, b);
        } else if let Some(parent) = v.nav.history.back().and_then(|ctx| ctx.book.current()) {
            let label = c
                .fonts
                .elide(&name(parent), 13.5, true, (c.w() - 118.).min(285.));
            let width = c.width(&label, 13.5, true) + 95.;
            let bb = Box2::new(b.cx() - width * 0.5, top - 48., width, 38.);
            c.glass(bb, 14., false);
            self.button(c, bb, A::Back, false, true);
            c.icon(Icon::Return, bb.x + 20., bb.cy(), 17., ROSE);
            c.text(&label, bb.x + 36., bb.cy(), 13.5, true, MILK);
            keycap(c, "Esc", bb.end() - 10., bb.cy());
        }
        if self.menu.is_none()
            && self.tip.is_none()
            && v.nav.history.is_empty()
            && let Some(a) = self.hover
            && let Some(tip) = a.tip(self.full)
            && let Some((_, target)) = self.hits.iter().find(|(act, _)| *act == a)
        {
            let w = c.width(tip, 12.5, true) + 26.;
            let x = (target.cx() - w * 0.5).clamp(4., (c.w() - w - 4.).max(4.));
            let tooltip = Box2::new(x, top - 42., w, 32.);
            c.glass(tooltip, 12., true);
            c.center(tip, tooltip.cx(), tooltip.cy(), 12.5, true, MILK);
        }
    }
    fn draw_panel(&mut self, c: &mut Canvas, v: &Viewer, which: Panel, bar: Box2) {
        self.keyboard.clear();
        let files = which == Panel::Files;
        let content: f32 = if files {
            if v.collection.is_some() { 360. } else { 318. }
        } else {
            327.
        };
        let h = content.min(bar.y - 19.);
        let w = (if files { 314f32 } else { 274. }).min(c.w() - 14.);
        let x = if files { bar.x } else { bar.end() - w };
        let b = Box2::new(x.clamp(5., (c.w() - w - 5.).max(5.)), bar.y - h - 10., w, h);
        self.max_scroll = (content - h).max(0.);
        self.scroll = self.scroll.clamp(0., self.max_scroll);
        c.glass(b, 18., true);
        self.hits.push((A::Pad, b));
        let hit_start = self.hits.len();
        c.clip(b.y + 4., h - 8.);
        let mut y = b.y + 8. - self.scroll;
        let x = b.x + 19.;
        let split =
            |c: &mut Canvas, y: f32| c.rect(Box2::new(b.x + 16., y, b.w - 32., 1.), 0., MILK, 30);
        if files {
            let path = v.book().current();
            let title = path.map(|p| name(p)).unwrap_or_else(|| "Locket".into());
            let info = if let Some(shown) = &v.shown {
                let size = shown.image.original;
                let ext = shown
                    .path
                    .extension()
                    .unwrap_or_default()
                    .to_string_lossy()
                    .to_ascii_uppercase();
                format!("{} × {}   ·   {ext}", size.w, size.h)
            } else {
                "JPEG  ·  PNG  ·  WebP  ·  GIF  ·  Video".into()
            };
            c.label(&title, Box2::new(x, y, b.w - 38., 27.), 15., true, MILK);
            c.label(
                &info,
                Box2::new(x, y + 24., b.w - 38., 22.),
                12.5,
                false,
                FAINT,
            );
            split(c, y + 53.);
            y += 60.;
            self.row(
                c,
                b,
                y,
                A::Open,
                Icon::Photo,
                "Open image or video…",
                "O",
                false,
            );
            y += 36.;
            self.row(
                c,
                b,
                y,
                A::Browse,
                Icon::Folder,
                "Browse folder…",
                "B",
                false,
            );
            y += 36.;
            self.row(
                c,
                b,
                y,
                A::Choose,
                Icon::Mosaic,
                "Choose collection…",
                "C",
                false,
            );
            y += 36.;
            if let Some(root) = &v.collection {
                let mut label = name(root);
                if let Some(n) = v.count() {
                    let unit = if n == 1 { "file" } else { "files" };
                    label.push_str(&format!("   ·   {n} {unit}"));
                }
                c.label(
                    &label,
                    Box2::new(x + 31., y - 2., b.w - 96., 30.),
                    12.5,
                    false,
                    FAINT,
                );
                let forget = Box2::new(b.end() - 44., y, 30., 28.);
                self.button(c, forget, A::Forget, false, true);
                c.icon(Icon::Close, forget.cx(), forget.cy(), 14., FAINT);
                y += 40.;
            }
            split(c, y + 5.);
            y += 12.;
            self.row(
                c,
                b,
                y,
                A::Shuffle,
                Icon::Shuffle,
                "Shuffle prints",
                "S",
                false,
            );
            y += 36.;
            let (glyph, fs) = if self.full {
                (Icon::Collapse, "Exit fullscreen")
            } else {
                (Icon::Expand, "Fullscreen")
            };
            self.row(c, b, y, A::Fullscreen, glyph, fs, "F", false);
            y += 36.;
            split(c, y + 5.);
            y += 12.;
            self.row(c, b, y, A::Quit, Icon::Quit, "Quit Locket", "Q", false);
        } else {
            c.text("S U R R O U N D", x, y + 17., 10.5, true, FAINT);
            y += 34.;
            for (m, key) in [(Mode::Mosaic, "1"), (Mode::Prints, "2"), (Mode::Prism, "3")] {
                self.row(
                    c,
                    b,
                    y,
                    A::Mode(m),
                    m.into(),
                    m.name(),
                    key,
                    v.style().mode == m && !v.nav.here.dark,
                );
                y += 37.;
            }
            self.row(
                c,
                b,
                y,
                A::Dark,
                Icon::Moon,
                "Lights Out",
                "Space",
                v.nav.here.dark,
            );
            y += 37.;
            split(c, y + 7.);
            y += 16.;
            for (density, label, glyph, val) in [
                (false, "Brightness", Icon::Light, v.style().light),
                (true, "Density", Icon::Density, v.style().density),
            ] {
                c.icon(glyph, x + 9., y + 15., 16., FAINT);
                c.text(label, x + 26., y + 15., 13.5, true, MILK);
                c.right(&format!("{val}%"), b.end() - 20., y + 15., 13., false, ROSE);
                let track = Box2::new(x + 4., y + 35., b.w - 46., 4.);
                let handle = if density {
                    val as f32 * 0.01
                } else {
                    (val - 15) as f32 / 85.
                };
                let px = track.x + track.w * handle;
                c.rect(track, 2., 0x544a5d, 256);
                c.rect(
                    Box2 {
                        w: track.w * handle,
                        ..track
                    },
                    2.,
                    ROSE,
                    256,
                );
                let act = A::Level(density);
                if self.focus == Some(act) || self.hover == Some(act) || self.dragging == Some(act)
                {
                    c.disk(px, track.cy(), 9.3, 0x845776);
                }
                c.disk(px, track.cy(), 6.3, ROSE);
                c.disk(px - 0.35, track.cy() - 0.65, 3.4, 0xffe5ef);
                self.hits
                    .push((act, Box2::new(track.x, track.y - 10., track.w, 24.)));
                self.keyboard.push(act);
                y += 54.;
            }
        }
        c.clip(0., c.h());
        for (act, item) in &mut self.hits[hit_start..] {
            // Record the unclipped position so Tab and the arrow keys
            // scroll a focused row into view even on the smallest window.
            let top = item.y - if matches!(act, A::Level(_)) { 26. } else { 0. };
            let delta = (top - b.y - 7.).min(0.) + (item.bottom() - b.bottom() + 7.).max(0.);
            self.bring_into_view.push((*act, delta));
            let bottom = item.bottom().min(b.bottom() - 4.);
            item.y = item.y.max(b.y + 4.);
            item.h = (bottom - item.y).max(0.);
        }
        if self.max_scroll > 0. {
            let height = (h - 28.) * h / content;
            c.rect(
                Box2::new(
                    b.end() - 6.,
                    b.y + 14. + (h - 28. - height) * self.scroll / self.max_scroll,
                    2.,
                    height,
                ),
                1.,
                FAINT,
                140,
            );
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn row(
        &mut self,
        c: &mut Canvas,
        b: Box2,
        y: f32,
        a: A,
        icon: Icon,
        title: &str,
        shortcut: &str,
        selected: bool,
    ) {
        let item = Box2::new(b.x + 7., y, b.w - 14., 36.);
        self.button(c, item, a, selected, true);
        let color = if selected { ROSE } else { MILK };
        c.icon(
            icon,
            item.x + 21.,
            item.cy(),
            18.,
            if selected { ROSE } else { 0xffe2d9e5 },
        );
        c.text(title, item.x + 42., item.cy(), 14., selected, color);
        keycap(c, shortcut, item.end() - 12., item.cy());
    }
}
fn keycap(c: &mut Canvas, label: &str, right: f32, y: f32) {
    let w = (c.width(label, 11.5, true) + 11.).max(20.);
    let b = Box2::new(right - w, y - 10., w, 20.);
    c.rect(b, 5.5, MILK, 13);
    c.ring(b, 5.5, 1., MILK, 27);
    c.center(label, b.cx(), y, 11.5, true, FAINT);
}
