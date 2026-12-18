//! The same state transitions drive the native window and offscreen proofs.
use crate::{
    board::{DESK, Scene},
    cache::Image,
    config::{Locations, Mode, Options, Prefs, Style},
    files::{self, Index, Photo},
    geometry::{Rect, Size},
    media::Motion,
    navigation::{Book, Navigation},
    pixels::Raster,
    surround::Surround,
    trace::Trace,
    work::playback::{Control, Player},
    work::{Task, Update, Workers},
};
use std::{io, path::Path, time::Instant};

pub struct Shown {
    pub id: u64,
    pub path: Photo,
    pub image: Image,
    pub frame: Option<Raster>,
    pub preview: bool,
}

pub struct Viewer {
    pub nav: Navigation,
    pub shown: Option<Shown>,
    pub view: Size,
    pub work: Workers,
    pub player: Player,
    pub table: Surround,
    pub collection: Option<Photo>,
    pub index: Index,
    pub trace: Trace,
    pub error: Option<String>,
    pub message: Option<String>,
    pub needs_picker: bool,
    pub loading: bool,
    pub redraw: bool,
    pub request: u64,
    prefs: Prefs,
    next: u64,
    scan_ticket: u64,
    new_collection: bool,
    listing: Option<u64>,
    folder: Option<Photo>,
    tried: usize,
    auto_skip: bool,
    from_collection: bool,
    waiting_for_tree: bool,
    tree_cursor: usize,
    post_frame: bool,
    requested: Instant,
    frame_count: u64,
    headless: bool,
}

impl Viewer {
    pub fn new(opts: &Options, dirs: &Locations, view: Size, trace: Trace) -> io::Result<Self> {
        let work = Workers::new(dirs, opts.render.is_none())?;
        // Start a named file before reading even the small settings file or
        // connecting to the compositor. No index or sibling scan is needed.
        let direct = opts.input.clone().map(Photo::from);
        let requested = Instant::now();
        if let Some(path) = direct.as_ref() {
            work.pool.request(1, path.clone(), view);
            trace.event(format_args!(
                "event=request id=1 file={:?}",
                files::name(path)
            ));
        }
        let mut prefs = Prefs::read(dirs.prefs.as_deref());
        let mut style = prefs.style;
        if let Some(v) = opts.mode {
            style.mode = v;
        }
        if let Some(v) = opts.light {
            style.light = v;
        }
        if let Some(v) = opts.density {
            style.density = v;
        }
        let root = opts
            .collection
            .clone()
            .unwrap_or_else(|| prefs.collection.clone());
        if opts.remember {
            prefs.collection = root.clone();
            work.save(&prefs);
        }
        let collection = root.map(Photo::from);
        let seed = opts.seed.unwrap_or_else(files::fresh_seed);
        trace.event(format_args!(
            "event=start seed={seed} size={}x{}",
            view.w, view.h
        ));
        let mut nav = Navigation::new(seed, style);
        let from_collection = direct.is_none() && collection.is_some();
        let input = direct.or_else(|| collection.clone());
        if let Some(path) = &input {
            nav.here.book = Book::named(path.clone(), 1);
            if from_collection {
                work.pool.request(1, path.clone(), view);
            }
        }
        Ok(Self {
            nav,
            shown: None,
            view,
            player: Player::new(work.wake.clone())?,
            work,
            table: Surround::default(),
            collection,
            index: Index::default(),
            trace,
            error: None,
            message: None,
            needs_picker: input.is_none(),
            loading: input.is_some(),
            redraw: true,
            request: 1,
            prefs,
            next: 1,
            scan_ticket: 0,
            new_collection: false,
            listing: None,
            folder: None,
            tried: 0,
            auto_skip: false,
            from_collection,
            waiting_for_tree: false,
            tree_cursor: 0,
            post_frame: false,
            requested,
            frame_count: 0,
            headless: opts.render.is_some(),
        })
    }
    pub fn ticket(&mut self) -> u64 {
        self.next += 1;
        self.next
    }
    pub fn book(&self) -> &Book {
        &self.nav.here.book
    }
    pub fn style(&self) -> Style {
        self.nav.here.style
    }
    pub fn rect(&self) -> Option<Rect> {
        self.shown.as_ref().map(|p| self.view.fit(p.image.original))
    }
    pub fn title(&self) -> String {
        self.book()
            .current()
            .map(|p| format!("{} · Locket", files::name(p)))
            .unwrap_or_else(|| "Locket".into())
    }
    pub fn scene(&self, out: &mut [u32], hover: Option<u8>) {
        if let Some(p) = &self.shown {
            Scene {
                view: self.view,
                foreground: &p.image,
                frame: p.frame.as_ref(),
                main: &p.path,
                board: self.table.visible(),
                dark: self.nav.here.dark,
                light: self.style().light,
                hover,
            }
            .render(out);
        } else {
            out.fill(DESK);
        }
    }
    pub fn hit(&self, x: u32, y: u32) -> Option<(u8, Photo)> {
        let shown = self.shown.as_ref()?;
        if self.nav.here.dark || self.loading || shown.id != self.request {
            return None;
        }
        let rect = self.rect()?;
        let margin = rect.rim(self.view) + 1;
        if x + margin >= rect.x
            && x < rect.right() + margin
            && y + margin >= rect.y
            && y < rect.bottom() + margin
        {
            return None;
        }
        let board = self.table.visible()?;
        if board.view() != self.view {
            return None;
        }
        board.hit(x, y, rect, &shown.path)
    }

