//! Locket's single xdg_toplevel with wl_shm buffers. Derived from RubyFile.
//! Bind only the receiving side of file drops. No clipboard or external dialogs.
pub mod keys;
pub mod wire;

use crate::sys;
use keys::{Keymap, ModMasks, Mods, RawMods};
use std::collections::{HashMap, VecDeque};
use std::io;
use std::os::fd::{OwnedFd, RawFd};
use std::time::{Duration, Instant};
use wire::{Args, Connection, Message, RawEvent};

// Linux input button codes.
pub const BTN_LEFT: u32 = 0x110;
pub const BTN_RIGHT: u32 = 0x111;
pub const BTN_MIDDLE: u32 = 0x112;
pub const BTN_SIDE: u32 = 0x113;
pub const BTN_BACK: u32 = 0x116;

pub const DND_COPY: u32 = 1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CursorShape {
    Default = 1,
    Pointer = 4,
    ZoomIn = 33,
    Hidden = 0,
    EResize = 18,
    NResize = 19,
    NeResize = 20,
    NwResize = 21,
    SResize = 22,
    SeResize = 23,
    SwResize = 24,
    WResize = 25,
}

#[derive(Debug)]
pub enum Event {
    /// Size, scale or window state changed; re-layout and redraw.
    Configure,
    Close,
    /// The compositor is ready for another frame.
    Frame,
    Presentation {
        id: u64,
        nanos: Option<u64>,
    },
    PointerEnter {
        x: f32,
        y: f32,
    },
    PointerLeave,
    PointerMotion {
        x: f32,
        y: f32,
    },
    Button {
        button: u32,
        pressed: bool,
    },
    /// Scroll deltas in logical pixels. `wheel` is true for notched wheels,
    /// which the UI animates; touchpad scrolling is applied directly.
    Scroll {
        dx: f32,
        dy: f32,
        wheel: bool,
    },
    Key {
        sym: u32,
        text: Option<String>,
        pressed: bool,
        repeat: bool,
    },
    Focus(bool),
    DragEnter,
    DragLeave,
    /// The user dropped onto us. Keep this offer until the transfer finishes.
    Drop {
        offer: u32,
    },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    Registry,
    SyncCallback(u32),
    FrameCallback,
    Compositor,
    Shm,
    Buffer,
    Surface,
    WmBase,
    XdgSurface,
    Toplevel,
    DecorationMgr,
    Decoration,
    Seat,
    Pointer,
    Keyboard,
    Output,
    DataDeviceMgr,
    DataDevice,
    DataOffer,
    Presentation,
    Feedback(u64),
    CursorShapeMgr,
    CursorShapeDevice,
    FracScaleMgr,
    FracScale,
    Viewporter,
    Viewport,
    IconMgr,
    Other,
}

struct ShmBuffer {
    id: u32,
    width: u32,
    height: u32,
    map: sys::Mmap,
    busy: bool,
    stale: bool,
    _fd: OwnedFd,
}

#[derive(Default)]
struct OfferInfo {
    mimes: Vec<String>,
}

#[derive(Default)]
struct OutputInfo {
    scale: i32,
}

#[derive(Default)]
pub struct WindowOpts {
    pub fullscreen: bool,
    pub trace: bool,
}
pub struct Wayland {
    conn: Connection,
    next_id: u32,
    free_ids: Vec<u32>,
    objects: HashMap<u32, Kind>,
    globals: Vec<(u32, String, u32)>,
    sync_done: Vec<u32>,
    sync_counter: u32,

    compositor: u32,
    compositor_version: u32,
    shm: u32,
    wm_base: u32,
    seat: u32,
    decoration_mgr: u32,
    cursor_shape_mgr: u32,
    frac_scale_mgr: u32,
    viewporter: u32,
    data_device_mgr: u32,
    icon_mgr: u32,
    presentation: u32,
    monotonic: bool,
    trace: bool,
    surface: u32,
    xdg_surface: u32,
    toplevel: u32,
    decoration: u32,
    frac_scale: u32,
    viewport: u32,

    pointer: u32,
    pointer_version: u32,
    keyboard: u32,
    cursor_device: u32,
    data_device: u32,

    // Window state.
    configured: bool,
    pending_size: (i32, i32),
    pending_states: Vec<u32>,
    width: u32,
    height: u32,
    pub maximized: bool,
    pub activated: bool,
    pub fullscreen: bool,
    pub tiled: bool,
    /// The compositor wants us to draw our own decorations.
    pub csd: bool,
    frame_pending: bool,
    int_scale: i32,
    frac_scale120: u32,
    applied_buffer_scale: i32,
    applied_dest: (u32, u32),
    outputs: HashMap<u32, OutputInfo>,
    entered_outputs: Vec<u32>,
    buffers: Vec<ShmBuffer>,

    // Input state.
    pointer_serial: u32,
    pub last_serial: u32,
    cursor: Option<CursorShape>,
    pending_scroll: (f32, f32),
    pending_scroll_v120: (i32, i32),
    pending_scroll_discrete: bool,
    pending_scroll_source: Option<u32>,
    keymap: Keymap,
    masks: ModMasks,
    raw_mods: RawMods,
    pub mods: Mods,
    repeat_rate: i32,
    repeat_delay: i32,
    repeat: Option<(u32, Instant)>,

