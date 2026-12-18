//! One libmpv core owns both tracks and releases frames on its audio clock.
//! Only the playback worker enters this module. Callbacks just wake that worker.
use super::{FORMATS, Info};
use crate::{geometry::Size, pixels::Raster, sys, trace::Trace};
use std::{
    ffi::{CStr, CString, c_char, c_int, c_void},
    fs::File,
    os::fd::AsRawFd,
    ptr,
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};

type Handle = *mut c_void;
type Text = *const c_char;
type Wake = Option<unsafe extern "C" fn(Handle)>;

// The small subset of the libmpv.so.2 ABI used here (mpv/client.h, mpv/render.h).
#[repr(C)]
struct Param {
    kind: c_int,
    data: Handle,
}
const END: Param = Param {
    kind: 0,
    data: ptr::null_mut(),
};
#[repr(C)]
struct Event {
    id: c_int,
    error: c_int,
    tag: u64,
    data: Handle,
}
#[repr(C)]
struct Property {
    name: Text,
    format: c_int,
    data: Handle,
}
#[repr(C)]
#[derive(Default)]
struct FrameInfo {
    flags: u64,
    target_time: i64,
}

const API_TYPE: c_int = 1;
const NEXT_FRAME_INFO: c_int = 11;
const SW_SIZE: c_int = 17;
const SW_FORMAT: c_int = 18;
const SW_STRIDE: c_int = 19;
const SW_POINTER: c_int = 20;

const EVENT_NONE: c_int = 0;
const SHUTDOWN: c_int = 1;
const SET_PROPERTY_REPLY: c_int = 4;
const COMMAND_REPLY: c_int = 5;
const END_FILE: c_int = 7;
const PROPERTY_CHANGE: c_int = 22;

const STRING: c_int = 1;
const FLAG: c_int = 3;
const DOUBLE: c_int = 5;
const POSITION: u64 = 1;
const AUDIO_OUTPUT: u64 = 2;
const AV_SYNC: u64 = 3;
const HW_DECODER: u64 = 4;

// Keep images and posters independent of libmpv. The library stays loaded for
// the process lifetime, so pointers cached by OnceLock never outlive the code.
macro_rules! api {
    ($($name:ident: fn($($arg:ty),*) $(-> $ret:ty)?;)+) => {
        struct Api {
            $($name: unsafe extern "C" fn($($arg),*) $(-> $ret)?,)+
        }
        impl Api {
            fn load() -> Option<Self> {
                unsafe extern "C" {
                    fn dlopen(name: Text, flags: c_int) -> Handle;
                    fn dlsym(lib: Handle, name: Text) -> Handle;
                }
                // SAFETY: Linux RTLD_NOW, NUL-terminated symbol names, and
                // signatures matching the specified major version's headers.
                unsafe {
                    let lib = dlopen(c"libmpv.so.2".as_ptr(), 2);
                    if lib.is_null() { return None; }
                    Some(Self {
                        $($name: {
                            let addr = dlsym(lib, concat!("mpv_", stringify!($name), "\0").as_ptr().cast());
                            if addr.is_null() { return None; }
                            std::mem::transmute::<Handle, unsafe extern "C" fn($($arg),*) $(-> $ret)?>(addr)
                        },)+
                    })
                }
            }
        }
    };
}
api! {
    create: fn() -> Handle;
    initialize: fn(Handle) -> c_int;
    terminate_destroy: fn(Handle);
    set_option_string: fn(Handle, Text, Text) -> c_int;
    set_property_async: fn(Handle, u64, Text, c_int, Handle) -> c_int;
    command_async: fn(Handle, u64, *const Text) -> c_int;
    observe_property: fn(Handle, u64, Text, c_int) -> c_int;
    wait_event: fn(Handle, f64) -> *const Event;
    set_wakeup_callback: fn(Handle, Wake, Handle);
    render_context_create: fn(*mut Handle, Handle, *mut Param) -> c_int;
    render_context_free: fn(Handle);
    render_context_set_update_callback: fn(Handle, Wake, Handle);
    render_context_update: fn(Handle) -> u64;
    render_context_get_info: fn(Handle, Param) -> c_int;
    render_context_render: fn(Handle, *mut Param) -> c_int;
}
static API: OnceLock<Option<Api>> = OnceLock::new();

unsafe extern "C" fn notify(data: Handle) {
    // SAFETY: Playback owns the stable allocation until both callback sources
    // have been unregistered and their threads have shut down.
    unsafe { &*data.cast::<sys::EventFd>() }.signal();
}

pub enum Update {
    Frame(Raster, f64),
    Silent,
    End,
}

pub struct Playback<'a> {
    api: &'static Api,
    handle: Handle,
    render: Handle,
    wake: Arc<sys::EventFd>,
    muted: bool,
    _file: &'a File,
    size: Size,
    position: f64,
    trace: Trace,
}