    pub fn motion(&self) -> &Motion {
        self.shown
            .as_ref()
            .filter(|p| p.id == self.request && !p.preview)
            .map_or(&Motion::Still, |p| &p.image.motion)
    }
    pub fn control(&mut self, action: Control) {
        if let Some(p) = &mut self.shown
            && p.id == self.request
            && !p.preview
        {
            let replay = self.player.ended;
            self.player.control(&p.path, &p.image, self.view, action);
            if replay && self.player.playing {
                // The poster is already the first frame, even while FFmpeg starts.
                p.frame = None;
            }
            self.redraw = true;
        }
    }
    pub fn can_replay_at(&self, x: u32, y: u32) -> bool {
        self.player.ended
            && matches!(self.motion(), Motion::Video(_))
            && self.rect().is_some_and(|r| r.contains(x, y))
    }
    pub fn tick_playback(&mut self) {
        if let Some(p) = &mut self.shown {
            let playing = self.player.playing;
            self.redraw |= self.player.poll(&mut p.frame, &mut self.message);
            if playing && self.player.ended && self.player.looping {
                self.control(Control::Toggle);
            }
        }
    }

    fn request_current(&mut self) {
        let Some(path) = self.book().current().cloned() else {
            return;
        };
        self.player.clear();
        self.request = self.ticket();
        self.loading = true;
        self.post_frame = false;
        self.error = None;
        self.requested = Instant::now();
        self.trace.event(format_args!(
            "event=request id={} file={:?}",
            self.request,
            files::name(&path)
        ));
        self.work.pool.request(self.request, path, self.view);
    }
    pub fn resize(&mut self, size: Size) {
        if self.view == size {
            return;
        }
        self.view = size;
        self.redraw = true;
        if !matches!(self.motion(), Motion::Still) {
            // Keep the clock, audio and current frame across live resizes.
            self.sync_table();
        } else if self.book().current().is_some() && self.error.is_none() {
            self.request_current();
        }
    }
    pub fn open(&mut self, path: Photo) {
        self.nav.history.clear();
        self.from_collection = false;
        self.waiting_for_tree = false;
        self.auto_skip = false;
        self.listing = None;
        self.needs_picker = false;
        self.folder = None;
        self.nav.here.book = Book::named(path, self.ticket());
        self.request_current();
    }
    pub fn visit(&mut self, path: Photo) {
        let ticket = self.ticket();
        if !matches!(self.motion(), Motion::Still) {
            self.nav.here.book.bookmark = self.player.bookmark();
        }
        if self.nav.visit(path, ticket) {
            self.listing = None;
            self.auto_skip = false;
            self.request_current();
        }
    }
    pub fn back(&mut self) -> bool {
        if !self.nav.back() {
            return false;
        }
        self.auto_skip = false;
        self.listing = None;
        self.request_current();
        true
    }
    pub fn page(&mut self, delta: isize) {
        self.auto_skip = false;
        if self.nav.here.book.step(delta) {
            self.request_current();
        }
    }
    pub fn select(&mut self, index: usize) {
        self.auto_skip = false;
        if self.nav.here.book.select(index) {
            self.request_current();
        }
    }
    pub fn retry(&mut self) {
        if self.book().current().is_some() {
            self.request_current();
        } else if let Some(dir) = self.folder.clone() {
            self.open(dir);
        }
    }
    fn siblings(&mut self) {
        let book = self.book();
        if book.pending
            && self.listing != Some(book.ticket)
            && let Some(p) = book.current()
            && let Some(dir) = p.parent()
        {
            self.work
                .task(Task::Folder(book.ticket, dir.into(), Some(p.clone())));
            self.listing = Some(book.ticket);
        }
    }
    fn prefetch(&self) {
        let near = self.book().neighbours().filter(|_| !self.headless).cloned();
        self.work.pool.prefetch(self.request, near, self.view);
    }
    pub fn count(&self) -> Option<u64> {
        (self.scan_ticket != 0).then_some(self.index.count)
    }
    fn sync_table(&mut self) {
        if let Some(rect) = self.rect() {
            if self.scan_ticket == 0 && !self.post_frame {
                if !self.nav.here.dark && rect.room_for_prints(self.view) {
                    self.scan();
                } else {
                    // A perfect fit should not wake up a large collection
                    // on another disk. Revisit this on page or resize.
                    self.index.complete = true;
                }
            }
            self.table.sync(&self.work, &self.nav.here, self.view, rect);
        }
    }

