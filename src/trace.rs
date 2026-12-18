use std::time::Instant;

#[derive(Clone, Copy)]
pub struct Trace {
    start: Instant,
    clock: u64,
    pub enabled: bool,
}

fn monotonic_ns() -> u64 {
    #[repr(C)]
    struct Timespec {
        seconds: i64,
        nanos: i64,
    }
    unsafe extern "C" {
        fn clock_gettime(id: i32, spec: *mut Timespec) -> i32;
    }
    let mut time = Timespec {
        seconds: 0,
        nanos: 0,
    };
    // SAFETY: 64-bit Linux timespec. CLOCK_MONOTONIC is clock 1.
    if unsafe { clock_gettime(1, &mut time) } == 0 {
        time.seconds as u64 * 1_000_000_000 + time.nanos as u64
    } else {
        0
    }
}

impl Trace {
    pub fn start() -> Self {
        Self {
            start: Instant::now(),
            clock: monotonic_ns(),
            enabled: false,
        }
    }
    pub fn event(self, msg: std::fmt::Arguments<'_>) {
        if self.enabled {
            eprintln!(
                "locket t_ms={:.3} {msg}",
                self.start.elapsed().as_secs_f64() * 1e3
            );
        }
    }
    pub fn feedback(self, id: u64, nanos: Option<u64>) {
        if let Some(ns) = nanos
            && ns >= self.clock
            && self.clock != 0
        {
            self.event(format_args!(
                "event=present frame={id} presented_ms={:.3} presented_ns={ns}",
                (ns - self.clock) as f64 / 1e6
            ));
        } else {
            self.event(format_args!("event=discarded_or_unknown_clock frame={id}"));
        }
    }
}