impl Drop for Playback<'_> {
    fn drop(&mut self) {
        // SAFETY: This worker exclusively owns both handles. Release the
        // renderer before the core, including on partially initialized paths.
        unsafe {
            if !self.render.is_null() {
                (self.api.render_context_set_update_callback)(self.render, None, ptr::null_mut());
                (self.api.render_context_free)(self.render);
            }
            (self.api.set_wakeup_callback)(self.handle, None, ptr::null_mut());
            (self.api.terminate_destroy)(self.handle);
        }
    }
}

impl<'a> Playback<'a> {
    pub fn start(
        file: &'a File,
        info: Info,
        view: Size,
        at: f64,
        trace: Trace,
    ) -> Result<Self, String> {
        let api = API
            .get_or_init(Api::load)
            .as_ref()
            .ok_or("Sound requires libmpv.so.2")?;
        let wake = Arc::new(sys::EventFd::new().map_err(|e| e.to_string())?);
        // SAFETY: The new core belongs to this worker until Drop.
        let handle = unsafe { (api.create)() };
        if handle.is_null() {
            return Err("Cannot create libmpv player".into());
        }
        let mut player = Self {
            api,
            handle,
            render: ptr::null_mut(),
            wake,
            muted: false,
            _file: file,
            size: info.output_size(Some(view)),
            position: at,
            trace,
        };

        // Use the same validated descriptor, container list and stream as the
        // poster. Never load the user's mpv scripts, adjacent files or URLs.
        for (key, value) in [
            (c"vo", "libmpv"),
            (c"video-sync", "audio"),
            (c"hwdec", "auto-copy"),
            (c"config", "no"),
            (c"load-scripts", "no"),
            (c"ytdl", "no"),
            (c"autoload-files", "no"),
            (c"access-references", "no"),
            (c"demuxer", "lavf"),
            (
                c"demuxer-lavf-o",
                &format!("protocol_whitelist=file,format_whitelist=[{FORMATS}]"),
            ),
            (c"vid", &info.video_track.to_string()),
            (c"sid", "no"),
            (c"osd-level", "0"),
            (c"osc", "no"),
            (c"keepaspect", "no"),
            (c"audio-fallback-to-null", "yes"),
            // A test must never open a real audio device.
            #[cfg(test)]
            (c"ao", "null"),
            (c"start", &format!("{at:.6}")),
        ] {
            let value = CString::new(value).unwrap();
            // SAFETY: Both strings live through the synchronous option call.
            if unsafe { (api.set_option_string)(handle, key.as_ptr(), value.as_ptr()) } < 0 {
                return Err(format!("libmpv rejected {}", key.to_string_lossy()));
            }
        }
        let mut params = [
            Param {
                kind: API_TYPE,
                data: c"sw".as_ptr().cast_mut().cast(),
            },
            END,
        ];
        let ctx = Arc::as_ptr(&player.wake).cast_mut().cast();
        let path = CString::new(format!("/proc/self/fd/{}", file.as_raw_fd())).unwrap();
        let args = [c"loadfile".as_ptr(), path.as_ptr(), ptr::null()];
        // SAFETY: All parameter arrays are terminated. libmpv copies the
        // command and option values. Only the wake pointer is retained.
        unsafe {
            if (api.initialize)(handle) < 0 {
                return Err("Cannot initialize libmpv".into());
            }
            let mut render = ptr::null_mut();
            if (api.render_context_create)(&mut render, handle, params.as_mut_ptr()) < 0 {
                return Err("Cannot create libmpv software renderer".into());
            }
            player.render = render;
            (api.render_context_set_update_callback)(player.render, Some(notify), ctx);
            (api.set_wakeup_callback)(handle, Some(notify), ctx);
            if (api.observe_property)(handle, POSITION, c"time-pos".as_ptr(), DOUBLE) < 0 {
                return Err("Cannot track video position".into());
            }
            (api.observe_property)(handle, AUDIO_OUTPUT, c"current-ao".as_ptr(), STRING);
            if trace.enabled {
                (api.observe_property)(handle, AV_SYNC, c"avsync".as_ptr(), DOUBLE);
                (api.observe_property)(handle, HW_DECODER, c"hwdec-current".as_ptr(), STRING);
            }
            if (api.command_async)(handle, 0, args.as_ptr()) < 0 {
                return Err("Cannot load video with libmpv".into());
            }
        }
        Ok(player)
    }

