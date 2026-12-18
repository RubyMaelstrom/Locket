mod draw;
mod icons;
mod picker;
mod playback;
mod strip;
use crate::{config::Mode, viewer::Viewer};
pub use draw::Fonts;
use draw::{Box2, Canvas, FAINT, MILK, ROSE};
pub use picker::{Pick, Picker};
use std::time::{Duration, Instant};

#[derive(PartialEq, Eq, Copy, Clone, Debug)]
pub enum Panel {
    Files,
    Style,
}

#[derive(PartialEq, Eq, Copy, Clone, Debug)]
pub enum Action {
    Pad,
    Start,
    Play,
    Loop,
    Seek,
    Mute,
    Files,
    Style,
    Prev,
    Next,
    Shuffle,
    Fullscreen,
    Back,
    Open,
    Browse,
    Choose,
    Forget,
    Quit,
    Mode(Mode),
    Dark,
    Level(bool),
    Retry,
    Close,
    Home,
    Parent,
    Location,
    PickHere,
    Entry(usize),
}
impl Action {
    pub fn tip(self, full: bool) -> Option<&'static str> {
        match self {
            Self::Files => Some("Open images, videos and folders"),
            Self::Play => Some("Play / pause   K"),
            Self::Loop => Some("Loop video   Shift+L"),
            Self::Mute => Some("Toggle sound   M"),
            Self::Style => Some("Surround style and light"),
            Self::Prev => Some("Previous   ←"),
            Self::Next => Some("Next   →"),
            Self::Shuffle => Some("Shuffle prints   S"),
            Self::Fullscreen => Some(if full {
                "Leave fullscreen   F"
            } else {
                "Fullscreen   F"
            }),
            _ => None,
        }
    }
}

const FADE: Duration = Duration::from_millis(185);

pub struct Hud {
    pub menu: Option<Panel>,
    pub picker: Option<Picker>,
    pub hover: Option<Action>,
    pub focus: Option<Action>,
    pub pointer: Option<(f32, f32)>,
    pub dragging: Option<Action>,
    pub shown: bool,
    pub full: bool,
    pub drop: bool,
    hits: Vec<(Action, Box2)>,
    keyboard: Vec<Action>,
    bring_into_view: Vec<(Action, f32)>,
    nap: Instant,
    tip: Option<Instant>,
    toast: Option<(String, Instant)>,
    pub scroll: f32,
    max_scroll: f32,
    pub bar: Box2,
}

