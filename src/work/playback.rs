//! One foreground decoder. Replacing a request drops its frame receiver,
//! interrupts the clock and makes all of its subsequent output unreachable.
use super::Slot;
use crate::{
    cache::Image,
    files::Photo,
    geometry::Size,
    media::{self, Motion},
    navigation::Bookmark,
    pixels::Raster,
    sys::EventFd,
    trace::Trace,
    video::{self, mpv},
};
use std::{
    io,
    os::unix::fs::MetadataExt,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
    thread::{self, JoinHandle},
    time::{Duration, Instant},
};

pub enum Control {
    Toggle,
    Loop,
    Seek(f64),
    Mute,
    Restore(Bookmark),
}

enum Output {
    Frame(Raster, f64),
    End,
    Error(String),
    Silent(String),
}

struct Request {
    id: u64,
    path: Photo,
    poster: Image,
    view: Size,
    at: f64,
    play: bool,
    mute: Option<Arc<AtomicBool>>,
    tx: SyncSender<Output>,
}

pub struct Player {
    pub playing: bool,
    pub muted: bool,
    pub looping: bool,
    pub position: f64,
    pub ended: bool,
    id: u64,
    jobs: Arc<Slot<Request>>,
    live_mute: Option<Arc<AtomicBool>>,
    thread: Option<JoinHandle<()>>,
    rx: Option<Receiver<Output>>,
}

impl Player {
    pub fn new(wake: Arc<EventFd>, trace: Trace) -> io::Result<Self> {
        let jobs = Slot::<Request>::new();
        let queue = jobs.clone();
        let thread = thread::Builder::new()
            .name("playback".into())
            .spawn(move || {
                while let Some(job) = queue.take() {
                    let session = Session {
                        jobs: &queue,
                        wake: &wake,
                        job: &job,
                        trace,
                    };
                    let result = match &job.poster.motion {
                        Motion::Gif(data) => session.gif(data),
                        Motion::Video(info) => session.video(*info),
                        Motion::Still => continue,
                    };
                    if let Err(e) = result {
                        session.send(Output::Error(e));
                    } else if job.play {
                        session.send(Output::End);
                    }
                }
            })?;
        Ok(Self {
            playing: false,
            muted: false,
            looping: false,
            position: 0.,
            ended: false,
            id: 0,
            jobs,
            live_mute: None,
            thread: Some(thread),
            rx: None,
        })
    }

    fn stop(&mut self) {
        self.id += 1;
        self.rx = None;
        self.live_mute = None;
        self.jobs.put(self.id, None);
        self.playing = false;
    }

    pub fn clear(&mut self) {
        self.stop();
        self.ended = false;
        self.position = 0.;
    }

    pub fn bookmark(&self) -> Option<Bookmark> {
        Some(Bookmark {
            position: Duration::try_from_secs_f64(self.position).ok()?,
            playing: self.playing,
            ended: self.ended,
        })
    }

    pub fn control(&mut self, path: &Photo, poster: &Image, view: Size, action: Control) {
        let mut play = self.playing;
        let mut ended = false;
        match (&poster.motion, action) {
            (Motion::Still, _) => return,
            (_, Control::Restore(mark)) => {
                play = mark.playing;
                ended = mark.ended;
                self.position = mark.position.as_secs_f64();
                if !play && self.position == 0. && !ended {
                    return;
                }
            }
            (_, Control::Toggle) => {
                if play {
                    self.stop();
                    return;
                }
                if self.ended {
                    self.position = 0.;
                }
                play = true;
            }
            (Motion::Video(_), Control::Loop) => {
                self.looping = !self.looping;
                // Changing repeat during playback or pause leaves the clock alone.
                if !self.looping || !self.ended {
                    return;
                }
                self.position = 0.;
                play = true;
            }
            (Motion::Video(info), Control::Seek(at)) if info.duration > 0. => {
                self.position = at.clamp(0., (info.duration - 1. / info.fps - 0.000_001).max(0.));
            }
            (Motion::Video(info), Control::Mute) if info.audio => {
                self.muted = !self.muted;
                // Keep the audio clock running while changing volume.
                if let Some(mute) = &self.live_mute {
                    mute.store(self.muted, Ordering::Relaxed);
                    return;
                }
                if !play {
                    return;
                }
            }
            _ => return,
        }
        self.id += 1;
        self.playing = play;
        self.ended = ended;
        let (tx, rx) = mpsc::sync_channel(1);
        self.rx = Some(rx);
        self.live_mute =
            (play && !self.muted && matches!(&poster.motion, Motion::Video(info) if info.audio))
                .then(|| Arc::new(AtomicBool::new(false)));
        self.jobs.put(
            self.id,
            Some(Request {
                id: self.id,
                path: path.clone(),
                poster: poster.clone(),
                view,
                at: self.position,
                play,
                mute: self.live_mute.clone(),
                tx,
            }),
        );
    }

