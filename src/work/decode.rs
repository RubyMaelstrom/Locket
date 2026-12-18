//! Three bounded workers. One is reserved for foreground work, the other
//! two can take a newer request even while a superseded decode is in flight.
use super::{Notify, Update};
use crate::{
    cache::{Image, Key, Memory},
    files::{Photo, Photos},
    geometry::Size,
    media::{self, CANCELLED, MAX_SCRATCH, Source, Timing},
    video,
};
use std::{
    collections::VecDeque,
    path::PathBuf,
    sync::{Arc, Condvar, Mutex, RwLock},
    thread,
    time::Instant,
};

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Role {
    Main(u64),
    Near(u64),
    Print(u64),
    Cached(u64),
}
#[derive(Clone, Debug)]
struct Job {
    role: Role,
    path: Photo,
    view: Option<Size>,
}
impl Job {
    fn same(&self, other: &Job) -> bool {
        self.view == other.view
            && self.path == other.path
            && matches!(self.role, Role::Cached(_)) == matches!(other.role, Role::Cached(_))
    }
}

#[derive(Default)]
struct Queue {
    main: Option<Job>,
    cached: Option<Job>,
    near: VecDeque<Job>,
    prints: VecDeque<Job>,
    busy: Vec<Job>,
    request: u64,
    deal: u64,
    paused: bool,
    stopped: bool,
}

impl Queue {
    fn next(&mut self, spare: bool) -> Option<Job> {
        let ready = self
            .main
            .as_ref()
            .is_some_and(|m| !self.busy.iter().any(|j| j.same(m)));
        let item = if ready {
            self.main.take()
        } else if self.cached.is_some() {
            self.cached.take()
        } else if spare && !self.paused {
            self.near.pop_front().or_else(|| self.prints.pop_front())
        } else {
            None
        }?;
        self.busy.push(item.clone());
        Some(item)
    }
    fn valid(&self, job: &Job) -> bool {
        if self.stopped {
            return false;
        }
        match job.role {
            Role::Main(id) | Role::Near(id) => {
                id == self.request || self.main.as_ref().is_some_and(|m| m.same(job))
            }
            Role::Print(deal) => deal == self.deal,
            Role::Cached(id) => id == self.request && self.paused,
        }
    }
    fn complete(&mut self, job: &Job, cancelled: bool) -> Option<Role> {
        self.busy.retain(|x| x.role != job.role || !x.same(job));
        if cancelled || !self.valid(job) {
            return None;
        }
        // If the user has just paged into a prefetch, promote its result.
        if self.main.as_ref().is_some_and(|m| m.same(job)) {
            return self.main.take().map(|m| m.role);
        }
        Some(job.role)
    }
    fn replace(&mut self, path: Photo, view: Size, id: u64) {
        self.main = Some(Job {
            role: Role::Main(id),
            path,
            view: Some(view),
        });
        self.request = id;
        self.near.clear();
        self.paused = true;
    }
}

struct State {
    jobs: Mutex<Queue>,
    wake: Condvar,
    scratch: Mutex<usize>,
    video_helpers: RwLock<()>,
    freed: Condvar,
    full: Mutex<Memory>,
    small: Mutex<Memory>,
    cache: Option<PathBuf>,
    notify: Notify,
    previews: bool,
}
struct Permit<'a>(&'a State, usize);
impl Drop for Permit<'_> {
    fn drop(&mut self) {
        *self.0.scratch.lock().unwrap() -= self.1;
        self.0.freed.notify_all();
    }
}

