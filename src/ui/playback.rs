use super::{Action as A, Hud, draw::*, icons::Icon};
use crate::{media::Motion, viewer::Viewer};

fn time(secs: f64) -> String {
    let t = secs as u64;
    if t >= 3600 {
        format!("{}:{:02}:{:02}", t / 3600, t / 60 % 60, t % 60)
    } else {
        format!("{}:{:02}", t / 60, t % 60)
    }
}

impl Hud {
    pub(super) fn start_button(&mut self, c: &mut Canvas, v: &Viewer) {
        if self.menu.is_some()
            || v.player.playing
            || !matches!(v.motion(), Motion::Video(_))
            || v.shown.as_ref().is_some_and(|p| p.frame.is_some())
            || self.shown && c.h() < 345.
        {
            return;
        }
        let b = Box2::new(c.w() * 0.5 - 31., c.h() * 0.5 - 31., 62., 62.);
        self.hits.push((A::Start, b));
        c.glass(b, 31., false);
        c.icon(
            Icon::Play,
            b.cx() + 1.,
            b.cy(),
            29.,
            if self.hover == Some(A::Start) {
                ROSE
            } else {
                MILK
            },
        );
    }

    /// Stack media controls below the detour and above the navigation strip.
    pub(super) fn playback(&mut self, c: &mut Canvas, v: &Viewer, bar: Box2) -> f32 {
        let w = match v.motion() {
            Motion::Still => return bar.y,
            Motion::Gif(_) => 88.,
            Motion::Video(_) => bar.w,
        };
        let b = Box2::new(bar.cx() - w * 0.5, bar.y - 52., w, 44.);
        let y = b.cy();
        let p = &v.player;
        self.hits.push((A::Pad, b));
        c.glass(b, 16., false);
        let play = Box2::new(b.x + 6., y - 17., 34., 34.);
        self.button(c, play, A::Play, false, true);
        c.icon(
            if p.playing { Icon::Pause } else { Icon::Play },
            play.cx(),
            y,
            20.,
            ROSE,
        );

        let Motion::Video(info) = v.motion() else {
            c.text("GIF", play.end() + 4., y, 13., true, MILK);
            return b.y;
        };
        let repeat = Box2::new(
            b.end() - if info.audio { 76. } else { 40. },
            y - 17.,
            34.,
            34.,
        );
        let right = repeat.x - 6.;
        let duration = info.duration;
        let mut pos = if p.ended && duration > 0. {
            duration
        } else {
            p.position
        };
        let x = play.end() + 10.;
        if duration > 0. {
            let label = format!("{} / {}", time(duration.ceil()), time(duration.ceil()));
            let width = c.width(&label, 12.5, true);
            let show_time = right - x >= width + 65.;
            let track = Box2::new(
                x,
                y - 2.,
                (right - x - if show_time { width + 17. } else { 8. }).max(1.),
                4.,
            );
            let hit = Box2::new(x, y - 16., track.w, 32.);
            self.hits.push((A::Seek, hit));
            self.keyboard.push(A::Seek);
            if self.dragging == Some(A::Seek)
                && let Some(t) = self.progress(A::Seek)
            {
                pos = f64::from(t) * duration;
            }
            let filled = track.w * (pos / duration).clamp(0., 1.) as f32;
            c.rect(track, 2., 0x756678, 256);
            c.rect(Box2 { w: filled, ..track }, 2., ROSE, 256);
            if self.focus == Some(A::Seek)
                || self.hover == Some(A::Seek)
                || self.dragging == Some(A::Seek)
            {
                c.disk(x + filled, y, 9., 0x845776);
            }
            c.disk(x + filled, y, 5.8, ROSE);
            if show_time {
                let elapsed = if pos >= duration {
                    duration.ceil()
                } else {
                    pos
                };
                c.right(
                    &format!("{} / {}", time(elapsed), time(duration.ceil())),
                    right,
                    y,
                    12.5,
                    true,
                    MILK,
                );
            }
        } else {
            c.text(&time(pos), x, y, 12.5, true, MILK);
        }
        self.button(c, repeat, A::Loop, p.looping, true);
        c.icon(
            Icon::Loop,
            repeat.cx(),
            y,
            21.,
            if p.looping { ROSE } else { MILK },
        );
        if info.audio {
            let sound = Box2::new(b.end() - 40., y - 17., 34., 34.);
            self.button(c, sound, A::Mute, false, true);
            c.icon(
                if p.muted { Icon::Mute } else { Icon::Sound },
                sound.cx(),
                y,
                21.,
                if p.muted { FAINT } else { MILK },
            );
        }
        b.y
    }
}