impl Hud {
    pub fn new(shown: bool) -> Self {
        Self {
            shown,
            nap: Instant::now() + Duration::from_millis(2200),
            menu: None,
            picker: None,
            hover: None,
            focus: None,
            pointer: None,
            dragging: None,
            full: false,
            drop: false,
            hits: Vec::new(),
            tip: None,
            toast: None,
            keyboard: vec![],
            bring_into_view: vec![],
            scroll: 0.,
            max_scroll: 0.,
            bar: Box2::default(),
        }
    }
    pub fn wake(&mut self) {
        self.shown = true;
        self.nap =
            Instant::now() + Duration::from_millis(if self.focus.is_some() { 5000 } else { 2200 });
    }
    pub fn hide(&mut self) {
        self.shown = false;
        self.hover = None;
        self.focus = None;
        self.tip = None;
        self.dragging = None;
        self.hits.clear();
    }
    pub fn close(&mut self) {
        self.menu = None;
        self.picker = None;
        self.focus = None;
        self.scroll = 0.;
        self.dragging = None;
        self.hover = None;
        self.tip = None;
        self.wake();
    }
    pub fn panel(&mut self, which: Panel) {
        let was = self.menu;
        self.close();
        if was != Some(which) {
            self.menu = Some(which);
        }
    }
    pub fn toast(&mut self, msg: String) {
        self.toast = Some((msg, Instant::now() + Duration::from_millis(2400)));
    }
    pub fn hit(&self) -> Option<Action> {
        let p = self.pointer?;
        self.hits
            .iter()
            .rev()
            .find(|(_, b)| b.hit(p))
            .map(|(a, _)| *a)
    }
    pub fn recalc(&mut self) {
        let hover = self.hit();
        if hover != self.hover {
            self.hover = hover;
            self.tip = if self.menu.is_none()
                && self.picker.is_none()
                && hover.and_then(|a| a.tip(self.full)).is_some()
            {
                Some(Instant::now() + Duration::from_millis(540))
            } else {
                None
            };
        }
    }
    pub fn progress(&self, action: Action) -> Option<f32> {
        let (_, b) = self.hits.iter().find(|(a, _)| *a == action)?;
        Some(((self.pointer?.0 - b.x) / b.w).clamp(0., 1.))
    }
    pub fn fraction(&self, which: bool) -> Option<u8> {
        let t = self.progress(Action::Level(which))?;
        Some(if which {
            (100. * t).round()
        } else {
            (15. + 85. * t).round()
        } as u8)
    }
    pub fn tab(&mut self, back: bool) {
        self.wake();
        let n = self.keyboard.len();
        if n == 0 {
            self.focus = Some(Action::Files);
            return;
        }
        let old = self.keyboard.iter().position(|a| Some(*a) == self.focus);
        let index = match old {
            Some(p) => (p + if back { n - 1 } else { 1 }) % n,
            None if back => n - 1,
            None => 0,
        };
        let act = self.keyboard[index];
        self.focus = Some(act);
        if let Some((_, distance)) = self.bring_into_view.iter().find(|(a, _)| *a == act) {
            self.menu_scroll(*distance);
        }
        self.wake();
    }
    pub fn menu_scroll(&mut self, delta: f32) {
        self.scroll = (self.scroll + delta).clamp(0., self.max_scroll);
    }
    fn auto(&self) -> bool {
        self.shown
            && self.menu.is_none()
            && self.picker.is_none()
            && self.hover.is_none()
            && self.dragging.is_none()
    }
    pub fn tick(&mut self, now: Instant) -> bool {
        let mut dirty = false;
        if let Some((_, t)) = &self.toast
            && now >= *t
        {
            self.toast = None;
            dirty = true;
        }
        if self.tip.is_some_and(|t| t <= now) {
            self.tip = None;
            dirty = true;
        }
        if self.auto() && now >= self.nap {
            dirty = true;
            if now >= self.nap + FADE {
                self.hide();
            }
        }
        dirty
    }
    pub fn deadline(&self, now: Instant) -> Option<Instant> {
        let nap = self.auto().then_some(if now < self.nap {
            self.nap
        } else {
            self.nap + FADE
        });
        [nap, self.tip, self.toast.as_ref().map(|(_, t)| *t)]
            .into_iter()
            .flatten()
            .min()
    }
    pub fn fading(&self, now: Instant) -> bool {
        self.auto() && now >= self.nap
    }
    fn button(&mut self, c: &mut Canvas, b: Box2, a: Action, active: bool, eligible: bool) {
        self.hits.push((a, b));
        if eligible {
            self.keyboard.push(a);
        }
        if self.hover == Some(a) || active {
            c.rect(
                b,
                11.,
                if active { ROSE } else { MILK },
                if active { 34 } else { 24 },
            );
        }
        if self.focus == Some(a) {
            c.ring(b, 11., 1.8, ROSE, 256);
        }
    }