    /// Only called after painting the first available frame. A newly
    /// requested picture always goes first, even with a cold library.
    pub fn after_frame(&mut self) {
        if self.post_frame {
            self.post_frame = false;
            self.siblings();
            self.prefetch();
            self.sync_table();
        }
    }
    pub fn next_frame(&self) -> u64 {
        self.frame_count + 1
    }
    pub fn committed(&mut self) -> u64 {
        self.frame_count += 1;
        if let Some(shown) = &self.shown {
            self.trace.event(format_args!("event=commit frame={} id={} preview={} prints={} remaining={} complete={} elapsed_ms={:.3}",
                self.frame_count,shown.id,u8::from(shown.preview),
                u8::from(self.trace.enabled && self.table.visible().is_some_and(|b|b.shows_print(self.view.fit(shown.image.original)))),self.table.pending(),
                u8::from(self.index.complete && self.table.complete() && !self.post_frame),
                self.requested.elapsed().as_secs_f64()*1000.));
        }
        self.redraw = false;
        self.after_frame();
        self.frame_count
    }
    fn scan(&mut self) {
        self.scan_ticket = self.ticket();
        self.index.complete = false;
        if self.collection.is_none() {
            self.index = Index {
                complete: true,
                ..Index::default()
            };
        }
        self.work.scan(
            self.scan_ticket,
            self.collection.clone(),
            self.nav.here.deal.seed,
        );
    }
    pub fn choose(&mut self, collection: Option<Photo>) {
        self.prefs.collection = collection.as_deref().map(Path::to_path_buf);
        self.work.save(&self.prefs);
        self.collection = collection;
        self.new_collection = true;
        self.table.clear(&self.work);
        self.index = Index::default();
        self.nav.redeal(&[], true);
        if self.shown.is_none()
            && !self.loading
            && let Some(path) = self.collection.clone()
        {
            self.open(path);
            self.from_collection = true;
            self.scan_ticket = 0;
            self.tree_cursor = 0;
        } else {
            self.scan();
        }
        self.redraw = true;
    }
    pub fn set_style(&mut self, mode: Mode) {
        self.nav.here.dark = false;
        self.nav.here.style.mode = mode;
        self.prefs.style.mode = mode;
        self.work.save(&self.prefs);
        self.sync_table();
        self.redraw = true;
    }
    pub fn set_level(&mut self, density: bool, value: u8) {
        if density {
            let v = value.min(100);
            if self.style().density == v {
                return;
            }
            self.prefs.style.density = v;
            self.nav.here.style.density = v;
            self.sync_table();
        } else {
            let v = value.clamp(15, 100);
            if self.style().light == v {
                return;
            }
            self.prefs.style.light = v;
            self.nav.here.style.light = v;
        }
        self.work.save(&self.prefs);
        self.redraw = true;
    }
    pub fn dark(&mut self) {
        self.nav.here.dark = !self.nav.here.dark;
        self.sync_table();
        self.redraw = true;
    }
    pub fn shuffle(&mut self) {
        if self.nav.here.dark {
            self.nav.here.dark = false;
        }
        self.table.revalidate();
        self.nav.reshuffle(&self.index.photos);
        self.trace.event(format_args!(
            "event=shuffle seed={}",
            self.nav.here.deal.seed
        ));
        if self.index.photos.is_empty() {
            self.message = Some(
                if self.collection.is_some() {
                    "No prints yet. Checking the collection…"
                } else {
                    "Choose a collection with C to fill the margins."
                }
                .into(),
            );
        }
        self.scan();
        self.sync_table();
        self.redraw = true;
    }

