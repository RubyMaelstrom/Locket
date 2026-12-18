//! A detour is a snapshot of the file list, its cursor and the physical deal.
//! Images stay in bounded caches, never on the history stack.
use crate::{
    config::{Mode, Style},
    files::{Photo, Photos, mix},
};
use std::{collections::VecDeque, path::Path, sync::Arc};

/// The prototype's indexed integer PRNG, extended to accept 64-bit seeds.
pub fn random(seed: u64, index: usize) -> u32 {
    let mut v = ((seed ^ (seed >> 32)) as u32)
        .wrapping_add(747796405u32.wrapping_mul((index as u32).wrapping_add(51)));
    v = (v ^ (v >> 16)).wrapping_mul(0x7feb352d);
    v = (v ^ (v >> 15)).wrapping_mul(0x846ca68b);
    v ^ (v >> 16)
}
pub fn unit(seed: u64, index: usize) -> f32 {
    (random(seed, index) >> 8) as f32 / 16777216.0
}

pub const MAX_PRINTS: usize = 96;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Deal {
    pub seed: u64,
    pub cards: Photos,
    reserve: bool,
}
impl Deal {
    pub fn new(seed: u64, pool: &[Photo], main: Option<&Path>) -> Self {
        // A partial Fisher-Yates deal with a small number of spares for
        // damaged files and for a print that becomes the foreground.
        let mut indices: Vec<_> = (0..pool.len()).collect();
        let mut cards = Vec::with_capacity(pool.len().min(MAX_PRINTS + 24));
        for i in 0..pool.len().min(MAX_PRINTS + 24) {
            let j = ((u64::from(random(seed, 9000 + i)) * indices.len() as u64) >> 32) as usize;
            cards.push(pool[indices.swap_remove(j)].clone());
        }
        let mut deal = Self {
            seed,
            // Keep the slot count stable even on the first detour
            // from an independent foreground into the collection.
            reserve: cards.len() >= 5,
            cards: Arc::new(cards),
        };
        if let Some(main) = main {
            deal.exclude(main);
        }
        deal
    }
    pub fn visible(&self) -> &[Photo] {
        &self.cards[..self
            .cards
            .len()
            .saturating_sub(usize::from(self.reserve))
            .min(MAX_PRINTS)]
    }
    /// Only touch the card now duplicated. When we page past it the
    /// replacement stays where it was, rather than popping back and forth.
    pub fn exclude(&mut self, main: &Path) {
        let Some(index) = self.cards.iter().position(|p| p.as_ref() == main) else {
            return;
        };
        self.reserve = true;
        let last = self.cards.len() - 1;
        if index != last {
            Arc::make_mut(&mut self.cards).swap(index, last);
        }
    }
    pub fn remove(&mut self, path: &Path, main: Option<&Path>) {
        if let Some(i) = self.cards.iter().position(|p| p.as_ref() == path) {
            let cards = Arc::make_mut(&mut self.cards);
            if self.reserve && i + 1 < cards.len() {
                let j = cards.len() - 2;
                cards.swap(i, j);
                cards.remove(j);
            } else {
                cards.swap_remove(i);
                self.reserve = false;
            }
            if cards.len() <= 4 {
                self.reserve = false;
            }
            if let Some(p) = main {
                self.exclude(p);
            }
        }
    }
    pub fn reshuffle(&self, pool: &[Photo], main: Option<&Path>) -> Self {
        Self::new(mix(self.seed.wrapping_add(0x9e3779b97f4a7c15)), pool, main)
    }
}

/// A detour retains playback state without retaining pixels or a decoder.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Bookmark {
    pub position: std::time::Duration,
    pub playing: bool,
    pub ended: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct Book {
    pub list: Photos,
    pub pos: usize,
    pub ticket: u64,
    pub pending: bool,
    pub bookmark: Option<Bookmark>,
    pending_move: isize,
}