    pub fn draw(&mut self, viewer: &Viewer, pixels: &mut [u32], scale: f32, fonts: &mut Fonts) {
        let now = Instant::now();
        let mut c = Canvas::new(pixels, viewer.view, scale, fonts);
        self.hits.clear();
        self.keyboard.clear();
        self.bring_into_view.clear();
        if self.picker.is_some() {
            self.draw_picker(&mut c);
            return;
        }
        self.start_button(&mut c, viewer);
        if self.shown {
            let t = if self.fading(now) {
                1. - (now - self.nap).as_secs_f32() / FADE.as_secs_f32()
            } else {
                1.
            };
            let opacity = t.clamp(0., 1.);
            c.fade(c.h() - 210., opacity, |c| {
                self.strip(c, viewer, (1. - opacity) * 5.)
            });
            if self.focus.is_some_and(|a| !self.keyboard.contains(&a)) {
                self.focus = None;
            }
        }
        if self.drop {
            c.ring(
                Box2::new(8., 8., c.w() - 16., c.h() - 16.),
                18.,
                2.,
                ROSE,
                245,
            );
            notice(&mut c, "Drop to open", false);
        } else if let Some((s, _)) = self.toast.as_ref() {
            notice(&mut c, s, false);
        } else if let Some(err) = viewer.error.as_deref()
            && self.menu.is_none()
        {
            let b = notice(&mut c, err, true);
            self.hits.push((Action::Retry, b));
        }
    }
    pub fn window_icon() -> (u32, Vec<u32>) {
        let icon = rf_image::png::decode(include_bytes!("../../packaging/icons/64.png"))
            .expect("bundled Locket icon");
        // wl_shm expects premultiplied ARGB, including the translucent paper edges.
        let data = icon
            .pixels
            .as_chunks::<4>()
            .0
            .iter()
            .map(|&[r, g, b, a]| {
                let a = u32::from(a);
                let premul = |v: u8| (u32::from(v) * a + 127) / 255;
                a << 24 | premul(r) << 16 | premul(g) << 8 | premul(b)
            })
            .collect();
        (icon.width, data)
    }
}
fn notice(c: &mut Canvas, text: &str, error: bool) -> Box2 {
    let w = (c.width(text, 14., true) + 42.)
        .max(if error { 295. } else { 96. })
        .min(c.w() - 20.);
    let b = Box2::new((c.w() - w) * 0.5, 20., w, if error { 70. } else { 41. });
    c.glass(b, 17., true);
    let text = c.fonts.elide(text, 14., true, b.w - 30.);
    c.center(&text, b.cx(), b.y + 21., 14., true, MILK);
    if error {
        c.center(
            if w < 320. {
                "Retry here   ·   ← → browse   ·   O open"
            } else {
                "Click to retry    ·    Arrows to browse    ·    O to open"
            },
            b.cx(),
            b.y + 47.,
            11.5,
            false,
            FAINT,
        );
    }
    b
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn window_icon_is_square_premultiplied_argb() {
        let (side, pixels) = Hud::window_icon();
        assert_eq!(side, 64);
        assert_eq!(pixels.len(), 64 * 64);
        assert_eq!(pixels[0], 0);
        assert_eq!(pixels[32 * 64 + 32] >> 24, 255);
        for pixel in pixels {
            let [a, r, g, b] = pixel.to_be_bytes();
            assert!(r <= a && g <= a && b <= a);
        }
    }
    #[test]
    fn sleep_disables_hidden_targets_and_leaves_no_deadline() {
        let mut hud = Hud::new(true);
        hud.hits.push((Action::Files, Box2::new(0., 0., 50., 24.)));
        hud.pointer = Some((20., 10.));
        hud.recalc();
        assert_eq!(hud.hit(), Some(Action::Files));
        hud.pointer = None;
        hud.recalc();
        hud.wake();
        let nap = hud.nap;
        assert!(hud.tick(nap + Duration::from_millis(75)));
        assert!(hud.fading(nap + Duration::from_millis(75)));
        assert!(hud.tick(nap + FADE));
        assert!(!hud.shown);
        assert!(hud.deadline(nap + FADE).is_none());
        hud.pointer = Some((20., 10.));
        assert!(hud.hit().is_none());
        hud.tab(false);
        assert_eq!(hud.focus, Some(Action::Files));
        assert!(hud.shown);
    }
    #[test]
    fn level_drags_clamp_at_both_ends() {
        let mut hud = Hud::new(true);
        for (density, min) in [(true, 0), (false, 15)] {
            hud.hits
                .push((Action::Level(density), Box2::new(30., 0., 200., 28.)));
            hud.pointer = Some((-200., 12.));
            assert_eq!(hud.fraction(density), Some(min));
            hud.pointer = Some((550., 0.));
            assert_eq!(hud.fraction(density), Some(100));
        }
    }
}