pub struct Pool(Arc<State>);
impl Pool {
    pub(super) fn new(
        notify: Notify,
        cache: Option<PathBuf>,
        previews: bool,
    ) -> std::io::Result<Self> {
        let state = Arc::new(State {
            jobs: Mutex::default(),
            wake: Condvar::new(),
            scratch: Mutex::new(0),
            video_helpers: RwLock::new(()),
            freed: Condvar::new(),
            full: Mutex::new(Memory::new(96 << 20)),
            small: Mutex::new(Memory::new(48 << 20)),
            cache,
            notify,
            previews,
        });
        for id in 0..3 {
            let state = state.clone();
            thread::Builder::new()
                .name(format!("decode-{id}"))
                .spawn(move || state.run(id != 0))?;
        }
        Ok(Self(state))
    }
    pub fn request(&self, id: u64, path: Photo, view: Size) {
        let mut q = self.0.jobs.lock().unwrap();
        q.replace(path.clone(), view, id);
        // The direct decoder never waits for this speculative disk read.
        q.cached = (self.0.cache.is_some() && self.0.previews).then_some(Job {
            role: Role::Cached(id),
            path,
            view: Some(view),
        });
        self.0.wake.notify_all();
    }
    pub fn cancel(&self, id: u64) {
        let mut q = self.0.jobs.lock().unwrap();
        q.main = None;
        q.cached = None;
        q.near.clear();
        q.paused = false;
        q.request = id;
        self.0.wake.notify_all();
    }
    pub fn prefetch(&self, id: u64, paths: impl IntoIterator<Item = Photo>, view: Size) {
        let mut q = self.0.jobs.lock().unwrap();
        if id != q.request {
            return;
        }
        q.paused = false;
        q.cached = None;
        q.near.clear();
        for path in paths.into_iter().take(2) {
            let job = Job {
                role: Role::Near(id),
                path,
                view: Some(view),
            };
            if !q.busy.iter().any(|x| x.same(&job) && q.valid(x)) {
                q.near.push_back(job);
            }
        }
        self.0.wake.notify_all();
    }
    pub fn prints(&self, deal: u64, paths: &Photos, slots: &[usize]) {
        let mut q = self.0.jobs.lock().unwrap();
        q.deal = deal;
        q.prints.clear();
        for &i in slots {
            let Some(path) = paths.get(i) else { continue };
            let job = Job {
                role: Role::Print(deal),
                path: path.clone(),
                view: None,
            };
            if !q.busy.iter().any(|x| x.same(&job) && q.valid(x)) {
                q.prints.push_back(job);
            }
        }
        self.0.wake.notify_all();
    }
}

impl Drop for Pool {
    fn drop(&mut self) {
        self.0.jobs.lock().unwrap().stopped = true;
        self.0.wake.notify_all();
        // Other disposable work can finish on its own. Let any in-flight
        // poster jobs cancel and reap their children before process exit.
        drop(self.0.video_helpers.write().unwrap());
    }
}

