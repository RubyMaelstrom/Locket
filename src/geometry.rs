//! All picture and hit-test coordinates refer to physical pixels.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub struct Size {
    pub w: u32,
    pub h: u32,
}

impl Size {
    pub const fn new(w: u32, h: u32) -> Self {
        Self { w, h }
    }
    pub fn pixels(self) -> usize {
        self.w as usize * self.h as usize
    }
    pub fn valid_view(self) -> bool {
        self.w > 0 && self.h > 0 && self.w.max(self.h) <= 32768 && self.pixels() <= 1 << 25
    }

    /// One integer division with round-to-nearest, then split the *actual*
    /// unused pixels. The trailing edge gets the extra pixel of an odd gap.
    pub fn fit(self, image: Self) -> Rect {
        let scaled = |n: u32, mul: u32, div: u32| {
            ((u64::from(n) * u64::from(mul) + u64::from(div) / 2) / u64::from(div.max(1))).max(1)
                as u32
        };
        let (w, h) =
            if u64::from(image.w) * u64::from(self.h) < u64::from(image.h) * u64::from(self.w) {
                (scaled(image.w, self.h, image.h).min(self.w), self.h)
            } else {
                (self.w, scaled(image.h, self.w, image.w).min(self.h))
            };
        Rect {
            x: (self.w - w) / 2,
            y: (self.h - h) / 2,
            w,
            h,
        }
    }
}

impl From<(u32, u32)> for Size {
    fn from((w, h): (u32, u32)) -> Self {
        Self::new(w, h)
    }
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

impl Rect {
    pub fn size(self) -> Size {
        Size::new(self.w, self.h)
    }
    pub fn right(self) -> u32 {
        self.x + self.w
    }
    pub fn bottom(self) -> u32 {
        self.y + self.h
    }
    pub fn contains(self, x: u32, y: u32) -> bool {
        x >= self.x && y >= self.y && x < self.right() && y < self.bottom()
    }
    pub fn covers(self, other: Rect) -> bool {
        self.x <= other.x
            && self.y <= other.y
            && self.right() >= other.right()
            && self.bottom() >= other.bottom()
    }
    pub fn intersects(self, other: Rect) -> bool {
        self.x < other.right()
            && self.y < other.bottom()
            && self.right() > other.x
            && self.bottom() > other.y
    }
    pub fn gap(self, view: Size) -> u32 {
        (view.w - self.w) + (view.h - self.h)
    }
    pub fn room_for_prints(self, view: Size) -> bool {
        // Include the single-pixel contrast keyline on either side.
        self.gap(view) > 2 * (self.rim(view) + 1)
    }
    pub fn rim(self, view: Size) -> u32 {
        ((view.h.min(view.w) + 155) / 310)
            .clamp(1, 6)
            .min(self.gap(view).div_ceil(2))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn largest_complete_fit() {
        assert_eq!(
            Size::new(1600, 900).fit(Size::new(800, 1200)),
            Rect {
                x: 500,
                y: 0,
                w: 600,
                h: 900
            }
        );
        assert_eq!(
            Size::new(1200, 900).fit(Size::new(2400, 800)),
            Rect {
                x: 0,
                y: 250,
                w: 1200,
                h: 400
            }
        );
        let v = Size::new(1280, 720);
        let r = v.fit(Size::new(1920, 1080));
        assert_eq!(
            r,
            Rect {
                x: 0,
                y: 0,
                w: 1280,
                h: 720
            }
        );
        assert_eq!(r.rim(v), 0);
        assert_eq!(v.fit(Size::new(1919, 1080)).rim(v), 1);
        assert_eq!(v.fit(Size::new(3839, 2160)).rim(v), 0);
        assert_eq!(v.fit(Size::new(1, 65000)).w, 1);
        assert_eq!(v.fit(Size::new(65000, 1)).h, 1);
    }
}
