use super::{Action as A, Hud, draw::*, icons::Icon};
use crate::{
    files::{self, Entry, Photo},
    viewer::Viewer,
    wayland::keys,
    work::Task,
};
use std::{io, path::PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Pick {
    Open,
    Browse,
    Collection,
}

pub struct Picker {
    kind: Pick,
    pub dir: Photo,
    home: Photo,
    ticket: u64,
    pub loading: bool,
    hidden: bool,
    query: String,
    pub location: bool,
    entries: Vec<Entry>,
    images: usize,
    matches: Vec<usize>,
    error: Option<String>,
    scroll: usize,
    rows: usize,
    selected: usize,
}
impl Picker {
    pub fn new(kind: Pick, home: Photo, v: &mut Viewer) -> Self {
        let current = v.book().current().and_then(|p| p.parent()).map(Photo::from);
        let dir = if kind == Pick::Collection {
            v.collection.clone().or(current)
        } else {
            current
        }
        .unwrap_or_else(|| home.clone());
        let mut p = Self {
            kind,
            home,
            dir: dir.clone(),
            ticket: 0,
            loading: true,
            hidden: false,
            query: String::new(),
            location: false,
            entries: vec![],
            images: 0,
            matches: vec![],
            error: None,
            scroll: 0,
            rows: 8,
            selected: 0,
        };
        p.go(dir, v);
        p
    }
    fn go(&mut self, path: Photo, v: &mut Viewer) {
        self.dir = path;
        self.query.clear();
        self.location = false;
        self.loading = true;
        self.entries.clear();
        self.images = 0;
        self.matches.clear();
        self.scroll = 0;
        self.selected = 0;
        self.error = None;
        self.ticket = v.ticket();
        v.work.task(Task::Picker(
            self.ticket,
            self.dir.clone(),
            self.kind != Pick::Open,
            self.hidden,
        ));
    }
    pub fn finish(&mut self, ticket: u64, result: io::Result<files::Listing>) {
        if self.ticket != ticket {
            return;
        }
        self.loading = false;
        match result {
            Ok(items) => {
                self.entries = items.entries;
                self.images = items.images;
                self.filter();
            }
            Err(e) => self.error = Some(format!("Could not open this folder · {e}")),
        }
    }
    fn filter(&mut self) {
        let query = self.query.to_lowercase();
        self.matches = (0..self.entries.len())
            .filter(|&i| {
                query.is_empty()
                    || files::name(&self.entries[i].path)
                        .to_lowercase()
                        .contains(&query)
            })
            .collect();
        self.selected = 0;
        self.scroll = 0;
    }
    pub fn wheel(&mut self, direction: isize) {
        self.scroll = self
            .scroll
            .saturating_add_signed(direction * 3)
            .min(self.matches.len().saturating_sub(self.rows));
        self.selected = self
            .selected
            .clamp(self.scroll, self.scroll + self.rows.saturating_sub(1))
            .min(self.matches.len().saturating_sub(1));
    }
    fn step(&mut self, delta: isize) {
        self.selected = self
            .selected
            .saturating_add_signed(delta)
            .min(self.matches.len().saturating_sub(1));
        self.scroll = self
            .scroll
            .clamp(self.selected.saturating_sub(self.rows - 1), self.selected);
    }
    pub fn activate(&mut self, a: A, v: &mut Viewer) -> bool {
        match a {
            A::Close => return true,
            A::Home => self.go(self.home.clone(), v),
            A::Parent => {
                if let Some(parent) = self.dir.parent() {
                    self.go(parent.into(), v);
                }
            }
            A::Location => {
                self.query = self.dir.to_string_lossy().into_owned();
                if !self.query.ends_with('/') {
                    self.query.push('/');
                }
                self.location = true;
            }
            A::PickHere if self.location => {
                let mut path = if self.query == "~" {
                    self.home.to_path_buf()
                } else if let Some(rest) = self.query.strip_prefix("~/") {
                    self.home.join(rest)
                } else {
                    self.dir.join(PathBuf::from(&self.query))
                };
                // Normalize dot segments entered into the location field.
                let mut clean = PathBuf::new();
                for seg in path.components() {
                    match seg {
                        std::path::Component::ParentDir => {
                            clean.pop();
                        }
                        std::path::Component::CurDir => {}
                        _ => clean.push(seg),
                    }
                }
                path = clean;
                if self.kind == Pick::Open
                    && !self.query.ends_with('/')
                    && path.extension().is_some()
                {
                    v.open(path.into());
                    return true;
                }
                self.go(path.into(), v);
            }
            A::PickHere if !self.loading && self.error.is_none() => {
                match self.kind {
                    Pick::Collection => v.choose(Some(self.dir.clone())),
                    Pick::Browse => v.open(self.dir.clone()),
                    Pick::Open => return self.activate(A::Entry(self.selected), v),
                }
                return true;
            }
            A::Entry(i) if !self.location => {
                if let Some(item) = self.matches.get(i).and_then(|j| self.entries.get(*j)) {
                    let path = item.path.clone();
                    if item.dir {
                        self.go(path, v);
                    } else {
                        v.open(path);
                        return true;
                    }
                }
            }
            _ => {}
        }
        false
    }

    pub fn key(&mut self, k: u32, text: Option<&str>, mods: keys::Mods, v: &mut Viewer) -> bool {
        match k {
            keys::ESCAPE if self.location || !self.query.is_empty() => {
                self.query.clear();
                self.location = false;
                self.filter();
            }
            keys::ESCAPE => return true,
            keys::RETURN if self.location || mods.ctrl || self.matches.is_empty() => {
                return self.activate(A::PickHere, v);
            }
            keys::RETURN => return self.activate(A::Entry(self.selected), v),
            keys::UP if mods.alt => return self.activate(A::Parent, v),
            keys::BACKSPACE if !self.query.is_empty() => {
                self.query.pop();
                if !self.location {
                    self.filter();
                }
            }
            keys::BACKSPACE => return self.activate(A::Parent, v),
            keys::UP => self.step(-1),
            keys::DOWN => self.step(1),
            keys::HOME => self.step(-(self.entries.len() as isize)),
            keys::END => self.step(self.entries.len() as isize),
            keys::PAGE_UP => self.step(-(self.rows as isize)),
            keys::PAGE_DOWN => self.step(self.rows as isize),
            _ if mods.ctrl && k == b'h' as u32 => {
                self.hidden = !self.hidden;
                self.go(self.dir.clone(), v);
            }
            _ if mods.ctrl && k == b'l' as u32 => {
                self.location = true;
                self.query.clear();
            }
            _ if mods.ctrl && k == b'u' as u32 => {
                self.query.clear();
                if !self.location {
                    self.filter();
                }
            }
            _ if !mods.ctrl && !mods.alt && !mods.logo => {
                if let Some(s) = text
                    && self.query.len() < 4096
                    && !s.chars().any(char::is_control)
                {
                    if self.query.is_empty() && (s == "/" || s == "~") {
                        self.location = true;
                    }
                    self.query.push_str(s);
                    if !self.location {
                        self.filter();
                    }
                }
            }
            _ => {}
        }
        false
    }
}

impl Hud {
    pub(super) fn draw_picker(&mut self, c: &mut Canvas) {
        let p = self.picker.as_mut().unwrap();
        let w = (c.w() - 20.).min(500.);
        let compact = c.h() < 348.;
        let top = if compact { 82. } else { 109. };
        let footer = if compact { 47. } else { 60. };
        let step = if compact { 28. } else { 34. };
        let limit = if p.kind == Pick::Open {
            11
        } else {
            p.entries.len().clamp(4, 11)
        };
        p.rows = (((c.h() - top - footer - 26.) / step).floor() as usize).clamp(1, limit);
        p.scroll = p.scroll.min(p.matches.len().saturating_sub(p.rows));
        p.step(0);
        let h = p.rows as f32 * step + top + footer;
        let b = Box2::new(
            ((c.w() - w) * 0.5).floor(),
            ((c.h() - h) * 0.5).floor(),
            w,
            h,
        );
        c.rect(Box2::new(0., 0., c.w(), c.h()), 0., 0x0d0713, 99);
        c.glass(b, 21., true);
        self.hits.push((A::Pad, b));
        let title = match p.kind {
            Pick::Open => "Open image or video",
            Pick::Browse => "Browse folder",
            Pick::Collection => "Choose collection",
        };
        let cy = b.y + if compact { 21. } else { 28. };
        c.icon(Icon::Flower, b.x + 29., cy + 1., 25., ROSE);
        c.text(title, b.x + 50., cy, 16., true, MILK);
        let by = b.y + top - 31.;
        let mut icon_button = |c: &mut Canvas, a: A, x: f32, y: f32, icon: Icon| {
            let r = Box2::new(x - 16., y - 16., 32., 32.);
            if self.hover == Some(a) {
                c.rect(r, 10., MILK, 27);
            }
            c.icon(icon, x, y, 18., FAINT);
            self.hits.push((a, r));
        };
        icon_button(c, A::Close, b.end() - 27., cy, Icon::Close);
        icon_button(c, A::Home, b.x + 29., by, Icon::Home);
        icon_button(c, A::Parent, b.x + 63., by, Icon::Up);
        let field = Box2::new(b.x + 84., by - 17., b.w - 100., 34.);
        c.rect(field, 10., 0x090611, 156);
        self.hits.push((A::Location, field));
        let editing = p.location || !p.query.is_empty();
        if editing || self.hover == Some(A::Location) {
            c.ring(field, 10., 1., ROSE, 147);
        }
        let label = if editing {
            p.query.clone() + "│"
        } else {
            p.dir.to_string_lossy().into_owned()
        };
        let mut short = label.as_str();
        if c.width(short, 13., false) > field.w - 34. {
            let mut width = 0.;
            let mut begin = label.len();
            for (i, ch) in label.char_indices().rev().take(160) {
                width += c.width(&ch.to_string(), 13., false);
                if width > field.w - 53. {
                    break;
                }
                begin = i;
            }
            short = &label[begin..];
        }
        c.icon(
            if editing && !p.location {
                Icon::Search
            } else {
                Icon::Folder
            },
            field.x + 16.,
            by,
            15.,
            if editing { ROSE } else { FAINT },
        );
        let visible = if label == short {
            short.to_string()
        } else {
            format!("…{short}")
        };
        c.text(&visible, field.x + 29., by, 13., false, MILK);
        let y = b.y + top;
        c.rect(Box2::new(b.x + 16., y - 5., b.w - 32., 1.), 0., MILK, 25);
        if p.kind != Pick::Open
            && !compact
            && !p.matches.is_empty()
            && b.w >= 394.
            && !p.loading
            && p.error.is_none()
        {
            let count = if p.images == 1 {
                "1 file here".to_string()
            } else {
                format!("{} files here", p.images)
            };
            c.right(&count, b.end() - 54., cy, 12., false, FAINT);
        }
        if p.matches.is_empty() {
            let content = match p.images {
                0 => "No images or videos here".to_owned(),
                1 => "1 media file in this folder".to_owned(),
                n => format!("{n} media files in this folder"),
            };
            let empty = if p.loading {
                "Reading folder…"
            } else if let Some(err) = &p.error {
                err
            } else if !p.query.is_empty() {
                "No matching names"
            } else {
                &content
            };
            let s = c.fonts.elide(empty, 13.5, false, b.w - 45.);
            let center = y + p.rows as f32 * step * 0.5;
            let with_icon = p.rows >= 3 && !p.loading && p.error.is_none();
            if with_icon {
                c.icon(Icon::Prints, b.cx(), center - 13., 26., ROSE);
            }
            c.center(
                &s,
                b.cx(),
                center + if with_icon { 18. } else { 0. },
                13.5,
                false,
                FAINT,
            );
        }
        for (j, &id) in p.matches.iter().skip(p.scroll).take(p.rows).enumerate() {
            let item = &p.entries[id];
            let idx = j + p.scroll;
            let r = Box2::new(b.x + 11., y + j as f32 * step, b.w - 22., step - 1.);
            let act = A::Entry(idx);
            if !p.location {
                self.hits.push((act, r));
                if idx == p.selected || self.hover == Some(act) {
                    c.rect(r, 9., if idx == p.selected { ROSE } else { MILK }, 29);
                }
            }
            c.icon(
                if item.dir {
                    Icon::Folder
                } else if files::video(&item.path) {
                    Icon::Play
                } else {
                    Icon::Photo
                },
                r.x + 21.,
                r.cy(),
                17.,
                if item.dir { ROSE } else { FAINT },
            );
            c.label(
                &files::name(&item.path),
                Box2::new(r.x + 41., r.y, r.w - 75., r.h),
                13.7,
                false,
                MILK,
            );
            if item.dir {
                c.icon(Icon::Next, r.end() - 18., r.cy(), 13., MUTED);
            }
        }
        if p.matches.len() > p.rows {
            let unit = p.rows as f32 * step / p.matches.len() as f32;
            let height = (unit * p.rows as f32).max(9.);
            let offset = (p.rows as f32 * step - height) * p.scroll as f32
                / (p.matches.len() - p.rows) as f32;
            c.rect(
                Box2::new(b.end() - 8., y + offset, 3., height),
                1.5,
                FAINT,
                145,
            );
        }
        let y = b.bottom() - footer + 1.;
        c.rect(Box2::new(b.x + 16., y, b.w - 32., 1.), 0., MILK, 25);
        let main = if p.location {
            "Go"
        } else {
            match p.kind {
                Pick::Open => "Open",
                Pick::Browse => "Browse here",
                Pick::Collection => "Use for prints",
            }
        };
        let w = c.width(main, 13., true) + 37.;
        let r = Box2::new(b.end() - w - 14., y + footer * 0.5 - 17., w, 33.);
        let active = p.location
            || (p.error.is_none() && !p.loading && (p.kind != Pick::Open || !p.matches.is_empty()));
        if active {
            self.hits.push((A::PickHere, r));
        }
        c.rect(
            r,
            11.,
            if self.hover == Some(A::PickHere) {
                0xffffd2e6
            } else {
                ROSE
            },
            if active { 256 } else { 86 },
        );
        c.center(main, r.cx(), r.cy(), 13., true, PLUM);
        let hint = if p.location {
            "Enter to go   ·   Esc to cancel"
        } else if p.kind == Pick::Open {
            "Type to filter   ·   Ctrl+L for path"
        } else {
            if p.kind == Pick::Collection {
                "Includes subfolders   ·   Ctrl+Enter to choose"
            } else {
                "Enter folder   ·   Ctrl+Enter to choose"
            }
        };
        let text = c.fonts.elide(hint, 12., false, r.x - b.x - 28.);
        c.text(&text, b.x + 19., r.cy(), 12., false, FAINT);
    }
}