impl Book {
    pub fn folder(ticket: u64) -> Self {
        Self {
            ticket,
            pending: true,
            ..Self::default()
        }
    }
    pub fn named(file: Photo, ticket: u64) -> Self {
        Self {
            list: Arc::new(vec![file]),
            ticket,
            pending: true,
            ..Self::default()
        }
    }
    pub fn at(list: Photos, index: usize, ticket: u64) -> Self {
        Self {
            pos: index.min(list.len().saturating_sub(1)),
            list,
            ticket,
            ..Self::default()
        }
    }
    pub fn current(&self) -> Option<&Photo> {
        self.list.get(self.pos)
    }
    pub fn neighbours(&self) -> impl Iterator<Item = &Photo> {
        let n = self.list.len();
        [1, n.saturating_sub(1)]
            .into_iter()
            .take(n.saturating_sub(1).min(2))
            .map(move |delta| &self.list[(self.pos + delta) % n])
    }
    pub fn step(&mut self, delta: isize) -> bool {
        if self.pending {
            self.pending_move = self.pending_move.saturating_add(delta);
            return false;
        }
        if self.list.len() < 2 {
            return false;
        }
        let pos = (self.pos as isize + delta.rem_euclid(self.list.len() as isize)) as usize
            % self.list.len();
        self.select(pos)
    }
    pub fn select(&mut self, pos: usize) -> bool {
        if pos >= self.list.len() || pos == self.pos {
            return false;
        }
        self.pos = pos;
        self.bookmark = None;
        true
    }
    /// A late scan may finish while this book is parked on the stack.
    pub fn discover(&mut self, ticket: u64, list: &Photos) -> bool {
        if !self.pending || self.ticket != ticket {
            return false;
        }
        self.pending = false;
        let Some(p) = self.current() else {
            return false;
        };
        let Some(pos) = list.iter().position(|e| e == p) else {
            return false;
        };
        self.list = list.clone();
        self.pos = pos;
        let delta = std::mem::take(&mut self.pending_move);
        self.step(delta)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Context {
    pub book: Book,
    pub deal: Deal,
    pub style: Style,
    pub dark: bool,
}

pub struct Navigation {
    pub here: Context,
    pub history: VecDeque<Context>,
}
impl Navigation {
    pub fn new(seed: u64, mut style: Style, launch_mode: Option<Mode>) -> Self {
        // A saved style is what Space reveals. Only an explicit --mode
        // should show the collection when the window first opens.
        if let Some(mode) = launch_mode {
            style.mode = mode;
        }
        Self {
            here: Context {
                book: Book::default(),
                deal: Deal::new(seed, &[], None),
                style,
                dark: launch_mode.is_none(),
            },
            history: VecDeque::new(),
        }
    }
    pub fn visit(&mut self, photo: Photo, ticket: u64) -> bool {
        if self.here.book.current() == Some(&photo) {
            return false;
        }
        if self.history.len() >= 32 {
            self.history.pop_front();
        }
        self.history.push_back(self.here.clone());
        // A same-folder detour can share the immutable, already sorted
        // listing. It still has an independent position on the stack.
        let known = self
            .history
            .iter()
            .rev()
            .filter(|ctx| !ctx.book.pending)
            .find(|ctx| {
                ctx.book
                    .current()
                    .is_some_and(|p| p.parent() == photo.parent())
            })
            .and_then(|ctx| {
                let list = &ctx.book.list;
                list.iter()
                    .position(|p| p == &photo)
                    .map(|i| Book::at(list.clone(), i, ticket))
            });
        self.here.book = known.unwrap_or_else(|| Book::named(photo, ticket));
        true
    }
    pub fn back(&mut self) -> bool {
        if let Some(saved) = self.history.pop_back() {
            self.here = saved;
            true
        } else {
            false
        }
    }
    pub fn discover(&mut self, ticket: u64, list: &Photos) -> bool {
        for ctx in &mut self.history {
            ctx.book.discover(ticket, list);
        }
        self.here.book.discover(ticket, list)
    }
    pub fn reshuffle(&mut self, pool: &[Photo]) {
        self.here.deal = self
            .here
            .deal
            .reshuffle(pool, self.here.book.current().map(AsRef::as_ref));
    }
    pub fn redeal(&mut self, pool: &[Photo], all: bool) {
        let refresh = |ctx: &mut Context| {
            ctx.deal = Deal::new(ctx.deal.seed, pool, ctx.book.current().map(AsRef::as_ref));
        };
        refresh(&mut self.here);
        if all {
            self.history.iter_mut().for_each(refresh);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn photos(n: usize) -> Photos {
        Arc::new(
            (0..n)
                .map(|i| Photo::from(Path::new(&format!("/f/{i}.jpg"))))
                .collect(),
        )
    }
    #[test]
    fn exactly_one_card_moves() {
        let pool = photos(36);
        let mut a = Deal::new(731, &pool, Some(&pool[0]));
        assert_eq!(a, Deal::new(731, &pool, Some(&pool[0])));
        assert_eq!(a.cards[0], pool[12]);
        let before = a.clone();
        let main = a.cards[8].clone();
        a.exclude(&main);
        assert_eq!(
            a.visible()
                .iter()
                .zip(before.visible())
                .filter(|(a, b)| a != b)
                .count(),
            1
        );
        assert!(!a.visible().contains(&main));
        assert_ne!(a, a.reshuffle(&pool, Some(&main)));
        a.remove(&a.cards[0].clone(), Some(&main));
        assert!(!a.visible().contains(&main));
        assert_eq!(a.visible().len(), 34);
    }
    #[test]
    fn return_twice_preserves_book_deal_and_presentation() {
        let list = photos(70);
        let mut nav = Navigation::new(73, Style::default(), Some(Mode::Prints));
        nav.here.book = Book::at(list.clone(), 12, 9);
        nav.redeal(&list, false);
        let original = nav.here.clone();
        nav.visit(nav.here.deal.cards[0].clone(), 10);
        nav.discover(10, &list);
        nav.here.book.step(-1);
        nav.reshuffle(&list);
        let visited = nav.here.clone();
        nav.visit(nav.here.deal.cards[4].clone(), 11);
        nav.here.dark = true;
        nav.reshuffle(&[]);
        assert!(nav.back());
        assert_eq!(nav.here, visited);
        assert!(nav.back());
        assert_eq!(nav.here, original);
        assert!(!nav.back());
    }
    #[test]
    fn early_keypress_and_late_scan() {
        let list = photos(11);
        let mut book = Book::named(list[9].clone(), 4);
        assert!(!book.step(1));
        assert!(!book.discover(3, &list));
        assert!(book.discover(4, &list));
        assert_eq!(book.pos, 10);
        book.step(1);
        assert_eq!(book.pos, 0);
        book.step(-1);
        assert_eq!(book.pos, 10);
    }
}
