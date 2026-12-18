use super::draw::{Box2, Canvas};
use crate::{config::Mode, pixels::lerp};

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Icon {
    Flower,
    Play,
    Pause,
    Loop,
    Sound,
    Mute,
    Prev,
    Next,
    Down,
    Up,
    Mosaic,
    Prints,
    Prism,
    Moon,
    Shuffle,
    Expand,
    Collapse,
    Return,
    Folder,
    Photo,
    Close,
    Light,
    Density,
    Home,
    Quit,
    Search,
}

impl From<Mode> for Icon {
    fn from(mode: Mode) -> Self {
        match mode {
            Mode::Prints => Self::Prints,
            Mode::Mosaic => Self::Mosaic,
            Mode::Prism => Self::Prism,
        }
    }
}

impl Canvas<'_> {
    pub fn icon(&mut self, icon: Icon, x: f32, y: f32, size: f32, color: u32) {
        let k = size / 24.;
        let line = |c: &mut Self, path: &[(f32, f32)]| {
            for pts in path.windows(2) {
                let p = |t: (f32, f32)| (x + (t.0 - 12.) * k, y + (t.1 - 12.) * k);
                c.line(p(pts[0]), p(pts[1]), (k * 1.85).max(1.36), color);
            }
        };
        let outline = |c: &mut Self, w: f32, h: f32| {
            c.ring(
                Box2::new(x - w * k * 0.5, y - h * k * 0.5, w * k, h * k),
                3. * k,
                1.8 * k,
                color,
                256,
            )
        };
        match icon {
            Icon::Flower => self.flower(x, y, size),
            Icon::Play => {
                let sc = self.scale;
                let r = k * sc;
                self.paint(
                    Box2::new(x - 9. * k, y - 11. * k, 20. * k, 22. * k),
                    |px, py, p| {
                        let dx = px - x * sc;
                        let dy = (py - y * sc).abs();
                        let inside = (dx + 6. * r).min((9. * r - dx - 1.67 * dy) * 0.514);
                        lerp(p, color, ((inside + 0.5).clamp(0., 1.) * 256.) as u32)
                    },
                );
            }
            Icon::Pause => {
                for dx in [-6., 2.] {
                    self.rect(
                        Box2::new(x + dx * k, y - 8. * k, 4. * k, 16. * k),
                        k,
                        color,
                        256,
                    );
                }
            }
            Icon::Loop => {
                line(self, &[(3., 11.), (3., 9.), (4., 7.), (6., 6.), (20., 6.)]);
                line(self, &[(17., 3.), (20., 6.), (17., 9.)]);
                line(
                    self,
                    &[(21., 13.), (21., 15.), (20., 17.), (18., 18.), (4., 18.)],
                );
                line(self, &[(7., 15.), (4., 18.), (7., 21.)]);
            }
            Icon::Sound | Icon::Mute => {
                line(
                    self,
                    &[
                        (2., 9.),
                        (6., 9.),
                        (11., 5.),
                        (11., 19.),
                        (6., 15.),
                        (2., 15.),
                        (2., 9.),
                    ],
                );
                if icon == Icon::Sound {
                    line(self, &[(15., 9.), (16., 10.5), (16., 13.5), (15., 15.)]);
                    line(
                        self,
                        &[(18., 5.5), (20., 8.), (21., 12.), (20., 16.), (18., 18.5)],
                    );
                } else {
                    line(self, &[(15., 9.), (21., 15.)]);
                    line(self, &[(21., 9.), (15., 15.)]);
                }
            }
            Icon::Next => line(self, &[(9., 5.), (16., 12.), (9., 19.)]),
            Icon::Prev => line(self, &[(15., 5.), (8., 12.), (15., 19.)]),
            Icon::Down => line(self, &[(5., 9.), (12., 16.), (19., 9.)]),
            Icon::Up => {
                line(self, &[(5., 11.), (12., 4.), (19., 11.)]);
                line(self, &[(12., 5.), (12., 20.)]);
            }
            Icon::Mosaic => {
                outline(self, 20., 20.);
                line(self, &[(10., 3.), (10., 21.)]);
                line(self, &[(3., 14.), (10., 14.)]);
                line(self, &[(10., 9.), (21., 9.)]);
            }
            Icon::Prints => {
                line(self, &[(4.5, 17.5), (1.9, 5.7), (14., 2.7), (14.4, 4.7)]);
                line(
                    self,
                    &[
                        (8.3, 6.2),
                        (21.8, 8.4),
                        (19.4, 21.7),
                        (6., 19.6),
                        (8.3, 6.2),
                    ],
                );
                line(self, &[(7.3, 15.2), (19.9, 17.4)]);
            }
            Icon::Prism => {
                line(
                    self,
                    &[
                        (12., 1.7),
                        (21., 7.),
                        (21., 17.),
                        (12., 22.3),
                        (3., 17.),
                        (3., 7.),
                        (12., 1.7),
                        (12., 22.),
                    ],
                );
                line(self, &[(3., 7.), (21., 17.)]);
                line(self, &[(3., 17.), (21., 7.)]);
            }
            Icon::Moon => {
                let a = Box2::new(x - 10. * k, y - 10. * k, 20. * k, 20. * k);
                self.ring(a, 10. * k, 1.8 * k, color, 256);
                let s = self.scale;
                self.paint(a, |px, py, p| {
                    let (u, v) = (px - x * s, py - y * s);
                    let d = (u * u + v * v).sqrt() - 9. * k * s;
                    let t = (0.5 - d.max(u)).clamp(0., 1.);
                    lerp(p, color, (t * 256.) as u32)
                });
            }
            Icon::Shuffle => {
                line(
                    self,
                    &[
                        (3., 6.),
                        (6.5, 6.),
                        (8.4, 7.),
                        (15.7, 17.),
                        (17.5, 18.),
                        (21., 18.),
                    ],
                );
                line(self, &[(3., 18.), (6.5, 18.), (8.4, 17.), (10.1, 14.6)]);
                line(self, &[(13.9, 9.4), (15.7, 7.), (17.5, 6.), (21., 6.)]);
                for yy in [6., 18.] {
                    line(self, &[(18., yy - 3.), (21., yy), (18., yy + 3.)]);
                }
            }
            Icon::Expand | Icon::Collapse => {
                for dx in [-1., 1.] {
                    for dy in [-1., 1.] {
                        let (a, b) = if icon == Icon::Expand {
                            (8., 3.)
                        } else {
                            (3., 8.)
                        };
                        line(
                            self,
                            &[
                                (12. + b * dx, 12. + a * dy),
                                (12. + a * dx, 12. + a * dy),
                                (12. + a * dx, 12. + b * dy),
                            ],
                        );
                    }
                }
            }
            Icon::Return => {
                line(self, &[(9., 4.5), (3., 10.5), (9., 16.5)]);
                line(
                    self,
                    &[
                        (3., 10.5),
                        (14., 10.5),
                        (17., 11.),
                        (19., 12.5),
                        (20.5, 15.),
                        (21., 19.),
                    ],
                );
            }
            Icon::Folder => line(
                self,
                &[
                    (2.5, 18.5),
                    (2.5, 5.),
                    (3.8, 4.),
                    (9.2, 4.),
                    (11.7, 7.),
                    (19., 7.),
                    (20., 8.5),
                    (20., 11.),
                    (6., 11.),
                    (3., 19.5),
                    (19., 19.5),
                    (22., 11.),
                    (20., 11.),
                ],
            ),
            Icon::Photo => {
                outline(self, 20., 19.);
                self.disk(x - 3.6 * k, y - 3.6 * k, 1.8 * k, color);
                line(
                    self,
                    &[(3., 18.), (8., 13.), (11., 16.), (16.5, 10.5), (21., 15.)],
                );
            }
            Icon::Close => {
                line(self, &[(5., 5.), (19., 19.)]);
                line(self, &[(5., 19.), (19., 5.)]);
            }
            Icon::Light => {
                self.ring(
                    Box2::new(x - 5. * k, y - 5. * k, 10. * k, 10. * k),
                    5. * k,
                    1.7 * k,
                    color,
                    256,
                );
                for j in 0..8 {
                    let (a, b) = (j as f32 * std::f32::consts::FRAC_PI_4).sin_cos();
                    line(
                        self,
                        &[
                            (12. + a * 8., 12. + b * 8.),
                            (12. + a * 10.5, 12. + b * 10.5),
                        ],
                    );
                }
            }
            Icon::Density => {
                for j in [-1., 0., 1.] {
                    for i in [-1., 0., 1.] {
                        self.disk(x + i * 7. * k, y + j * 7. * k, 1.65 * k, color);
                    }
                }
            }
            Icon::Home => {
                line(self, &[(2., 11.), (12., 3.), (22., 11.)]);
                line(
                    self,
                    &[
                        (5., 9.),
                        (5., 20.),
                        (10., 20.),
                        (10., 14.),
                        (14., 14.),
                        (14., 20.),
                        (19., 20.),
                        (19., 9.),
                    ],
                );
            }
            Icon::Quit => {
                self.ring(
                    Box2::new(x - 10. * k, y - 10. * k, 20. * k, 20. * k),
                    10. * k,
                    1.8 * k,
                    color,
                    256,
                );
                self.icon(Icon::Close, x, y, 13. * k, color);
            }
            Icon::Search => {
                self.ring(
                    Box2::new(x - 9. * k, y - 9. * k, 15. * k, 15. * k),
                    7.5 * k,
                    1.9 * k,
                    color,
                    256,
                );
                line(self, &[(16., 16.), (21., 21.)]);
            }
        }
    }
    /// Five notched petals, a dark star-shaped centre and a warm pin of light.
    /// Integrate over the pixel instead of depending on a pre-scaled icon.
    fn flower(&mut self, x: f32, y: f32, size: f32) {
        let sc = self.scale;
        let r = size * 0.5 * sc;
        let rotations: [(f32, f32); 5] =
            std::array::from_fn(|i| ((i as f32) * std::f32::consts::TAU / 5.).sin_cos());
        self.paint(
            Box2::new(x - size * 0.5, y - size * 0.5, size, size),
            |px, py, base| {
                let mut petals = 0;
                let mut core = 0;
                let mut gold = 0;
                for iy in 0..4 {
                    for ix in 0..4 {
                        let dx = (px - x * sc + (ix as f32 - 1.5) * 0.25) / r;
                        let dy = (py - y * sc + (iy as f32 - 1.5) * 0.25) / r;
                        if dx * dx + dy * dy < 0.013 {
                            gold += 1;
                        } else if dx.abs().sqrt() + dy.abs().sqrt() < 0.73 {
                            core += 1;
                        } else if rotations.iter().any(|(s, c)| {
                            let u = (c * dx + s * dy).abs();
                            let v = s * dx - c * dy;
                            ((u - 0.14) / 0.247).powi(2) + ((v - 0.64) / 0.327).powi(2) <= 1.
                                || ((u / 0.34).powi(2) + ((v - 0.46) / 0.45).powi(2) <= 1.
                                    && v < 0.64)
                        }) {
                            petals += 1;
                        }
                    }
                }
                let pink = lerp(
                    0xffffcfe5,
                    0xffff8fc3,
                    ((py - y * sc + r) * 128. / r).clamp(0., 256.) as u32,
                );
                let mut c = base;
                let mut remaining = 16 - petals - core - gold;
                for (color, n) in [(pink, petals), (0xff5a234e, core), (0xffffdda1, gold)] {
                    if n > 0 {
                        remaining += n;
                        c = lerp(c, color, n * 256 / remaining);
                    }
                }
                c
            },
        );
    }
}
