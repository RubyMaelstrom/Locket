//! Workers wake poll(2) via one eventfd. No wait loops on the UI thread.
//! Generation numbers cross each asynchronous boundary, including the
//! directory browser, so late responses cannot change a newer selection.
mod decode;
pub mod playback;
use crate::{
    board::{Board, Plan},
    cache::{self, Image},
    config::{Locations, Prefs},
    files::{self, Index, Listing, Photo, Photos},
    media::Timing,
    sys,
};
use std::{
    io::{self, Read},
    os::fd::{AsRawFd, OwnedFd},
    path::PathBuf,
    sync::{
        Arc, Condvar, Mutex,
        atomic::{AtomicU64, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
};

pub enum Update {
    Fonts(Box<crate::ui::Fonts>),
    Directory(u64),
    Ready {
        id: u64,
        path: Photo,
        result: Result<Image, String>,
        timing: Timing,
    },
    Preview {
        id: u64,
        image: Image,
    },
    Small {
        era: u64,
        path: Photo,
        result: Result<Image, String>,
        timing: Timing,
    },
    Folder {
        ticket: u64,
        result: io::Result<Photos>,
    },
    Collection {
        ticket: u64,
        result: io::Result<Index>,
    },
    Table {
        epoch: u64,
        revision: u64,
        board: Arc<Board>,
    },
    Entries {
        ticket: u64,
        result: io::Result<Listing>,
    },
    Dropped(u32, Option<PathBuf>),
    SaveFailed(String),
}

pub enum Task {
    Fonts,
    Folder(u64, Photo, Option<Photo>),
    Picker(u64, Photo, bool, bool),
    Drop(u32, OwnedFd),
}

#[derive(Clone)]
struct Notify {
    tx: SyncSender<Update>,
    wake: Arc<sys::EventFd>,
}
impl Notify {
    fn send(&self, update: Update) {
        if self.tx.send(update).is_ok() {
            self.wake.signal();
        }
    }
}

/// One in-flight job and one replaceable pending job. Intermediate resize,
/// layout and slider requests are coalesced, including their allocations.
struct Slot<T> {
    pending: Mutex<(Option<T>, bool)>,
    wake: Condvar,
    epoch: AtomicU64,
}
impl<T> Slot<T> {
    fn new() -> Arc<Self> {
        Arc::new(Self {
            pending: Mutex::new((None, false)),
            wake: Condvar::new(),
            epoch: AtomicU64::new(0),
        })
    }
    fn put(&self, epoch: u64, job: Option<T>) {
        self.epoch.store(epoch, Ordering::Release);
        self.pending.lock().unwrap().0 = job;
        self.wake.notify_one();
    }
    fn live(&self, epoch: u64) -> bool {
        self.epoch.load(Ordering::Acquire) == epoch
    }
    fn take(&self) -> Option<T> {
        let mut state = self.pending.lock().unwrap();
        while state.0.is_none() && !state.1 {
            state = self.wake.wait(state).unwrap();
        }
        state.0.take()
    }
    fn close(&self) {
        self.epoch.fetch_add(1, Ordering::Release);
        self.pending.lock().unwrap().1 = true;
        self.wake.notify_one();
    }
}
type Scan = (u64, Photo, u64);
type Paint = (u64, u64, Plan);

pub struct Workers {
    pub pool: decode::Pool,
    pub wake: Arc<sys::EventFd>,
    pub rx: Receiver<Update>,
    io: mpsc::Sender<Task>,
    scans: Arc<Slot<Scan>>,
    paints: Arc<Slot<Paint>>,
    prefs: Arc<Slot<Prefs>>,
    writer: Option<JoinHandle<()>>,
}

fn receive(fd: OwnedFd) -> Option<PathBuf> {
    let mut bytes = vec![];
    let mut file = std::fs::File::from(fd);
    let start = std::time::Instant::now();
    while bytes.len() < 65536 && start.elapsed().as_secs() < 3 {
        let mut poll = [sys::pollfd {
            fd: file.as_raw_fd(),
            events: sys::POLLIN,
            revents: 0,
        }];
        if sys::poll_fds(&mut poll, 1000).ok()? == 0 {
            return None;
        }
        let mut chunk = [0; 4096];
        match file.read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => bytes.extend_from_slice(&chunk[..n]),
            Err(e) if e.kind() == io::ErrorKind::WouldBlock => continue,
            Err(_) => return None,
        }
        if bytes.contains(&b'\n')
            && let Some(path) = files::drop_path(&bytes)
        {
            return Some(path);
        }
    }
    files::drop_path(&bytes)
}

impl Workers {
    pub fn new(locations: &Locations, previews: bool) -> io::Result<Self> {
        let wake = Arc::new(sys::EventFd::new()?);
        let (tx, rx) = mpsc::sync_channel(12);
        let notify = Notify {
            tx,
            wake: wake.clone(),
        };
        let pool = decode::Pool::new(notify.clone(), locations.cache.clone(), previews)?;
        let (io, inputs) = mpsc::channel();
        let scans = Slot::new();
        let paints = Slot::new();
        let prefs = Slot::new();
        let writer = {
            let saves: Arc<Slot<Prefs>> = prefs.clone();
            let settings = locations.prefs.clone();
            let n = notify.clone();
            thread::Builder::new()
                .name("settings".into())
                .spawn(move || {
                    while let Some(prefs) = saves.take() {
                        let result = settings
                            .as_deref()
                            .ok_or_else(|| io::Error::other("No XDG config directory"))
                            .and_then(|p| prefs.write(p));
                        if let Err(e) = result {
                            // Never block application shutdown on an error message.
                            let _ = n.tx.try_send(Update::SaveFailed(e.to_string()));
                            n.wake.signal();
                        }
                    }
                })?
        };
        {
            let n = notify.clone();
            thread::Builder::new()
                .name("folders".into())
                .spawn(move || {
                    while let Ok(task) = inputs.recv() {
                        n.send(match task {
                            Task::Fonts => Update::Fonts(Box::new(crate::ui::Fonts::load())),
                            Task::Folder(ticket, dir, file) => Update::Folder {
                                ticket,
                                result: files::siblings(&dir, file.as_deref()),
                            },
                            Task::Picker(ticket, dir, folders, hidden) => Update::Entries {
                                ticket,
                                result: files::picker(&dir, folders, hidden),
                            },
                            Task::Drop(offer, fd) => Update::Dropped(offer, receive(fd)),
                        });
                    }
                })?;
        }
        {
            let scans: Arc<Slot<Scan>> = scans.clone();
            let n = notify.clone();
            let cache = locations.cache.clone();
            thread::Builder::new()
                .name("collection".into())
                .spawn(move || {
                    while let Some((ticket, root, seed)) = scans.take() {
                        let result = files::scan(
                            &root,
                            cache.as_deref(),
                            seed,
                            || scans.live(ticket),
                            |index| {
                                n.send(Update::Collection {
                                    ticket,
                                    result: Ok(index),
                                });
                            },
                        );
                        if let Err(e) = result {
                            n.send(Update::Collection {
                                ticket,
                                result: Err(e),
                            });
                        }
                        if let Some(dir) = &cache
                            && scans.live(ticket)
                        {
                            cache::prune(dir);
                        }
                    }
                })?;
        }
        {
            let paints: Arc<Slot<Paint>> = paints.clone();
            thread::Builder::new()
                .name("tabletop".into())
                .spawn(move || {
                    let mut last: Option<Arc<Board>> = None;
                    while let Some((epoch, revision, plan)) = paints.take() {
                        if let Some(board) =
                            Board::build(plan, last.as_deref(), || !paints.live(epoch))
                        {
                            let board = Arc::new(board);
                            last = Some(board.clone());
                            notify.send(Update::Table {
                                epoch,
                                revision,
                                board,
                            });
                        }
                    }
                })?;
        }
        Ok(Self {
            pool,
            wake,
            rx,
            io,
            scans,
            paints,
            prefs,
            writer: Some(writer),
        })
    }
    pub fn task(&self, task: Task) {
        let _ = self.io.send(task);
    }
    pub fn scan(&self, id: u64, root: Option<Photo>, seed: u64) {
        self.scans.put(id, root.map(|p| (id, p, seed)));
    }
    pub fn paint(&self, epoch: u64, revision: u64, plan: Option<Plan>) {
        self.paints.put(epoch, plan.map(|p| (epoch, revision, p)));
    }
    pub fn save(&self, prefs: &Prefs) {
        self.prefs.put(0, Some(prefs.clone()));
    }
}
impl Drop for Workers {
    fn drop(&mut self) {
        self.scans.close();
        self.paints.close();
        self.prefs.close();
        // Settings are the only state that isn't disposable.
        if let Some(handle) = self.writer.take() {
            let _ = handle.join();
        }
    }
}