    // Never make synchronous core requests on the render thread. In
    // particular time-pos is only for the controls, never for scheduling.
    fn events(&mut self) -> Result<Option<Update>, String> {
        loop {
            // SAFETY: mpv_wait_event returns a non-null event borrowed until
            // the next call. The event ID and property format identify data.
            unsafe {
                let event = &*(self.api.wait_event)(self.handle, 0.);
                match event.id {
                    EVENT_NONE => return Ok(None),
                    SHUTDOWN => return Err("libmpv shut down".into()),
                    SET_PROPERTY_REPLY if event.error < 0 => {
                        return Err("Cannot change video sound".into());
                    }
                    COMMAND_REPLY if event.error < 0 => {
                        return Err("Cannot open video with libmpv".into());
                    }
                    END_FILE => {
                        // First field of mpv_event_end_file is the reason (0 = EOF).
                        if *event.data.cast::<c_int>() == 0 {
                            return Ok(Some(Update::End));
                        }
                        return Err("Video playback failed".into());
                    }
                    PROPERTY_CHANGE => {
                        let p = &*event.data.cast::<Property>();
                        match (event.tag, p.format) {
                            (POSITION, DOUBLE) => {
                                let pos = *p.data.cast::<f64>();
                                if pos.is_finite() {
                                    self.position = pos.max(0.);
                                }
                            }
                            (AV_SYNC, DOUBLE) => {
                                let ms = *p.data.cast::<f64>() * 1000.;
                                self.trace
                                    .event(format_args!("event=avsync error_ms={ms:.3}"));
                            }
                            (AUDIO_OUTPUT | HW_DECODER, STRING) => {
                                let value = CStr::from_ptr(*p.data.cast::<Text>());
                                let key = CStr::from_ptr(p.name);
                                self.trace.event(format_args!(
                                    "event=mpv {}={}",
                                    key.to_string_lossy(),
                                    value.to_string_lossy()
                                ));
                                if event.tag == AUDIO_OUTPUT && value == c"null" {
                                    return Ok(Some(Update::Silent));
                                }
                            }
                            _ => {}
                        }
                    }
                    _ => {}
                }
            }
        }
    }

    pub fn next(&mut self, mute: &AtomicBool, stale: impl Fn() -> bool) -> Result<Update, String> {
        let start = Instant::now();
        while !stale() {
            self.wake.drain();
            let muted = mute.load(Ordering::Relaxed);
            if self.muted != muted {
                let mut flag = c_int::from(muted);
                // SAFETY: mpv copies the flag before the async request returns.
                if unsafe {
                    (self.api.set_property_async)(
                        self.handle,
                        0,
                        c"mute".as_ptr(),
                        FLAG,
                        ptr::from_mut(&mut flag).cast(),
                    )
                } < 0
                {
                    return Err("Cannot change video sound".into());
                }
                self.muted = muted;
                self.trace.event(format_args!("event=mpv muted={muted}"));
            }
            if let Some(update) = self.events()? {
                return Ok(update);
            }
            // SAFETY: Only the owning worker calls render functions.
            if unsafe { (self.api.render_context_update)(self.render) } & 1 != 0
                && let Some(frame) = self.draw()?
            {
                return Ok(Update::Frame(frame, self.position));
            }
            if start.elapsed() > Duration::from_secs(12) {
                return Err("Video decoder timed out".into());
            }
            let mut fd = [sys::pollfd {
                fd: self.wake.raw(),
                events: sys::POLLIN,
                revents: 0,
            }];
            sys::poll_fds(&mut fd, 40).map_err(|e| e.to_string())?;
        }
        Err(super::CANCELLED.into())
    }

    fn draw(&self) -> Result<Option<Raster>, String> {
        let mut next = FrameInfo::default();
        let info = Param {
            kind: NEXT_FRAME_INFO,
            data: ptr::from_mut(&mut next).cast(),
        };
        // SAFETY: MPV_RENDER_PARAM_NEXT_FRAME_INFO writes exactly FrameInfo.
        if unsafe { (self.api.render_context_get_info)(self.render, info) } < 0 {
            return Err("Cannot read video frame timing".into());
        }
        if next.flags & 1 == 0 {
            return Ok(None);
        }
        let mut frame = Raster::new(self.size, 0);
        let mut size = [self.size.w as c_int, self.size.h as c_int];
        let mut stride = self.size.w as usize * 4;
        let format = if cfg!(target_endian = "little") {
            c"bgr0"
        } else {
            c"0rgb"
        };
        let mut params = [
            Param {
                kind: SW_SIZE,
                data: size.as_mut_ptr().cast(),
            },
            Param {
                kind: SW_FORMAT,
                data: format.as_ptr().cast_mut().cast(),
            },
            Param {
                kind: SW_STRIDE,
                data: ptr::from_mut(&mut stride).cast(),
            },
            Param {
                kind: SW_POINTER,
                data: frame.data.as_mut_ptr().cast(),
            },
            END,
        ];
        // SAFETY: Raster is a 4-byte-aligned stride*height writable buffer.
        // Keep block-for-target-time enabled: render returns on the audio
        // deadline, including the audio output's own buffering and latency.
        if unsafe { (self.api.render_context_render)(self.render, params.as_mut_ptr()) } < 0 {
            return Err("Cannot render video frame".into());
        }
        for p in &mut frame.data {
            *p |= 0xff00_0000;
        }
        self.trace
            .event(format_args!("event=video position={:.6}", self.position));
        Ok(Some(frame))
    }
}
