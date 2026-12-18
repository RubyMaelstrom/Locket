//! Keep thumbnails for the current deal while revealing more or less of it.
//! A paint can complete while the next batch of thumbnail results arrives.
use crate::{
    board::{Board, Plan},
    cache::Image,
    files::{Photo, Photos},
    geometry::{Rect, Size},
    layout::{Layout, Recipe},
    navigation::Context,
    work::Workers,
};
use std::{
    collections::{HashMap, HashSet},
    sync::Arc,
};

#[derive(Default)]
pub struct Surround {
    pub board: Option<Arc<Board>>,
    pub epoch: u64,
    revision: u64,
    painted: u64,
    layout: Option<Arc<Layout>>,
    cards: Photos,
    images: HashMap<Photo, Image>,
    pending: HashSet<Photo>,
    rect: Rect,
    pub active: bool,
    verify: bool,
    pub disk_hits: usize,
}

impl Surround {
    pub fn complete(&self) -> bool {
        !self.active || (self.pending.is_empty() && self.revision == self.painted)
    }
    pub fn pending(&self) -> usize {
        self.pending.len()
    }
    pub fn same_file(&self, id: (u64, u64), path: &Photo) -> Option<Photo> {
        self.images
            .iter()
            .find(|(p, pic)| *p != path && pic.identity == id)
            .map(|(p, _)| p.clone())
    }
    /// Invalidate the working set together. An invalid file can force
    /// another layout before the rest of the validation replies arrive.
    /// The last immutable board is still available to the compositor.
    pub fn revalidate(&mut self) {
        self.verify = true;
        self.images.clear();
    }
    pub fn clear(&mut self, work: &Workers) {
        let new = Self {
            epoch: self.epoch + 1,
            ..Self::default()
        };
        work.pool.prints(new.epoch, &new.cards, &[]);
        work.paint(new.epoch, 0, None);
        *self = new;
    }
    pub fn sync(&mut self, work: &Workers, ctx: &Context, view: Size, rect: Rect) {
        let recipe = Recipe::new(view, ctx.style, &ctx.deal);
        if ctx.dark || !rect.room_for_prints(view) || recipe.count == 0 {
            self.active = false;
            self.pending.clear();
            self.epoch += 1;
            work.pool.prints(self.epoch, &self.cards, &[]);
            work.paint(self.epoch, 0, None);
            if recipe.count == 0 {
                self.board = None;
            }
            return;
        }
        let same_layout = self.layout.as_ref().is_some_and(|l| l.recipe == recipe);
        let same_deal = Arc::ptr_eq(&self.cards, &ctx.deal.cards) || self.cards == ctx.deal.cards;
        if self.active
            && !self.verify
            && same_layout
            && same_deal
            && (self.rect == rect || (self.complete() && rect.covers(self.rect)))
        {
            return;
        }
        self.epoch += 1;
        self.active = true;
        self.rect = rect;
        if !same_deal {
            self.cards = ctx.deal.cards.clone();
            self.images.retain(|path, _| self.cards.contains(path));
        }
        if !same_layout {
            self.layout = Some(Layout::new(recipe));
        }
        let layout = self.layout.as_ref().unwrap();
        let mut missing = layout.visible(rect);
        self.verify = false;
        missing.retain(|&i| !self.images.contains_key(&self.cards[i]));
        self.pending = missing.iter().map(|&i| self.cards[i].clone()).collect();
        work.pool.prints(self.epoch, &self.cards, &missing);
        if self.images.is_empty() && !self.pending.is_empty() {
            work.paint(self.epoch, 0, None);
        } else {
            self.schedule(work);
        }
    }
    fn schedule(&mut self, work: &Workers) {
        let Some(layout) = &self.layout else { return };
        self.revision += 1;
        let plan = Plan {
            layout: layout.clone(),
            photos: self.cards.clone(),
            images: self
                .cards
                .iter()
                .take(layout.recipe.count)
                .map(|p| self.images.get(p).cloned())
                .collect(),
            picture: self.rect,
        };
        work.paint(self.epoch, self.revision, Some(plan));
    }
    pub fn receive(
        &mut self,
        work: &Workers,
        era: u64,
        path: Photo,
        image: Result<Image, String>,
    ) -> Result<(), Photo> {
        if era != self.epoch || !self.pending.remove(&path) {
            return Ok(());
        }
        let Ok(pic) = image else { return Err(path) };
        self.images.insert(path, pic);
        self.schedule(work);
        Ok(())
    }
    pub fn accept(&mut self, epoch: u64, revision: u64, board: Arc<Board>) -> bool {
        if epoch != self.epoch || revision <= self.painted {
            return false;
        }
        self.board = Some(board);
        self.painted = revision;
        true
    }
    pub fn visible(&self) -> Option<&Board> {
        if !self.active {
            return None;
        }
        self.board.as_deref()
    }
}