    // Incoming file drops.
    offers: HashMap<u32, OfferInfo>,
    dnd_offer: u32,
    dnd_serial: u32,
    dnd_dropped: bool,
    pub events: VecDeque<Event>,
}

impl Wayland {
    pub fn connect(
        title: &str,
        app_id: &str,
        size: (u32, u32),
        opts: &WindowOpts,
    ) -> io::Result<Wayland> {
        let mut wl = Self::new(Connection::connect()?, size, opts);

        let registry = wl.alloc(Kind::Registry);
        wl.conn.send(Message::new(1, 1).new_id(registry));
        wl.roundtrip()?;
        wl.bind_globals(registry)?;
        wl.create_window(title, app_id, opts);
        // Wait for the first configure so the window has a size and scale.
        let deadline = Instant::now() + Duration::from_secs(5);
        while !wl.configured {
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "compositor never configured the window",
                ));
            }
            wl.flush();
            wl.wait_readable(100)?;
            wl.dispatch()?;
        }
        Ok(wl)
    }

    fn new(conn: Connection, size: (u32, u32), opts: &WindowOpts) -> Wayland {
        Wayland {
            conn,
            next_id: 2,
            free_ids: Vec::new(),
            objects: HashMap::new(),
            globals: Vec::new(),
            sync_done: Vec::new(),
            sync_counter: 0,
            compositor: 0,
            compositor_version: 0,
            shm: 0,
            wm_base: 0,
            seat: 0,
            decoration_mgr: 0,
            cursor_shape_mgr: 0,
            frac_scale_mgr: 0,
            viewporter: 0,
            data_device_mgr: 0,
            icon_mgr: 0,
            presentation: 0,
            monotonic: false,
            trace: opts.trace,
            surface: 0,
            xdg_surface: 0,
            toplevel: 0,
            decoration: 0,
            frac_scale: 0,
            viewport: 0,
            pointer: 0,
            pointer_version: 0,
            keyboard: 0,
            cursor_device: 0,
            data_device: 0,
            configured: false,
            pending_size: (0, 0),
            pending_states: Vec::new(),
            width: size.0.max(288),
            height: size.1.max(210),
            maximized: false,
            activated: false,
            fullscreen: false,
            tiled: false,
            csd: true,
            frame_pending: false,
            int_scale: 1,
            frac_scale120: 0,
            applied_buffer_scale: 1,
            applied_dest: (0, 0),
            outputs: HashMap::new(),
            entered_outputs: Vec::new(),
            buffers: Vec::new(),
            pointer_serial: 0,
            last_serial: 0,
            cursor: None,
            pending_scroll: (0.0, 0.0),
            pending_scroll_v120: (0, 0),
            pending_scroll_discrete: false,
            pending_scroll_source: None,
            keymap: Keymap::FallbackUs,
            masks: ModMasks::default(),
            raw_mods: RawMods::default(),
            mods: Mods::default(),
            repeat_rate: 25,
            repeat_delay: 600,
            repeat: None,
            offers: HashMap::new(),
            dnd_offer: 0,
            dnd_serial: 0,
            dnd_dropped: false,
            events: VecDeque::new(),
        }
    }

    fn alloc(&mut self, kind: Kind) -> u32 {
        let id = self.free_ids.pop().unwrap_or_else(|| {
            let id = self.next_id;
            self.next_id += 1;
            id
        });
        self.objects.insert(id, kind);
        id
    }

    fn send(&mut self, m: Message) {
        self.conn.send(m);
    }

    pub fn fd(&self) -> RawFd {
        self.conn.raw_fd()
    }

    pub fn flush(&mut self) {
        if let Err(e) = self.conn.flush() {
            eprintln!("locket: wayland flush failed: {e}");
        }
    }

    fn wait_readable(&self, timeout_ms: i32) -> io::Result<()> {
        let mut fds = [sys::pollfd {
            fd: self.conn.raw_fd(),
            events: sys::POLLIN,
            revents: 0,
        }];
        sys::poll_fds(&mut fds, timeout_ms)?;
        Ok(())
    }

    /// Sends wl_display.sync and dispatches until the server answers.
    fn roundtrip(&mut self) -> io::Result<()> {
        self.sync_counter += 1;
        let token = self.sync_counter;
        let cb = self.alloc(Kind::SyncCallback(token));
        self.send(Message::new(1, 0).new_id(cb));
        let deadline = Instant::now() + Duration::from_secs(5);
        while !self.sync_done.contains(&token) {
            if Instant::now() > deadline {
                return Err(io::Error::new(
                    io::ErrorKind::TimedOut,
                    "wayland roundtrip timed out",
                ));
            }
            self.flush();
            self.wait_readable(100)?;
            self.dispatch()?;
        }
        self.sync_done.retain(|&t| t != token);
        Ok(())
    }

    fn bind(&mut self, registry: u32, name: u32, iface: &str, version: u32, kind: Kind) -> u32 {
        let id = self.alloc(kind);
        self.send(
            Message::new(registry, 0)
                .uint(name)
                .string(iface)
                .uint(version)
                .new_id(id),
        );
        id
    }

    fn bind_globals(&mut self, registry: u32) -> io::Result<()> {
        let globals = self.globals.clone();
        if std::env::var_os("LOCKET_DEBUG_WAYLAND").is_some() {
            for (name, iface, version) in &globals {
                eprintln!("global {name}: {iface} v{version}");
            }
        }
        for (name, iface, version) in &globals {
            let (name, v) = (*name, *version);
            match iface.as_str() {
                "wl_compositor" => {
                    self.compositor_version = v.min(6);
                    self.compositor = self.bind(registry, name, iface, v.min(6), Kind::Compositor);
                }
                "wl_shm" => self.shm = self.bind(registry, name, iface, 1, Kind::Shm),
                "xdg_wm_base" => {
                    self.wm_base = self.bind(registry, name, iface, v.min(6), Kind::WmBase)
                }
                "wl_seat" if self.seat == 0 => {
                    self.pointer_version = v.min(8);
                    self.seat = self.bind(registry, name, iface, v.min(8), Kind::Seat);
                }
                "zxdg_decoration_manager_v1" => {
                    self.decoration_mgr = self.bind(registry, name, iface, 1, Kind::DecorationMgr)
                }
                "wp_cursor_shape_manager_v1" => {
                    self.cursor_shape_mgr =
                        self.bind(registry, name, iface, 1, Kind::CursorShapeMgr)
                }
                "wp_fractional_scale_manager_v1" => {
                    self.frac_scale_mgr = self.bind(registry, name, iface, 1, Kind::FracScaleMgr)
                }
                "wp_viewporter" => {
                    self.viewporter = self.bind(registry, name, iface, 1, Kind::Viewporter)
                }
                "xdg_toplevel_icon_manager_v1" => {
                    self.icon_mgr = self.bind(registry, name, iface, 1, Kind::IconMgr)
                }
                "wp_presentation" if self.trace => {
                    self.presentation = self.bind(registry, name, iface, 1, Kind::Presentation);
                }
                "wl_data_device_manager" if v >= 3 => {
                    self.data_device_mgr =
                        self.bind(registry, name, iface, v.min(3), Kind::DataDeviceMgr)
                }
                "wl_output" => {
                    let id = self.bind(registry, name, iface, v.min(2), Kind::Output);
                    self.outputs.insert(id, OutputInfo { scale: 1 });
                }
                _ => {}
            }
        }
        if self.compositor == 0 || self.shm == 0 || self.wm_base == 0 {
            return Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "compositor lacks wl_compositor, wl_shm or xdg_wm_base",
            ));
        }
        if self.data_device_mgr != 0 && self.seat != 0 {
            self.data_device = self.alloc(Kind::DataDevice);
            let (mgr, dd, seat) = (self.data_device_mgr, self.data_device, self.seat);
            self.send(Message::new(mgr, 1).new_id(dd).object(seat));
        }
        Ok(())
    }

    fn create_window(&mut self, title: &str, app_id: &str, opts: &WindowOpts) {
        self.surface = self.alloc(Kind::Surface);
        self.send(Message::new(self.compositor, 0).new_id(self.surface));
        if self.frac_scale_mgr != 0 && self.viewporter != 0 {
            self.frac_scale = self.alloc(Kind::FracScale);
            self.send(
                Message::new(self.frac_scale_mgr, 1)
                    .new_id(self.frac_scale)
                    .object(self.surface),
            );
            self.viewport = self.alloc(Kind::Viewport);
            self.send(
                Message::new(self.viewporter, 1)
                    .new_id(self.viewport)
                    .object(self.surface),
            );
        }
        self.xdg_surface = self.alloc(Kind::XdgSurface);
        self.send(
            Message::new(self.wm_base, 2)
                .new_id(self.xdg_surface)
                .object(self.surface),
        );
        self.toplevel = self.alloc(Kind::Toplevel);
        self.send(Message::new(self.xdg_surface, 1).new_id(self.toplevel));
        self.send(Message::new(self.toplevel, 2).string(title));
        self.send(Message::new(self.toplevel, 3).string(app_id));
        self.send(Message::new(self.toplevel, 8).int(288).int(210));
        if self.decoration_mgr != 0 {
            self.decoration = self.alloc(Kind::Decoration);
            self.send(
                Message::new(self.decoration_mgr, 1)
                    .new_id(self.decoration)
                    .object(self.toplevel),
            );
            // Ask for server-side decorations: the compositor's own theme.
            self.send(Message::new(self.decoration, 1).uint(2));
        }
        if opts.fullscreen {
            self.set_fullscreen(true);
        }
        self.send(Message::new(self.surface, 6));
    }

    pub fn set_fullscreen(&mut self, yes: bool) {
        let m = if yes {
            Message::new(self.toplevel, 11).object(0)
        } else {
            Message::new(self.toplevel, 12)
        };
        self.send(m);
    }

    pub fn dispatch(&mut self) -> io::Result<()> {
        let connected = self.conn.read()?;
        while let Some(ev) = self.conn.next_event() {
            self.handle(ev)?;
        }
        if !connected {
            return Err(io::Error::new(
                io::ErrorKind::ConnectionAborted,
                "the compositor closed the connection",
            ));
        }
        Ok(())
    }

    fn handle(&mut self, ev: RawEvent) -> io::Result<()> {
        let mut a = Args::new(&ev.args);
        if ev.object == 1 {
            match ev.opcode {
                0 => {
                    let obj = a.uint();
                    let code = a.uint();
                    let msg = a.string();
                    let kind = self.objects.get(&obj).copied();
                    return Err(io::Error::other(format!(
                        "wayland protocol error on {kind:?} #{obj}: code {code}: {msg}"
                    )));
                }
                1 => {
                    let id = a.uint();
                    if self.objects.remove(&id).is_some() && id < 0xff00_0000 {
                        self.free_ids.push(id);
                    }
                }
                _ => {}
            }
            return Ok(());
        }
        let Some(kind) = self.objects.get(&ev.object).copied() else {
            return Ok(());
        };
        match kind {
            Kind::Registry => match ev.opcode {
                0 => {
                    let name = a.uint();
                    let iface = a.string();
                    let version = a.uint();
                    let late = self.compositor != 0;
                    self.globals.push((name, iface.clone(), version));
                    if late && iface == "wl_output" {
                        let id = self.bind(ev.object, name, &iface, version.min(2), Kind::Output);
                        self.outputs.insert(id, OutputInfo { scale: 1 });
                    }
                }
                1 => {
                    let name = a.uint();
                    self.globals.retain(|g| g.0 != name);
                }
                _ => {}
            },
            Kind::SyncCallback(token) => {
                self.sync_done.push(token);
                // The ID is reusable only after wl_display.delete_id arrives.
            }
            Kind::FrameCallback => {
                self.frame_pending = false;
                self.events.push_back(Event::Frame);
            }
            Kind::WmBase => {
                if ev.opcode == 0 {
                    let serial = a.uint();
                    self.send(Message::new(self.wm_base, 3).uint(serial));
                }
            }
            Kind::Toplevel => match ev.opcode {
                0 => {
                    let w = a.int();
                    let h = a.int();
                    let states = a.array();
                    self.pending_size = (w, h);
                    self.pending_states = states
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .map(|c| u32::from_ne_bytes(*c))
                        .collect();
                }
                1 => self.events.push_back(Event::Close),
                _ => {}
            },
            Kind::XdgSurface => {
                if ev.opcode == 0 {
                    let serial = a.uint();
                    let (w, h) = self.pending_size;
                    if w > 0 && h > 0 {
                        self.width = w as u32;
                        self.height = h as u32;
                    }
                    let st = &self.pending_states;
                    self.maximized = st.contains(&1);
                    self.fullscreen = st.contains(&2);
                    self.activated = st.contains(&4);
                    self.tiled = st.iter().any(|s| (5..=8).contains(s));
                    self.send(Message::new(self.xdg_surface, 4).uint(serial));
                    self.configured = true;
                    self.events.push_back(Event::Configure);
                }
            }
            Kind::Decoration => {
                if ev.opcode == 0 {
                    self.csd = a.uint() == 1;
                    self.events.push_back(Event::Configure);
                }
            }
            Kind::Surface => match ev.opcode {
                0 | 1 => {
                    let out = a.uint();
                    if ev.opcode == 0 {
                        self.entered_outputs.push(out);
                    } else {
                        self.entered_outputs.retain(|&o| o != out);
                    }
                    if self.compositor_version < 6 {
                        let s = self
                            .entered_outputs
                            .iter()
                            .filter_map(|o| self.outputs.get(o))
                            .map(|o| o.scale)
                            .max();
                        self.set_int_scale(s.unwrap_or(1));
                    }
                }
                2 => {
                    let s = a.int();
                    self.set_int_scale(s);
                }
                _ => {}
            },
            Kind::FracScale => {
                if ev.opcode == 0 {
                    let s = a.uint();
                    if s != self.frac_scale120 {
                        self.frac_scale120 = s.clamp(30, 960);
                        self.events.push_back(Event::Configure);
                    }
                }
            }
            Kind::Output => {
                if ev.opcode == 3 {
                    let s = a.int();
                    if let Some(o) = self.outputs.get_mut(&ev.object) {
                        o.scale = s.max(1);
                    }
                }
            }
            Kind::Buffer => {
                if ev.opcode == 0
                    && let Some(i) = self.buffers.iter().position(|b| b.id == ev.object)
                {
                    self.buffers[i].busy = false;
                    if self.buffers[i].stale {
                        let b = self.buffers.remove(i);
                        self.send(Message::new(b.id, 0));
                    }
                }
            }
            Kind::Seat => {
                if ev.opcode == 0 {
                    let caps = a.uint();
                    self.on_seat_caps(caps);
                }
            }
            Kind::Pointer => self.on_pointer(ev.opcode, &mut a),
            Kind::Keyboard => self.on_keyboard(ev.opcode, &mut a),
            Kind::DataDevice => self.on_data_device(ev.opcode, &mut a),
            Kind::DataOffer => {
                let info = self.offers.entry(ev.object).or_default();
                if ev.opcode == 0 {
                    let m = a.string();
                    if !info.mimes.contains(&m) {
                        info.mimes.push(m);
                    }
                }
            }
            Kind::Presentation if ev.opcode == 0 => {
                self.monotonic = a.uint() == 1;
            }
            Kind::Feedback(id) if ev.opcode != 0 => {
                let nanos = if ev.opcode == 1 && self.monotonic {
                    let secs = (u64::from(a.uint()) << 32) | u64::from(a.uint());
                    Some(
                        secs.saturating_mul(1_000_000_000)
                            .saturating_add(u64::from(a.uint())),
                    )
                } else {
                    None
                };
                self.events.push_back(Event::Presentation { id, nanos });
            }
            _ => {}
        }
        Ok(())
    }

    fn set_int_scale(&mut self, s: i32) {
        let s = s.clamp(1, 8);
        if s != self.int_scale {
            self.int_scale = s;
            self.events.push_back(Event::Configure);
        }
    }

    fn on_seat_caps(&mut self, caps: u32) {
        if caps & 1 != 0 && self.pointer == 0 {
            self.pointer = self.alloc(Kind::Pointer);
            self.send(Message::new(self.seat, 0).new_id(self.pointer));
            if self.cursor_shape_mgr != 0 {
                self.cursor_device = self.alloc(Kind::CursorShapeDevice);
                self.send(
                    Message::new(self.cursor_shape_mgr, 1)
                        .new_id(self.cursor_device)
                        .object(self.pointer),
                );
            }
        }
        if caps & 2 != 0 && self.keyboard == 0 {
            self.keyboard = self.alloc(Kind::Keyboard);
            self.send(Message::new(self.seat, 1).new_id(self.keyboard));
        }
    }

    fn on_pointer(&mut self, opcode: u16, a: &mut Args) {
        match opcode {
            0 => {
                let serial = a.uint();
                let surface = a.uint();
                let x = a.fixed() as f32;
                let y = a.fixed() as f32;
                if surface != self.surface {
                    return;
                }
                self.pointer_serial = serial;
                // The compositor forgets our cursor on every enter.
                if let Some(shape) = self.cursor.take() {
                    self.set_cursor(shape);
                } else {
                    self.set_cursor(CursorShape::Default);
                }
                self.events.push_back(Event::PointerEnter { x, y });
            }
            1 => self.events.push_back(Event::PointerLeave),
            2 => {
                let _time = a.uint();
                let x = a.fixed() as f32;
                let y = a.fixed() as f32;
                self.events.push_back(Event::PointerMotion { x, y });
            }
            3 => {
                let serial = a.uint();
                let _time = a.uint();
                let button = a.uint();
                let state = a.uint();
                self.last_serial = serial;
                self.events.push_back(Event::Button {
                    button,
                    pressed: state == 1,
                });
            }
            4 => {
                let _time = a.uint();
                let axis = a.uint();
                let v = a.fixed() as f32;
                if axis == 0 {
                    self.pending_scroll.1 += v;
                } else {
                    self.pending_scroll.0 += v;
                }
                if self.pointer_version < 5 {
                    self.flush_scroll();
                }
            }
            5 => self.flush_scroll(),
            6 => self.pending_scroll_source = Some(a.uint()),
            8 => {
                // axis_discrete (pre-v8 wheels)
                let _axis = a.uint();
                let _d = a.int();
                self.pending_scroll_discrete = true;
            }
            9 => {
                let axis = a.uint();
                let v = a.int();
                if axis == 0 {
                    self.pending_scroll_v120.1 += v;
                } else {
                    self.pending_scroll_v120.0 += v;
                }
                self.pending_scroll_discrete = true;
            }
            _ => {}
        }
    }

    fn flush_scroll(&mut self) {
        let (dx, dy) = self.pending_scroll;
        let wheel = self.pending_scroll_discrete || self.pending_scroll_source == Some(0);
        if dx != 0.0 || dy != 0.0 {
            self.events.push_back(Event::Scroll { dx, dy, wheel });
        }
        self.pending_scroll = (0.0, 0.0);
        self.pending_scroll_v120 = (0, 0);
        self.pending_scroll_discrete = false;
        self.pending_scroll_source = None;
    }

    fn on_keyboard(&mut self, opcode: u16, a: &mut Args) {
        match opcode {
            0 => {
                let format = a.uint();
                let fd = self.conn.take_fd();
                let size = a.uint() as usize;
                if format != 1 {
                    return;
                }
                let Some(fd) = fd else { return };
                if let Ok(map) = sys::Mmap::private_ro(&fd, size) {
                    let raw = map.as_slice();
                    let raw = &raw[..raw.iter().position(|&b| b == 0).unwrap_or(raw.len())];
                    let text = String::from_utf8_lossy(raw);
                    self.keymap = Keymap::from_text(&text);
                    self.masks = self.keymap.masks();
                }
            }
            1 => {
                let serial = a.uint();
                self.last_serial = serial;
                self.events.push_back(Event::Focus(true));
            }
            2 => {
                self.repeat = None;
                self.events.push_back(Event::Focus(false));
            }
            3 => {
                let serial = a.uint();
                let _time = a.uint();
                let key = a.uint();
                let state = a.uint();
                self.last_serial = serial;
                let keycode = key + 8;
                let pressed = state == 1;
                let sym = self.keymap.sym(keycode, &self.raw_mods);
                if pressed {
                    let text = self.keymap.text(keycode, &self.raw_mods);
                    self.events.push_back(Event::Key {
                        sym,
                        text,
                        pressed: true,
                        repeat: false,
                    });
                    if self.repeat_rate > 0 && self.keymap.repeats(keycode) {
                        self.repeat = Some((
                            keycode,
                            Instant::now() + Duration::from_millis(self.repeat_delay.max(0) as u64),
                        ));
                    }
                } else {
                    if self.repeat.map(|r| r.0) == Some(keycode) {
                        self.repeat = None;
                    }
                    self.events.push_back(Event::Key {
                        sym,
                        text: None,
                        pressed: false,
                        repeat: false,
                    });
                }
            }
            4 => {
                let _serial = a.uint();
                self.raw_mods = RawMods {
                    depressed: a.uint(),
                    latched: a.uint(),
                    locked: a.uint(),
                    group: a.uint(),
                };
                let eff = self.raw_mods.depressed | self.raw_mods.latched | self.raw_mods.locked;
                let m = self.masks;
                self.mods = Mods {
                    shift: eff & m.shift != 0,
                    ctrl: eff & m.ctrl != 0,
                    alt: eff & m.alt != 0,
                    logo: eff & m.logo != 0,
                    caps: self.raw_mods.locked & m.caps != 0,
                };
            }
            5 => {
                self.repeat_rate = a.int().clamp(0, 160);
                self.repeat_delay = a.int().clamp(1, 5000);
                if self.repeat_rate == 0 {
                    self.repeat = None;
                }
            }
            _ => {}
        }
    }

    fn on_data_device(&mut self, opcode: u16, a: &mut Args) {
        match opcode {
            0 => {
                let id = a.uint();
                self.objects.insert(id, Kind::DataOffer);
                self.offers.insert(id, OfferInfo::default());
            }
            1 => {
                let serial = a.uint();
                let _ = (a.uint(), a.fixed(), a.fixed());
                let offer = a.uint();
                self.dnd_offer = offer;
                self.dnd_serial = serial;
                self.dnd_dropped = false;
                let accept = self
                    .offers
                    .get(&offer)
                    .is_some_and(|o| o.mimes.iter().any(|m| m == "text/uri-list"));
                if accept {
                    self.drag_accept(Some("text/uri-list"), DND_COPY, DND_COPY);
                    self.events.push_back(Event::DragEnter);
                } else {
                    self.drag_accept(None, 0, 0);
                }
            }
            2 => {
                // Compositors commonly send drop and leave together. Keep the
                // offer alive until the queued Drop event has been handled;
                // the receiver must still request the data and finish it.
                if !self.dnd_dropped {
                    self.drop_offer(self.dnd_offer);
                }
                self.dnd_offer = 0;
                self.dnd_dropped = false;
                self.events.push_back(Event::DragLeave);
            }
            4 => {
                self.dnd_dropped = true;
                self.events.push_back(Event::Drop {
                    offer: self.dnd_offer,
                });
            }
            5 => {
                let offer = a.uint();
                self.drop_offer(offer);
            }
            _ => {}
        }
    }

    fn drop_offer(&mut self, offer: u32) {
        if offer != 0 && self.offers.remove(&offer).is_some() {
            self.send(Message::new(offer, 2));
            self.objects.remove(&offer);
        }
    }

    // ----- Public window API -------------------------------------------------

    pub fn scale(&self) -> f32 {
        if self.viewport != 0 && self.frac_scale120 > 0 {
            self.frac_scale120 as f32 / 120.0
        } else {
            self.int_scale as f32
        }
    }

    /// Buffer size in physical pixels.
    pub fn buffer_size(&self) -> (u32, u32) {
        if self.viewport != 0 && self.frac_scale120 > 0 {
            let s = self.frac_scale120 as f64 / 120.0;
            (
                (self.width as f64 * s).round() as u32,
                (self.height as f64 * s).round() as u32,
            )
        } else {
            (
                self.width * self.int_scale as u32,
                self.height * self.int_scale as u32,
            )
        }
    }

    pub fn can_draw(&self) -> bool {
        self.configured
            && !self.frame_pending
            && (self.buffers.len() < 3 || self.buffers.iter().any(|b| !b.busy))
    }

    /// Copies `pixels` (premultiplied ARGB, `buffer_size()`) to a free buffer
    /// and commits it, requesting presentation feedback when tracing.
    pub fn present(
        &mut self,
        pixels: &[u32],
        width: u32,
        height: u32,
        frame_id: u64,
    ) -> io::Result<()> {
        if width == 0
            || height == 0
            || pixels.len() != width as usize * height as usize
            || pixels.len() > (1 << 25)
        {
            return Err(io::Error::other("bad window dimensions"));
        }
        for b in self.buffers.iter_mut() {
            if b.width != width || b.height != height {
                b.stale = true;
            }
        }
        // Destroy idle buffers of an old size right away.
        let mut i = 0;
        while i < self.buffers.len() {
            if self.buffers[i].stale && !self.buffers[i].busy {
                let b = self.buffers.remove(i);
                self.send(Message::new(b.id, 0));
            } else {
                i += 1;
            }
        }
        let idx = match self.buffers.iter().position(|b| !b.busy) {
            Some(i) => i,
            None => {
                let buffer = self.create_buffer(width, height)?;
                self.buffers.push(buffer);
                self.buffers.len() - 1
            }
        };
        let buf = &mut self.buffers[idx];
        buf.map.as_u32_mut()[..pixels.len()].copy_from_slice(&pixels[..(width * height) as usize]);
        buf.busy = true;
        let id = buf.id;

        if self.viewport != 0 && self.frac_scale120 > 0 {
            if self.applied_dest != (self.width, self.height) {
                self.applied_dest = (self.width, self.height);
                self.send(
                    Message::new(self.viewport, 2)
                        .int(self.width as i32)
                        .int(self.height as i32),
                );
            }
            if self.applied_buffer_scale != 1 {
                self.applied_buffer_scale = 1;
                self.send(Message::new(self.surface, 8).int(1));
            }
        } else {
            if self.viewport != 0 && self.applied_dest != (0, 0) {
                self.applied_dest = (0, 0);
                self.send(Message::new(self.viewport, 2).int(-1).int(-1));
            }
            if self.applied_buffer_scale != self.int_scale {
                self.applied_buffer_scale = self.int_scale;
                self.send(Message::new(self.surface, 8).int(self.int_scale));
            }
        }
        self.send(Message::new(self.surface, 1).object(id).int(0).int(0));
        self.send(
            Message::new(self.surface, 2)
                .int(0)
                .int(0)
                .int(i32::MAX)
                .int(i32::MAX),
        );
        if self.presentation != 0 {
            let feedback = self.alloc(Kind::Feedback(frame_id));
            self.send(
                Message::new(self.presentation, 1)
                    .object(self.surface)
                    .new_id(feedback),
            );
        }
        let cb = self.alloc(Kind::FrameCallback);
        self.send(Message::new(self.surface, 3).new_id(cb));
        self.frame_pending = true;
        self.send(Message::new(self.surface, 6));
        self.conn.flush()
    }

    fn create_buffer(&mut self, width: u32, height: u32) -> io::Result<ShmBuffer> {
        let size = width as usize * height as usize * 4;
        let fd = sys::memfd("locket-buffer")?;
        std::fs::File::from(fd.try_clone()?).set_len(size as u64)?;
        let map = sys::Mmap::shared_rw(&fd, size)?;
        let pool = self.alloc(Kind::Other);
        self.send(
            Message::new(self.shm, 0)
                .new_id(pool)
                .fd(fd.try_clone()?)
                .int(size as i32),
        );
        let id = self.alloc(Kind::Buffer);
        self.send(
            Message::new(pool, 0)
                .new_id(id)
                .int(0)
                .int(width as i32)
                .int(height as i32)
                .int(width as i32 * 4)
                .uint(0),
        );
        // The buffer keeps the pool's memory alive.
        self.send(Message::new(pool, 1));
        Ok(ShmBuffer {
            id,
            width,
            height,
            map,
            busy: false,
            stale: false,
            _fd: fd,
        })
    }

    /// Sets the window icon from square premultiplied-ARGB images (if the
    /// compositor supports xdg-toplevel-icon).
    pub fn set_icon(&mut self, images: &[(u32, Vec<u32>)]) {
        if self.icon_mgr == 0 || images.is_empty() {
            return;
        }
        let mut bufs = Vec::new();
        for (size, px) in images {
            let Ok(mut b) = self.create_buffer(*size, *size) else {
                continue;
            };
            let n = (*size * *size) as usize;
            if px.len() < n {
                continue;
            }
            b.map.as_u32_mut()[..n].copy_from_slice(&px[..n]);
            bufs.push(b);
        }
        let icon = self.alloc(Kind::Other);
        self.send(Message::new(self.icon_mgr, 1).new_id(icon));
        for b in &bufs {
            self.send(Message::new(icon, 2).object(b.id).int(1));
        }
        self.send(
            Message::new(self.icon_mgr, 2)
                .object(self.toplevel)
                .object(icon),
        );
        // The toplevel keeps the icon; the icon object and buffers can go.
        self.send(Message::new(icon, 0));
        for b in bufs {
            self.send(Message::new(b.id, 0));
        }
        self.flush();
    }

    pub fn set_title(&mut self, title: &str) {
        self.send(Message::new(self.toplevel, 2).string(title));
    }

    pub fn set_cursor(&mut self, shape: CursorShape) {
        if self.cursor == Some(shape) || self.cursor_device == 0 || self.pointer_serial == 0 {
            self.cursor = Some(shape);
            return;
        }
        self.cursor = Some(shape);
        if shape == CursorShape::Hidden {
            self.send(
                Message::new(self.pointer, 0)
                    .uint(self.pointer_serial)
                    .object(0)
                    .int(0)
                    .int(0),
            );
        } else {
            self.send(
                Message::new(self.cursor_device, 1)
                    .uint(self.pointer_serial)
                    .uint(shape as u32),
            );
        }
    }

    pub fn start_move(&mut self) {
        self.send(
            Message::new(self.toplevel, 5)
                .object(self.seat)
                .uint(self.last_serial),
        );
    }

    /// `edges` uses xdg_toplevel.resize_edge values.
    pub fn start_resize(&mut self, edges: u32) {
        self.send(
            Message::new(self.toplevel, 6)
                .object(self.seat)
                .uint(self.last_serial)
                .uint(edges),
        );
    }

    // ----- Keyboard repeat ---------------------------------------------------

    pub fn next_repeat(&self) -> Option<Instant> {
        self.repeat.map(|r| r.1)
    }

    /// Emits synthetic key repeats that are due.
    pub fn tick(&mut self, now: Instant) {
        let Some((keycode, mut due)) = self.repeat else {
            return;
        };
        if self.repeat_rate <= 0 {
            return;
        }
        let interval = Duration::from_micros(1_000_000 / self.repeat_rate as u64);
        let mut n = 0;
        while due <= now && n < 4 {
            let sym = self.keymap.sym(keycode, &self.raw_mods);
            let text = self.keymap.text(keycode, &self.raw_mods);
            self.events.push_back(Event::Key {
                sym,
                text,
                pressed: true,
                repeat: true,
            });
            due += interval;
            n += 1;
        }
        if due <= now {
            due = now + interval;
        }
        self.repeat = Some((keycode, due));
    }

    // ----- Drag and drop -------------------------------------------------------

    /// Accepts (or refuses, with `mime = None`) the drag hovering over us.
    pub fn drag_accept(&mut self, mime: Option<&str>, actions: u32, preferred: u32) {
        if self.dnd_offer == 0 {
            return;
        }
        self.send(
            Message::new(self.dnd_offer, 0)
                .uint(self.dnd_serial)
                .opt_string(mime),
        );
        self.send(
            Message::new(self.dnd_offer, 4)
                .uint(actions)
                .uint(preferred),
        );
    }

    pub fn receive_drop(&mut self, offer: u32, mime: &str) -> Option<OwnedFd> {
        if !self.offers.contains_key(&offer) {
            return None;
        }
        let (r, w) = sys::pipe(false).ok()?;
        self.send(Message::new(offer, 1).string(mime).fd(w));
        self.flush();
        Some(r)
    }

    /// Completes a drop only after its data has been used, or cancels it on failure.
    pub fn finish_drop(&mut self, offer: u32, success: bool) {
        if self.offers.contains_key(&offer) {
            if success {
                self.send(Message::new(offer, 3));
            }
            self.drop_offer(offer);
        }
        if self.dnd_offer == offer {
            self.dnd_offer = 0;
            self.dnd_dropped = false;
        }
        self.flush();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Read;
    use std::os::unix::net::UnixStream;

    fn test_wayland() -> (Wayland, UnixStream) {
        let (client, server) = UnixStream::pair().unwrap();
        (
            Wayland::new(
                Connection::from_stream(client),
                (640, 480),
                &WindowOpts::default(),
            ),
            server,
        )
    }

    fn event(object: u32, opcode: u16, args: Vec<u8>) -> RawEvent {
        RawEvent {
            object,
            opcode,
            args,
        }
    }

    fn requests(mut wl: Wayland, mut server: UnixStream) -> Vec<(u32, u16)> {
        wl.conn.flush().unwrap();
        drop(wl);
        let mut bytes = Vec::new();
        server.read_to_end(&mut bytes).unwrap();
        let mut result = Vec::new();
        let mut offset = 0;
        while offset < bytes.len() {
            let id = u32::from_ne_bytes(bytes[offset..offset + 4].try_into().unwrap());
            let word = u32::from_ne_bytes(bytes[offset + 4..offset + 8].try_into().unwrap());
            result.push((id, (word & 0xffff) as u16));
            offset += (word >> 16) as usize;
        }
        result
    }

    #[test]
    fn drop_and_leave_in_same_batch_keep_offer_for_receiver() {
        let (mut wl, server) = test_wayland();
        let device = wl.alloc(Kind::DataDevice);
        let offer = 0xff00_0000;
        wl.objects.insert(offer, Kind::DataOffer);
        wl.offers.insert(offer, OfferInfo::default());
        wl.dnd_offer = offer;
        wl.handle(event(device, 4, vec![])).unwrap();
        wl.handle(event(device, 2, vec![])).unwrap();
        assert!(matches!(wl.events.pop_front(), Some(Event::Drop { offer: id }) if id == offer));
        assert!(matches!(wl.events.pop_front(), Some(Event::DragLeave)));
        let _read_end = wl.receive_drop(offer, "text/uri-list").unwrap();
        wl.finish_drop(offer, true);
        assert_eq!(wl.dnd_offer, 0);
        assert!(!wl.offers.contains_key(&offer));
        assert!(!wl.objects.contains_key(&offer));
        assert_eq!(
            requests(wl, server),
            vec![(offer, 1), (offer, 3), (offer, 2)]
        );
    }

    #[test]
    fn finishing_an_old_drop_does_not_finish_a_new_drag() {
        let (mut wl, server) = test_wayland();
        let old = 0xff00_0000;
        let current = old + 1;
        for id in [old, current] {
            wl.objects.insert(id, Kind::DataOffer);
            wl.offers.insert(id, OfferInfo::default());
        }
        wl.dnd_offer = current;
        wl.finish_drop(old, true);
        assert_eq!(wl.dnd_offer, current);
        assert!(wl.offers.contains_key(&current));
        wl.finish_drop(current, false);
        assert_eq!(requests(wl, server), vec![(old, 3), (old, 2), (current, 2)]);
    }

    #[test]
    fn protocol_error_is_reported_even_when_compositor_closes() {
        let (mut wl, server) = test_wayland();
        let source = wl.alloc(Kind::DataOffer);
        let mut peer = Connection::from_stream(server);
        peer.send(
            Message::new(1, 0)
                .object(source)
                .uint(0)
                .string("invalid object"),
        );
        peer.flush().unwrap();
        drop(peer);
        let error = wl.dispatch().unwrap_err().to_string();
        assert!(error.contains("DataOffer"), "{error}");
        assert!(error.contains("invalid object"), "{error}");
    }

    #[test]
    fn sync_callback_id_is_reclaimed_after_delete_id() {
        let (mut wl, _server) = test_wayland();
        let callback = wl.alloc(Kind::SyncCallback(42));
        wl.handle(event(callback, 0, 0u32.to_ne_bytes().to_vec()))
            .unwrap();
        assert_eq!(wl.sync_done, vec![42]);
        wl.handle(event(1, 1, callback.to_ne_bytes().to_vec()))
            .unwrap();
        assert_eq!(wl.alloc(Kind::Other), callback);
    }
}