    pub fn poll(&mut self, frame: &mut Option<Raster>, message: &mut Option<String>) -> bool {
        let Some(rx) = &self.rx else { return false };
        let mut changed = false;
        while let Ok(output) = rx.try_recv() {
            changed = true;
            match output {
                Output::Frame(raster, at) => {
                    *frame = Some(raster);
                    self.position = at;
                }
                Output::End => {
                    self.live_mute = None;
                    self.playing = false;
                    self.ended = true;
                }
                Output::Error(e) => {
                    self.live_mute = None;
                    self.playing = false;
                    *message = Some(e);
                }
                Output::Silent(reason) => {
                    self.live_mute = None;
                    self.muted = true;
                    *message = Some(reason);
                }
            }
        }
        changed
    }
}

impl Drop for Player {
    fn drop(&mut self) {
        self.rx = None;
        self.jobs.close();
        if let Some(handle) = self.thread.take() {
            let _ = handle.join();
        }
    }
}

struct Session<'a> {
    jobs: &'a Slot<Request>,
    wake: &'a EventFd,
    job: &'a Request,
    trace: Trace,
}

impl Session<'_> {
    fn live(&self) -> bool {
        self.jobs.live(self.job.id)
    }
    fn send(&self, out: Output) -> bool {
        if !self.live() || self.job.tx.send(out).is_err() {
            return false;
        }
        self.wake.signal();
        true
    }
    fn wait(&self, due: Instant) -> bool {
        let delay = due.saturating_duration_since(Instant::now());
        if !delay.is_zero() {
            let guard = self.jobs.pending.lock().unwrap();
            let _ = self
                .jobs
                .wake
                .wait_timeout_while(guard, delay, |_| self.live())
                .unwrap();
        }
        self.live()
    }

    fn gif(&self, data: &[u8]) -> Result<(), String> {
        let target = self.job.view.fit(self.job.poster.original).size();
        let mut skip = (self.job.at * 1000.).round() as u64;
        let mut due = Instant::now();
        while self.live() {
            let mut pos = 0u64;
            rf_image::gif::visit_frames(data, |img, ms| {
                if !self.live() {
                    return false;
                }
                let at = pos;
                pos += u64::from(ms);
                if at < skip {
                    return true;
                }
                let raster = if target == self.job.poster.original {
                    Raster::from_rgba(img)
                } else {
                    Raster::from_rgba(&rf_image::resize(img, target.w, target.h))
                };
                if !self.wait(due)
                    || !self.send(Output::Frame(raster, at as f64 / 1000.))
                    || !self.job.play
                {
                    return false;
                }
                due = due.max(Instant::now()) + Duration::from_millis(ms.into());
                true
            })
            .map_err(|e| e.to_string())?;
            if !self.job.play {
                break;
            }
            skip = 0;
        }
        Ok(())
    }

    fn video(&self, info: video::Info) -> Result<(), String> {
        let job = self.job;
        let file = media::open(&job.path)?;
        let meta = file.metadata().map_err(|e| e.to_string())?;
        if (meta.dev(), meta.ino()) != job.poster.identity {
            return Err("Video changed · press R to reload".into());
        }
        if let Some(mute) = &job.mute {
            let mut sent = false;
            let result = mpv::Playback::start(&file, info, job.view, job.at, self.trace).and_then(
                |mut playback| loop {
                    match playback.next(mute, || !self.live())? {
                        mpv::Update::Frame(frame, at) => {
                            if !self.send(Output::Frame(frame, at)) {
                                return Ok(());
                            }
                            sent = true;
                        }
                        mpv::Update::Silent => {
                            self.send(Output::Silent("Audio device unavailable".into()));
                        }
                        mpv::Update::End if sent => return Ok(()),
                        mpv::Update::End => return Err("No video frames from libmpv".into()),
                    }
                },
            );
            match result {
                Err(reason) if self.live() && !sent => {
                    self.trace
                        .event(format_args!("event=video_fallback reason={reason:?}"));
                    self.send(Output::Silent(format!("Playing silently · {reason}")));
                }
                other => return other,
            }
        }

        // No audio clock exists for silent playback or a single paused seek.
        let mut decoder = video::Decoder::new(&file, info, Some(job.view), job.at, !job.play)?;
        let mut start = Instant::now();
        let mut index = 0u64;
        let mut last = start;
        while decoder.next(&|| !self.live())? {
            if index == 0 {
                start = Instant::now();
            }
            let elapsed = index as f64 / info.fps;
            let due = start + Duration::from_secs_f64(elapsed);
            index += 1;
            // Catch up after a slow decode or a compositor stall.
            if due.elapsed() > Duration::from_secs_f64(1. / info.fps)
                && last.elapsed() < Duration::from_millis(100)
            {
                continue;
            }
            let frame = Raster::from_rgba(&decoder.image);
            if !self.wait(due) || !self.send(Output::Frame(frame, job.at + elapsed)) || !job.play {
                return Ok(());
            }
            last = Instant::now();
        }
        if index == 0 {
            return Err("Cannot decode video at this position".into());
        }
        self.wait(start + Duration::from_secs_f64(index as f64 / info.fps));
        Ok(())
    }
}