impl State {
    fn run(&self, spare: bool) {
        loop {
            let job = {
                let mut q = self.jobs.lock().unwrap();
                loop {
                    if q.stopped {
                        return;
                    }
                    if let Some(job) = q.next(spare) {
                        break job;
                    }
                    q = self.wake.wait(q).unwrap();
                }
            };
            let mut timing = Timing::default();
            let mut directory = false;
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                self.load(&job, &mut timing, &mut directory)
            }))
            .unwrap_or_else(|_| Err("Damaged or unsupported file".to_owned()));
            let cancelled = matches!(&result,Err(s) if s==CANCELLED);
            let role = self.jobs.lock().unwrap().complete(&job, cancelled);
            self.wake.notify_all();
            let Some(role) = role else { continue };
            match role {
                Role::Main(id) if directory => self.notify.send(Update::Directory(id)),
                Role::Main(id) => self.notify.send(Update::Ready {
                    id,
                    path: job.path,
                    result,
                    timing,
                }),
                Role::Print(era) => self.notify.send(Update::Small {
                    era,
                    path: job.path,
                    result,
                    timing,
                }),
                Role::Cached(id) => {
                    if let Ok(image) = result {
                        self.notify.send(Update::Preview { id, image });
                    }
                }
                Role::Near(_) => {}
            }
        }
    }

    fn stale(&self, job: &Job) -> bool {
        !self.jobs.lock().unwrap().valid(job)
    }

    fn reserve(&self, amount: usize) -> Permit<'_> {
        let mut used = self.scratch.lock().unwrap();
        while *used + amount > MAX_SCRATCH {
            used = self.freed.wait(used).unwrap();
        }
        *used += amount;
        Permit(self, amount)
    }

    fn load(&self, job: &Job, timing: &mut Timing, directory: &mut bool) -> Result<Image, String> {
        let start = Instant::now();
        let file = media::open(&job.path).inspect_err(|_| *directory = job.path.is_dir())?;
        let metadata = file.metadata().map_err(|e| e.to_string())?;
        let key = Key::new(job.path.clone(), job.view, &metadata);
        if matches!(job.role, Role::Cached(_)) {
            // The main worker already checks both memory caches. In
            // particular, never race a hot neighbour with its rough preview.
            if self.full.lock().unwrap().get(&key).is_some()
                || self.small.lock().unwrap().get(&key.small()).is_some()
            {
                return Err(CANCELLED.into());
            }
            return self
                .cache
                .as_deref()
                .and_then(|dir| key.small().read(dir))
                .ok_or_else(|| CANCELLED.into());
        }
        let ram = if job.view.is_some() {
            &self.full
        } else {
            &self.small
        };
        if let Some(image) = ram.lock().unwrap().get(&key) {
            timing.hit = Some("ram");
            timing.read = start.elapsed();
            return Ok(image);
        }
        if job.view.is_none()
            && let Some(dir) = &self.cache
            && let Some(img) = key.read(dir)
        {
            ram.lock().unwrap().add(key, img.clone());
            timing.hit = Some("disk");
            timing.read = start.elapsed();
            return Ok(img);
        }
        let main = if self.previews
            && let Role::Main(id) = job.role
        {
            Some(id)
        } else {
            None
        };
        let mut sent = false;
        if let Some(id) = main {
            let small = key.small();
            let preview = self.small.lock().unwrap().get(&small);
            // Don't wait on the disk cache when opening a named file.
            if let Some(image) = preview
                && !self.stale(job)
            {
                self.notify.send(Update::Preview { id, image });
                sent = true;
            }
        }
        if self.stale(job) {
            return Err(CANCELLED.into());
        }
        let mut decoded = if video::candidate(&file, &job.path) {
            timing.read = start.elapsed();
            let _permit = self.reserve(64 << 20);
            let _active = self.video_helpers.read().unwrap();
            if self.stale(job) {
                return Err(CANCELLED.into());
            }
            let picture = video::poster(&file, job.view, || self.stale(job))?;
            timing.decode = start.elapsed() - timing.read;
            picture
        } else {
            let source = Source::read(file)?;
            timing.read = start.elapsed();
            if self.stale(job) {
                return Err(CANCELLED.into());
            }
            if !sent
                && let Some(id) = main
                && let Some(mut picture) = source.embedded()
            {
                picture.identity = key.identity;
                self.notify.send(Update::Preview {
                    id,
                    image: Arc::new(picture),
                });
                sent = true;
            }
            let _permit = self.reserve(source.scratch(job.view)?);
            if self.stale(job) {
                return Err(CANCELLED.into());
            }
            let mut emit = |mut picture: media::Picture| {
                picture.identity = key.identity;
                if let Some(id) = main
                    && !self.stale(job)
                {
                    self.notify.send(Update::Preview {
                        id,
                        image: Arc::new(picture),
                    });
                }
            };
            source.decode(
                job.view,
                timing,
                if main.is_some() && !sent {
                    Some(&mut emit)
                } else {
                    None
                },
                || self.stale(job),
            )?
        };
        decoded.identity = key.identity;
        let pic = Arc::new(decoded);
        ram.lock().unwrap().add(key.clone(), pic.clone());
        if job.view.is_none()
            && let Some(dir) = &self.cache
        {
            let _ = key.save(dir, &pic);
        }
        Ok(pic)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn path(s: &str) -> Photo {
        std::path::Path::new(s).into()
    }
    #[test]
    fn newest_wins_even_after_reversing() {
        let mut q = Queue::default();
        let view = Size::new(16, 12);
        q.replace(path("a"), view, 1);
        let a = q.next(false).unwrap();
        q.replace(path("b"), view, 2);
        let b = q.next(true).unwrap();
        q.replace(path("c"), view, 3);
        q.replace(path("b"), view, 4);
        assert!(q.next(true).is_none());
        assert_eq!(q.complete(&b, false), Some(Role::Main(4)));
        assert_eq!(q.complete(&a, false), None);
        assert!(q.next(false).is_none());
    }
    #[test]
    fn prefetch_promotes_and_pending_work_is_prioritized() {
        let mut q = Queue {
            request: 1,
            ..Queue::default()
        };
        let view = Size::new(640, 480);
        q.near.push_back(Job {
            role: Role::Near(1),
            path: path("a"),
            view: Some(view),
        });
        q.prints.push_back(Job {
            role: Role::Print(0),
            path: path("b"),
            view: None,
        });
        assert!(q.next(false).is_none());
        let near = q.next(true).unwrap();
        q.replace(path("a"), view, 2);
        assert!(q.next(true).is_none());
        assert_eq!(q.complete(&near, false), Some(Role::Main(2)));
        q.replace(path("c"), view, 3);
        assert_eq!(q.next(true).unwrap().role, Role::Main(3));
    }
    #[test]
    fn cancelled_race_retries_instead_of_losing_request() {
        let mut q = Queue::default();
        let v = Size::new(32, 32);
        q.replace(path("a"), v, 1);
        let job = q.next(false).unwrap();
        q.replace(path("b"), v, 2);
        q.replace(path("a"), v, 3);
        assert!(q.complete(&job, true).is_none());
        assert_eq!(q.next(true).unwrap().role, Role::Main(3));
    }
}