    fn ready(&mut self, id: u64, path: Photo, image: Image, preview: bool) {
        if id != self.request || (!self.loading && preview) {
            return;
        }
        self.nav.here.deal.exclude(&path);
        if image.identity != (0, 0)
            && let Some(alias) = self.table.same_file(image.identity, &path)
        {
            if self.nav.here.deal.cards.contains(&path) {
                self.nav.here.deal.remove(&alias, Some(&path));
            } else {
                self.nav.here.deal.exclude(&alias);
            }
        }
        // Once even the early progressive frame has actually been sent to
        // Wayland, folder I/O and neighbour decoding can overlap refinement.
        self.post_frame = true;
        self.shown = Some(Shown {
            id,
            path,
            image,
            frame: None,
            preview,
        });
        self.redraw = true;
        if !preview {
            if !self.headless {
                if let Some(mark) = self.nav.here.book.bookmark.take() {
                    self.control(Control::Restore(mark));
                } else if matches!(self.motion(), Motion::Gif(_) | Motion::Video(_)) {
                    self.control(Control::Toggle);
                }
            }
            self.auto_skip = false;
            self.from_collection = false;
            self.loading = false;
            self.error = None;
        }
    }
    fn problem(&mut self, msg: String) {
        self.loading = false;
        self.work.pool.cancel(self.request);
        self.error = Some(msg);
        self.redraw = true;
        if self.from_collection && !self.headless {
            self.needs_picker = true;
        }
        self.from_collection = false;
        self.siblings();
    }
    fn failed(&mut self, path: &Path, why: &str) {
        self.trace.event(format_args!(
            "event=failed id={} error={why:?}",
            self.request
        ));
        self.tried += 1;
        if self.auto_skip && self.tried < self.book().list.len() && self.nav.here.book.step(1) {
            self.request_current();
        } else if self.from_collection && self.folder.is_some() {
            self.next_in_tree();
        } else {
            self.auto_skip = false;
            self.problem(format!("{} · {why}", files::name(path)));
        }
    }

    /// A configured collection may consist entirely of subdirectories.
    /// Keep trying named files until one decodes, then discover only its
    /// local siblings. An explicit directory never changes directories.
    fn next_in_tree(&mut self) {
        self.waiting_for_tree = true;
        if self.scan_ticket == 0 {
            self.scan();
            return;
        }
        while let Some(file) = self.index.photos.get(self.tree_cursor).cloned() {
            self.tree_cursor += 1;
            if file.parent() == self.collection.as_deref() {
                continue;
            }
            self.waiting_for_tree = false;
            self.auto_skip = false;
            self.nav.here.book = Book::named(file, self.ticket());
            self.request_current();
            return;
        }
        if self.index.complete {
            self.waiting_for_tree = false;
            self.problem("No viewable images or videos in the collection".into());
        }
    }
    fn collection(&mut self, result: io::Result<Index>) {
        let index = match result {
            Ok(idx) => idx,
            Err(e) => {
                self.message = Some(format!("Collection unavailable · {e}"));
                Index {
                    complete: true,
                    ..Index::default()
                }
            }
        };
        self.trace.event(format_args!(
            "event=index files={} complete={}",
            index.count, index.complete
        ));
        let changed = index.photos != self.index.photos;
        self.index = index;
        if changed {
            self.tree_cursor = 0;
        }
        if self.waiting_for_tree {
            self.next_in_tree();
        }
        if changed {
            self.nav.redeal(&self.index.photos, self.new_collection);
            if !self.post_frame {
                self.sync_table();
            }
        }
        if self.index.complete {
            self.new_collection = false;
        }
        // If an empty collection replaced old prints they need to disappear.
        // Otherwise the next real paint result requests the redraw.
        self.redraw |= changed && self.index.photos.is_empty();
    }

