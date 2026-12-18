//! The event loop sleeps on the display socket and a worker eventfd.
//! Playback workers signal only when a new frame or state change is due.
use crate::{
    config::{Locations, Mode},
    files::{Photo, name},
    geometry::Size,
    media::Motion,
    sys,
    ui::{Action as A, Fonts, Hud, Panel, Pick, Picker},
    viewer::Viewer,
    wayland::{self, CursorShape, Event, Wayland, WindowOpts, keys},
    work::{Task, Update, playback::Control},
};
use std::{
    io,
    time::{Duration, Instant},
};

#[derive(Clone, PartialEq, Eq)]
enum Target {
    Control(A),
    Print(Photo),
    Picture,
}

struct Desktop {
    v: Viewer,
    window: Wayland,
    hud: Hud,
    home: Photo,
    fonts: Box<Fonts>,
    title: String,
    pixels: Vec<u32>,
    down: Option<Target>,
    double: Option<(Instant, f32, f32)>,
    last_scroll: Option<Instant>,
    done: bool,
    icon_set: bool,
}

pub fn run(v: Viewer, dirs: &Locations, fullscreen: bool) -> io::Result<()> {
    let title = v.title();
    let window = Wayland::connect(
        &title,
        "locket",
        (v.view.w, v.view.h),
        &WindowOpts {
            fullscreen,
            trace: v.trace.enabled,
        },
    )?;
    v.trace.event(format_args!("event=configured"));
    v.work.task(Task::Fonts);
    Desktop {
        v,
        window,
        title,
        home: Photo::from(dirs.home.clone()),
        fonts: Box::default(),
        hud: Hud::new(false),
        pixels: vec![],
        down: None,
        double: None,
        last_scroll: None,
        done: false,
        icon_set: false,
    }
    .run()
}