    pub fn update(&mut self, update: Update) {
        match update {
            Update::Preview { id, image } if self.request == id && !self.headless => {
                if let Some(path) = self.book().current().cloned() {
                    if self.shown.as_ref().is_some_and(|s| {
                        s.path == path && (!s.preview || s.image.bytes() >= image.bytes())
                    }) {
                        return;
                    }
                    self.trace.event(format_args!(
                        "event=preview id={id} size={}x{}",
                        image.raster.size.w, image.raster.size.h
                    ));
                    self.ready(id, path, image, true);
                }
            }
            Update::Ready {
                id,
                path,
                result,
                timing,
            } if self.request == id => {
                if self.book().current() != Some(&path) {
                    return;
                }
                match result {
                    Ok(img) => {
                        self.trace.event(format_args!("event=ready id={id} read_ms={:.3} decode_ms={:.3} scale_ms={:.3} hit={} original={}x{}",
                            timing.read.as_secs_f64()*1000.,timing.decode.as_secs_f64()*1000.,timing.scale.as_secs_f64()*1000.,
                            timing.hit.unwrap_or("none"),img.original.w,img.original.h));
                        self.ready(id, path, img, false);
                    }
                    Err(why) => self.failed(&path, &why),
                }
            }
            Update::Directory(id) if id == self.request => {
                if let Some(path) = self.book().current().cloned() {
                    let ticket = self.book().ticket;
                    self.nav.here.book = Book::folder(ticket);
                    self.listing = Some(ticket);
                    self.folder = Some(path.clone());
                    self.work.task(Task::Folder(ticket, path, None));
                }
            }
            Update::Folder { ticket, result } => {
                let active = self.book().ticket == ticket;
                if active && self.book().list.is_empty() {
                    self.listing = None;
                    match result {
                        Ok(list) if !list.is_empty() => {
                            self.nav.here.book = Book::at(list, 0, ticket);
                            self.auto_skip = true;
                            self.tried = 0;
                            self.request_current();
                        }
                        _ if self.from_collection => self.next_in_tree(),
                        Ok(_) => {
                            self.problem("No supported images or videos in this folder".into())
                        }
                        Err(e) => self.problem(format!("Cannot open that folder · {e}")),
                    }
                } else {
                    if let Ok(list) = result {
                        let moved = self.nav.discover(ticket, &list);
                        if moved {
                            self.request_current();
                        } else if active
                            && !self.post_frame
                            && self.shown.as_ref().is_some_and(|p| p.id == self.request)
                        {
                            self.prefetch();
                        }
                    } else if active {
                        self.nav.here.book.pending = false;
                    }
                }
            }
            Update::Collection { ticket, result } if ticket == self.scan_ticket => {
                self.collection(result)
            }
            Update::Small {
                era,
                path,
                result,
                timing,
            } if era == self.table.epoch => {
                if timing.hit == Some("disk") {
                    self.table.disk_hits += 1;
                }
                let result = result.and_then(|img| {
                    if self
                        .shown
                        .as_ref()
                        .is_some_and(|s| img.identity == s.image.identity)
                        || self.table.same_file(img.identity, &path).is_some()
                    {
                        Err("Already visible under another name".into())
                    } else {
                        Ok(img)
                    }
                });
                if let Err(bad) = self.table.receive(&self.work, era, path, result) {
                    let current = self.nav.here.book.current().map(AsRef::as_ref);
                    self.nav.here.deal.remove(&bad, current);
                    self.sync_table();
                    self.redraw = true;
                }
            }
            Update::Table {
                epoch,
                revision,
                board,
            } => {
                if self.table.accept(epoch, revision, board) {
                    if self.table.complete() {
                        self.trace.event(format_args!(
                            "event=table_ready disk_hits={}",
                            self.table.disk_hits
                        ));
                    }
                    // Don't spend a whole additional frame upscaling a
                    // transient preview while the full image is imminent.
                    if !self.loading || self.requested.elapsed().as_millis() > 75 {
                        self.redraw = true;
                    }
                }
            }
            Update::SaveFailed(e) => self.message = Some(format!("Could not save settings · {e}")),
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests;