impl Desktop {
    fn run(&mut self) -> io::Result<()> {
        loop {
            self.window.tick(Instant::now());
            while let Some(event) = self.window.events.pop_front() {
                self.event(event)?;
            }
            if self.done {
                return Ok(());
            }
            self.v.work.wake.drain();
            while let Ok(event) = self.v.work.rx.try_recv() {
                match event {
                    Update::Entries { ticket, result } => {
                        if let Some(p) = self.hud.picker.as_mut() {
                            p.finish(ticket, result);
                            self.v.redraw = true;
                        }
                    }
                    Update::Fonts(f) => {
                        self.fonts = f;
                        if self.hud.shown || self.v.error.is_some() {
                            self.v.redraw = true;
                        }
                    }
                    Update::Dropped(offer, path) => {
                        self.window.finish_drop(offer, path.is_some());
                        if let Some(path) = path {
                            self.hud.close();
                            self.v.open(path.into());
                        } else {
                            self.hud.toast("Drop a local image, video or folder".into());
                        }
                        self.v.redraw = true;
                    }
                    other => {
                        if self.hud.shown
                            && matches!(&other, Update::Folder { .. } | Update::Collection { .. })
                        {
                            self.v.redraw = true;
                        }
                        self.v.update(other);
                    }
                }
            }
            self.v.tick_playback();
            if std::mem::take(&mut self.v.needs_picker) {
                self.picker(Pick::Open);
            }
            if let Some(s) = self.v.message.take() {
                self.hud.toast(s);
                self.v.redraw = true;
            }
            self.v.redraw |= self.hud.tick(Instant::now());
            if self.v.redraw
                && self.window.can_draw()
                && (self.v.shown.is_some() || !self.v.loading || self.hud.picker.is_some())
            {
                self.frame()?;
            }
            self.cursor();
            self.window.flush();
            let mut poll = [
                sys::pollfd {
                    fd: self.window.fd(),
                    events: sys::POLLIN,
                    revents: 0,
                },
                sys::pollfd {
                    fd: self.v.work.wake.raw(),
                    events: sys::POLLIN,
                    revents: 0,
                },
            ];
            let now = Instant::now();
            let deadline = [self.window.next_repeat(), self.hud.deadline(now)]
                .into_iter()
                .flatten()
                .min();
            let timeout = deadline
                .map(|t| {
                    t.saturating_duration_since(now)
                        .as_micros()
                        .div_ceil(1000)
                        .min(i32::MAX as u128) as i32
                })
                .unwrap_or(-1);
            sys::poll_fds(&mut poll, timeout)?;
            if poll[0].revents != 0 {
                self.window.dispatch()?;
            }
        }
    }
    fn frame(&mut self) -> io::Result<()> {
        let title = self.v.title();
        if title != self.title {
            self.window.set_title(&title);
            self.title = title;
        }
        self.pixels.resize(self.v.view.pixels(), 0);
        let hover = self.hovered_print().map(|(i, _)| i);
        self.v.scene(&mut self.pixels, hover);
        self.hud.draw(
            &self.v,
            &mut self.pixels,
            self.window.scale(),
            &mut self.fonts,
        );
        self.window.present(
            &self.pixels,
            self.v.view.w,
            self.v.view.h,
            self.v.next_frame(),
        )?;
        self.v.committed();
        if !self.icon_set {
            self.window.set_icon(&[Hud::window_icon()]);
            self.icon_set = true;
        }
        // Re-evaluate after a popup or resize created a different set of targets.
        let old = self.hud.hover;
        self.hud.recalc();
        self.v.redraw |= old != self.hud.hover;
        Ok(())
    }
    fn picker(&mut self, kind: Pick) {
        self.hud.close();
        self.hud.picker = Some(Picker::new(kind, self.home.clone(), &mut self.v));
        self.v.redraw = true;
    }
    fn pointer_pixel(&self) -> Option<(u32, u32)> {
        let (x, y) = self.hud.pointer?;
        let sc = self.window.scale();
        Some(((x * sc) as u32, (y * sc) as u32))
    }
    fn hit(&self) -> Option<(u8, Photo)> {
        let (x, y) = self.pointer_pixel()?;
        self.v.hit(x, y)
    }
    fn over_finished_video(&self) -> bool {
        self.hud.menu.is_none()
            && self.hud.picker.is_none()
            && self.hud.hover.is_none()
            && self
                .pointer_pixel()
                .is_some_and(|(x, y)| self.v.can_replay_at(x, y))
    }
    fn hovered_print(&self) -> Option<(u8, Photo)> {
        if self.hud.shown
            && self.hud.menu.is_none()
            && self.hud.picker.is_none()
            && self.hud.hover.is_none()
        {
            self.hit()
        } else {
            None
        }
    }
    fn target(&self) -> Target {
        if let Some(a) = self.hud.hit() {
            return Target::Control(a);
        }
        if self.hud.picker.is_some() || self.hud.menu.is_some() {
            return Target::Control(A::Close);
        }
        if let Some((_, p)) = self.hit() {
            return Target::Print(p);
        }
        Target::Picture
    }
    fn resize_edge(&self) -> Option<(u32, CursorShape)> {
        if !self.window.csd || self.window.fullscreen || self.window.maximized || self.window.tiled
        {
            return None;
        }
        let (x, y) = self.hud.pointer?;
        let s = self.window.scale();
        let horizontal = if x < 5. {
            4
        } else if x > self.v.view.w as f32 / s - 5. {
            8
        } else {
            0
        };
        let vertical = if y < 5. {
            1
        } else if y > self.v.view.h as f32 / s - 5. {
            2
        } else {
            0
        };
        let edge = horizontal | vertical;
        let cursor = match edge {
            1 => CursorShape::NResize,
            2 => CursorShape::SResize,
            4 => CursorShape::WResize,
            8 => CursorShape::EResize,
            5 => CursorShape::NwResize,
            6 => CursorShape::SwResize,
            9 => CursorShape::NeResize,
            10 => CursorShape::SeResize,
            _ => return None,
        };
        Some((edge, cursor))
    }
    fn cursor(&mut self) {
        let shape = if !self.hud.shown && self.v.error.is_none() && self.hud.hover != Some(A::Start)
        {
            CursorShape::Hidden
        } else if let Some((_, c)) = self.resize_edge() {
            c
        } else if self.hud.hover.is_some_and(|a| a != A::Pad)
            || self.hud.dragging.is_some()
            || self.over_finished_video()
        {
            CursorShape::Pointer
        } else if self.hovered_print().is_some() {
            CursorShape::ZoomIn
        } else {
            CursorShape::Default
        };
        self.window.set_cursor(shape);
    }
    fn event(&mut self, event: Event) -> io::Result<()> {
        match event {
            Event::Close => self.done = true,
            Event::Configure => {
                let size: Size = self.window.buffer_size().into();
                if !size.valid_view() {
                    return Err(io::Error::other("Drawable exceeds the 32 Mi pixel limit"));
                }
                if self.hud.full != self.window.fullscreen {
                    self.hud.full = self.window.fullscreen;
                    self.v.redraw = true;
                }
                self.v.resize(size);
            }
            Event::Presentation { id, nanos } => self.v.trace.feedback(id, nanos),
            Event::Frame => {}
            Event::PointerEnter { x, y } => {
                self.hud.pointer = Some((x, y));
                self.hud.recalc();
            }
            Event::PointerLeave => {
                self.v.redraw |= self.hud.shown;
                self.hud.pointer = None;
                self.hud.recalc();
                self.hud.dragging = None;
                self.down = None;
            }
            Event::PointerMotion { x, y } => {
                let old = (
                    self.hud.shown,
                    self.hud.focus,
                    self.hud.hover,
                    self.hovered_print(),
                );
                let fading = self.hud.fading(Instant::now());
                self.hud.pointer = Some((x, y));
                self.hud.focus = None;
                self.hud.wake();
                self.hud.recalc();
                let new = (
                    self.hud.shown,
                    self.hud.focus,
                    self.hud.hover,
                    self.hovered_print(),
                );
                self.v.redraw |= new != old || fading;
                if self.hud.dragging == Some(A::Seek) {
                    self.v.redraw = true;
                } else if let Some(A::Level(density)) = self.hud.dragging
                    && let Some(value) = self.hud.fraction(density)
                {
                    self.v.set_level(density, value);
                }
            }
            Event::Button { button, pressed } => self.button(button, pressed),
            Event::Scroll { dx, dy, wheel } => {
                self.wheel(if dy.abs() >= dx.abs() { dy } else { dx }, wheel)
            }
            Event::Key {
                sym,
                text,
                pressed: true,
                repeat,
            } => self.key(keys::normalize(sym), text.as_deref(), repeat),
            Event::Focus(focused) => {
                if !focused {
                    self.hud.dragging = None;
                    self.down = None;
                }
            }
            Event::DragEnter => {
                self.hud.drop = true;
                self.v.redraw = true;
            }
            Event::DragLeave => {
                self.hud.drop = false;
                self.v.redraw = true;
            }
            Event::Drop { offer } => {
                self.hud.drop = false;
                self.v.redraw = true;
                if let Some(fd) = self.window.receive_drop(offer, "text/uri-list") {
                    self.v.work.task(Task::Drop(offer, fd));
                } else {
                    self.window.finish_drop(offer, false);
                }
            }
            _ => {}
        }
        Ok(())
    }
    fn wheel(&mut self, d: f32, wheel: bool) {
        if d == 0. {
            return;
        }
        let delta = if d < 0. { -1 } else { 1 };
        if let Some(p) = self.hud.picker.as_mut() {
            p.wheel(delta);
            self.v.redraw = true;
            return;
        }
        if let Some(A::Level(density)) = self.hud.hit() {
            self.adjust(density, -5 * delta as i16);
        } else if self.hud.menu.is_some() {
            self.hud.menu_scroll(36. * delta as f32);
            self.v.redraw = true;
        } else {
            let now = Instant::now();
            if !wheel
                && self
                    .last_scroll
                    .is_some_and(|t| now.duration_since(t) < Duration::from_millis(125))
            {
                return;
            }
            self.last_scroll = Some(now);
            self.v.page(delta);
        }
    }
    fn button(&mut self, button: u32, pressed: bool) {
        use wayland::*;
        if button != BTN_LEFT {
            if pressed {
                match button {
                    BTN_RIGHT => self.activate(if self.hud.picker.is_some() {
                        A::Close
                    } else {
                        A::Files
                    }),
                    BTN_SIDE | BTN_BACK => self.escape(),
                    BTN_MIDDLE if !self.window.fullscreen => self.window.start_move(),
                    _ => {}
                }
            }
            return;
        }
        if pressed {
            if let Some((edge, _)) = self.resize_edge() {
                self.window.start_resize(edge);
                return;
            }
            self.down = Some(self.target());
            if let Some(Target::Control(A::Level(density))) = self.down {
                self.hud.dragging = Some(A::Level(density));
                if let Some(value) = self.hud.fraction(density) {
                    self.v.set_level(density, value);
                }
            } else if self.down == Some(Target::Control(A::Seek)) {
                self.hud.dragging = Some(A::Seek);
                self.v.redraw = true;
            }
            return;
        }
        if let Some(drag) = self.hud.dragging.take() {
            if drag == A::Seek
                && let Motion::Video(info) = self.v.motion()
                && let Some(t) = self.hud.progress(A::Seek)
            {
                self.v.control(Control::Seek(f64::from(t) * info.duration));
            }
            self.down = None;
            self.v.redraw = true;
            return;
        }
        let Some(target) = self.down.take() else {
            return;
        };
        if self.target() != target {
            return;
        }
        match target {
            Target::Control(a) => self.activate(a),
            Target::Print(p) => {
                self.v.trace.event(format_args!(
                    "event=visit file={:?} depth={}",
                    name(&p),
                    self.v.nav.history.len() + 1
                ));
                self.v.visit(p);
                self.hud.wake();
            }
            Target::Picture => {
                let (x, y) = self.hud.pointer.unwrap_or_default();
                let now = Instant::now();
                if self.double.take().is_some_and(|(t, u, v)| {
                    now.duration_since(t).as_millis() < 400 && (x - u).abs() + (y - v).abs() < 9.
                }) {
                    self.window.set_fullscreen(!self.window.fullscreen);
                } else {
                    self.double = Some((now, x, y));
                    if self.over_finished_video() {
                        self.v.control(Control::Toggle);
                    }
                    if self.hud.shown && self.v.shown.is_some() {
                        self.hud.hide();
                    } else {
                        self.hud.wake();
                    }
                    self.v.redraw = true;
                }
            }
        }
    }
    fn adjust(&mut self, density: bool, d: i16) {
        let style = self.v.style();
        let val = if density { style.density } else { style.light };
        self.v
            .set_level(density, (i16::from(val) + d).clamp(0, 100) as u8);
    }
    fn activate(&mut self, action: A) {
        self.v.redraw = true;
        if let Some(p) = self.hud.picker.as_mut() {
            if p.activate(action, &mut self.v) {
                self.hud.close();
            }
            return;
        }
        match action {
            A::Files => {
                self.hud.panel(Panel::Files);
                return;
            }
            A::Style => {
                self.hud.panel(Panel::Style);
                return;
            }
            A::Open => {
                self.picker(Pick::Open);
                return;
            }
            A::Browse => {
                self.picker(Pick::Browse);
                return;
            }
            A::Choose => {
                self.picker(Pick::Collection);
                return;
            }
            A::Start | A::Play | A::Mute | A::Loop => {
                self.v.control(match action {
                    A::Mute => Control::Mute,
                    A::Loop => Control::Loop,
                    _ => Control::Toggle,
                });
                self.hud.wake();
                return;
            }
            A::Forget => self.v.choose(None),
            A::Prev => self.v.page(-1),
            A::Next => self.v.page(1),
            A::Fullscreen => self.window.set_fullscreen(!self.window.fullscreen),
            A::Shuffle => self.v.shuffle(),
            A::Mode(mode) => self.v.set_style(mode),
            A::Dark => self.v.dark(),
            A::Back => {
                self.v.back();
            }
            A::Quit => self.done = true,
            A::Retry => self.v.retry(),
            A::Close => {}
            _ => return,
        }
        self.hud.close();
    }
    fn escape(&mut self) {
        if self.hud.menu.is_some() || self.hud.picker.is_some() {
            self.hud.close();
        } else if self.v.back() {
            self.hud.wake();
        } else if self.v.nav.here.dark {
            self.v.dark();
        } else if self.window.fullscreen {
            self.window.set_fullscreen(false);
        } else if self.v.error.is_some() && self.v.shown.is_some() {
            self.v.error = None;
        } else {
            self.hud.hide();
        }
        self.v.redraw = true;
    }
    fn key(&mut self, k: u32, text: Option<&str>, repeat: bool) {
        let mods = self.window.mods;
        if keys::is_modifier(k) {
            return;
        }
        if let Some(p) = self.hud.picker.as_mut() {
            if p.key(k, text, mods, &mut self.v) {
                self.hud.close();
            }
            self.v.redraw = true;
            return;
        }
        if mods.alt || mods.logo {
            return;
        }
        if mods.ctrl && k != u32::from(b'o') && k != u32::from(b'q') {
            return;
        }
        if self.hud.menu.is_none() && matches!(self.v.motion(), Motion::Video(_)) {
            if mods.shift && k == u32::from(b'l') {
                if !repeat {
                    self.activate(A::Loop);
                }
                return;
            }
            let focused = self.hud.focus == Some(A::Seek);
            let jump = match char::from_u32(k) {
                Some('j') => -5.,
                Some('l') => 5.,
                _ if focused && k == keys::LEFT => -5.,
                _ if focused && k == keys::RIGHT => 5.,
                _ => 0.,
            };
            if jump != 0. {
                let pos = self.v.player.position + jump;
                self.v.control(Control::Seek(pos));
                self.hud.wake();
                return;
            }
        }
        if let Some(A::Level(density)) = self.hud.focus
            && matches!(k, keys::LEFT | keys::RIGHT)
        {
            self.adjust(density, if k == keys::LEFT { -5 } else { 5 });
            return;
        }
        if k == keys::TAB || (self.hud.menu.is_some() && matches!(k, keys::DOWN | keys::UP)) {
            self.hud.tab(mods.shift || k == keys::UP);
            self.v.redraw = true;
            return;
        }
        let dir = match k {
            keys::LEFT | keys::UP | keys::PAGE_UP => -1,
            keys::RIGHT | keys::DOWN | keys::PAGE_DOWN => 1,
            _ => 0,
        };
        if dir != 0 || matches!(k, keys::HOME | keys::END) {
            if self.hud.menu.is_some() {
                self.hud.close();
                self.v.redraw = true;
            }
            if dir != 0 {
                self.v.page(dir);
            } else {
                self.v.select(if k == keys::HOME {
                    0
                } else {
                    self.v.book().list.len().saturating_sub(1)
                });
            }
            return;
        }
        if repeat {
            return;
        }
        if matches!(k, keys::ESCAPE | keys::BACKSPACE | keys::XF86_BACK) {
            self.escape();
            return;
        }
        if matches!(k, keys::RETURN | 32)
            && let Some(a) = self.hud.focus
        {
            self.activate(a);
            if self.hud.menu.is_some() {
                self.hud.focus = Some(if a == A::Files {
                    A::Open
                } else {
                    A::Mode(Mode::Mosaic)
                });
            }
            return;
        }
        let action = match char::from_u32(k) {
            Some('k' | 'p')
                if self.hud.menu.is_none() && !matches!(self.v.motion(), Motion::Still) =>
            {
                A::Play
            }
            Some('m') if self.hud.menu.is_none() && matches!(self.v.motion(), Motion::Video(_)) => {
                A::Mute
            }
            Some('s') => A::Shuffle,
            Some('f') => A::Fullscreen,
            Some('o') => A::Open,
            Some('b') => A::Browse,
            Some('c') => A::Choose,
            Some('q') => A::Quit,
            Some('1') => A::Mode(Mode::Mosaic),
            Some('2') => A::Mode(Mode::Prints),
            Some('3') => A::Mode(Mode::Prism),
            Some(' ') => A::Dark,
            Some('r') => A::Retry,
            Some('[' | ']') => {
                self.adjust(false, if k == 91 { -5 } else { 5 });
                return;
            }
            Some('-' | '=' | '+') => {
                self.adjust(true, if k == 45 { -5 } else { 5 });
                return;
            }
            _ if k == keys::F11 => A::Fullscreen,
            _ if k == keys::MENU => A::Files,
            _ if k == keys::RETURN && self.v.error.is_some() => A::Retry,
            _ => return,
        };
        self.activate(action);
    }
}
