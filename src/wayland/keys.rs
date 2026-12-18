//! Keysym constants and keyboard translation.
//!
//! The compositor's XKB keymap is parsed by `rf_xkb`; if that ever fails we
//! fall back to a built-in US layout so the app stays usable.

#![allow(dead_code)]

pub const BACKSPACE: u32 = 0xff08;
pub const TAB: u32 = 0xff09;
pub const RETURN: u32 = 0xff0d;
pub const ESCAPE: u32 = 0xff1b;
pub const DELETE: u32 = 0xffff;
pub const HOME: u32 = 0xff50;
pub const LEFT: u32 = 0xff51;
pub const UP: u32 = 0xff52;
pub const RIGHT: u32 = 0xff53;
pub const DOWN: u32 = 0xff54;
pub const PAGE_UP: u32 = 0xff55;
pub const PAGE_DOWN: u32 = 0xff56;
pub const END: u32 = 0xff57;
pub const INSERT: u32 = 0xff63;
pub const MENU: u32 = 0xff67;
pub const NUM_LOCK: u32 = 0xff7f;
pub const KP_ENTER: u32 = 0xff8d;
pub const KP_HOME: u32 = 0xff95;
pub const KP_LEFT: u32 = 0xff96;
pub const KP_UP: u32 = 0xff97;
pub const KP_RIGHT: u32 = 0xff98;
pub const KP_DOWN: u32 = 0xff99;
pub const KP_PAGE_UP: u32 = 0xff9a;
pub const KP_PAGE_DOWN: u32 = 0xff9b;
pub const KP_END: u32 = 0xff9c;
pub const KP_INSERT: u32 = 0xff9e;
pub const KP_DELETE: u32 = 0xff9f;
pub const KP_MULTIPLY: u32 = 0xffaa;
pub const KP_ADD: u32 = 0xffab;
pub const KP_SUBTRACT: u32 = 0xffad;
pub const KP_DECIMAL: u32 = 0xffae;
pub const KP_DIVIDE: u32 = 0xffaf;
pub const KP_0: u32 = 0xffb0;
pub const F1: u32 = 0xffbe;
pub const F2: u32 = 0xffbf;
pub const F3: u32 = 0xffc0;
pub const F4: u32 = 0xffc1;
pub const F5: u32 = 0xffc2;
pub const F6: u32 = 0xffc3;
pub const F7: u32 = 0xffc4;
pub const F8: u32 = 0xffc5;
pub const F9: u32 = 0xffc6;
pub const F10: u32 = 0xffc7;
pub const F11: u32 = 0xffc8;
pub const F12: u32 = 0xffc9;
pub const SHIFT_L: u32 = 0xffe1;
pub const SHIFT_R: u32 = 0xffe2;
pub const CONTROL_L: u32 = 0xffe3;
pub const CONTROL_R: u32 = 0xffe4;
pub const CAPS_LOCK: u32 = 0xffe5;
pub const ALT_L: u32 = 0xffe9;
pub const ALT_R: u32 = 0xffea;
pub const SUPER_L: u32 = 0xffeb;
pub const SUPER_R: u32 = 0xffec;
pub const ISO_LEFT_TAB: u32 = 0xfe20;
pub const XF86_BACK: u32 = 0x1008_ff26;
pub const XF86_FORWARD: u32 = 0x1008_ff27;
pub const XF86_REFRESH: u32 = 0x1008_ff29;
pub const XF86_SEARCH: u32 = 0x1008_ff1b;
pub const XF86_HOME_PAGE: u32 = 0x1008_ff18;
pub const XF86_COPY: u32 = 0x1008_ff57;
pub const XF86_CUT: u32 = 0x1008_ff58;
pub const XF86_PASTE: u32 = 0x1008_ff6d;

/// Maps keypad navigation keysyms onto their main-block equivalents.
pub fn normalize(sym: u32) -> u32 {
    match sym {
        KP_ENTER => RETURN,
        KP_HOME => HOME,
        KP_END => END,
        KP_LEFT => LEFT,
        KP_RIGHT => RIGHT,
        KP_UP => UP,
        KP_DOWN => DOWN,
        KP_PAGE_UP => PAGE_UP,
        KP_PAGE_DOWN => PAGE_DOWN,
        KP_INSERT => INSERT,
        KP_DELETE => DELETE,
        ISO_LEFT_TAB => TAB,
        // Shortcuts are matched case-insensitively.
        0x41..=0x5a => sym + 0x20,
        _ => sym,
    }
}

pub fn is_modifier(sym: u32) -> bool {
    matches!(
        sym,
        SHIFT_L
            | SHIFT_R
            | CONTROL_L
            | CONTROL_R
            | CAPS_LOCK
            | ALT_L
            | ALT_R
            | SUPER_L
            | SUPER_R
            | NUM_LOCK
    ) || (0xfe01..=0xfe0f).contains(&sym)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Mods {
    pub shift: bool,
    pub ctrl: bool,
    pub alt: bool,
    pub logo: bool,
    pub caps: bool,
}

/// Real-modifier masks as laid out by the keymap.
#[derive(Clone, Copy, Debug)]
pub struct ModMasks {
    pub shift: u32,
    pub caps: u32,
    pub ctrl: u32,
    pub alt: u32,
    pub logo: u32,
}

impl Default for ModMasks {
    fn default() -> Self {
        ModMasks {
            shift: 1,
            caps: 2,
            ctrl: 4,
            alt: 8,
            logo: 64,
        }
    }
}

/// Raw modifier state from wl_keyboard.modifiers.
#[derive(Clone, Copy, Debug, Default)]
pub struct RawMods {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    pub group: u32,
}

pub enum Keymap {
    Xkb(Box<rf_xkb::Keymap>),
    FallbackUs,
}

impl Keymap {
    pub fn from_text(text: &str) -> Keymap {
        match rf_xkb::Keymap::from_text(text) {
            Ok(k) => Keymap::Xkb(Box::new(k)),
            Err(e) => {
                eprintln!("locket: could not parse the compositor keymap ({e}); using a US layout");
                Keymap::FallbackUs
            }
        }
    }

    pub fn masks(&self) -> ModMasks {
        match self {
            Keymap::Xkb(k) => {
                let m = k.mod_masks();
                ModMasks {
                    shift: m.shift,
                    caps: m.lock,
                    ctrl: m.ctrl,
                    alt: m.alt,
                    logo: m.super_,
                }
            }
            Keymap::FallbackUs => ModMasks::default(),
        }
    }

    /// The keysym for shortcuts. On non-Latin layouts we fall back to the
    /// first group so Ctrl+C still means "copy".
    pub fn sym(&self, keycode: u32, raw: &RawMods) -> u32 {
        match self {
            Keymap::Xkb(k) => {
                let sym = k.key_sym(keycode, &xkb_state(raw));
                let eff = raw.depressed | raw.latched | raw.locked;
                let m = k.mod_masks();
                if raw.group != 0
                    && eff & (m.ctrl | m.alt | m.super_) != 0
                    && !(0x20..0x7f).contains(&sym)
                {
                    let base = k.key_sym(
                        keycode,
                        &rf_xkb::ModState {
                            group: 0,
                            ..xkb_state(raw)
                        },
                    );
                    if (0x20..0x7f).contains(&base) {
                        return base;
                    }
                }
                sym
            }
            Keymap::FallbackUs => {
                fallback_us(keycode, raw.depressed & 1 != 0, raw.locked & 2 != 0).0
            }
        }
    }

    pub fn text(&self, keycode: u32, raw: &RawMods) -> Option<String> {
        match self {
            Keymap::Xkb(k) => k.key_text(keycode, &xkb_state(raw)),
            Keymap::FallbackUs => {
                let eff = raw.depressed | raw.latched | raw.locked;
                if eff & (4 | 8 | 64) != 0 {
                    return None;
                }
                fallback_us(keycode, raw.depressed & 1 != 0, raw.locked & 2 != 0)
                    .1
                    .map(String::from)
            }
        }
    }

    pub fn repeats(&self, keycode: u32) -> bool {
        match self {
            Keymap::Xkb(k) => k.repeats(keycode),
            Keymap::FallbackUs => !is_modifier(fallback_us(keycode, false, false).0),
        }
    }
}

fn xkb_state(raw: &RawMods) -> rf_xkb::ModState {
    rf_xkb::ModState {
        depressed: raw.depressed,
        latched: raw.latched,
        locked: raw.locked,
        group: raw.group,
    }
}

fn fallback_us(keycode: u32, shift: bool, caps: bool) -> (u32, Option<char>) {
    const ROW_NUM: &[u8] = b"1234567890-=";
    const ROW_NUM_S: &[u8] = b"!@#$%^&*()_+";
    const ROW_Q: &[u8] = b"qwertyuiop[]";
    const ROW_Q_S: &[u8] = b"QWERTYUIOP{}";
    const ROW_A: &[u8] = b"asdfghjkl;'`";
    const ROW_A_S: &[u8] = b"ASDFGHJKL:\"~";
    const ROW_Z: &[u8] = b"zxcvbnm,./";
    const ROW_Z_S: &[u8] = b"ZXCVBNM<>?";
    let ev = keycode.wrapping_sub(8);
    let pick = |row: &[u8], row_s: &[u8], i: usize| {
        let lower = row[i];
        let letter = lower.is_ascii_alphabetic();
        let upper = if letter { shift ^ caps } else { shift };
        let c = if upper { row_s[i] } else { lower } as char;
        (c as u32, Some(c))
    };
    match ev {
        1 => (ESCAPE, None),
        2..=13 => pick(ROW_NUM, ROW_NUM_S, (ev - 2) as usize),
        14 => (BACKSPACE, None),
        15 => (if shift { ISO_LEFT_TAB } else { TAB }, None),
        16..=27 => pick(ROW_Q, ROW_Q_S, (ev - 16) as usize),
        28 => (RETURN, None),
        29 => (CONTROL_L, None),
        30..=41 => pick(ROW_A, ROW_A_S, (ev - 30) as usize),
        42 => (SHIFT_L, None),
        43 => {
            let c = if shift { '|' } else { '\\' };
            (c as u32, Some(c))
        }
        44..=53 => pick(ROW_Z, ROW_Z_S, (ev - 44) as usize),
        54 => (SHIFT_R, None),
        56 => (ALT_L, None),
        57 => (0x20, Some(' ')),
        58 => (CAPS_LOCK, None),
        59..=68 => (F1 + (ev - 59), None),
        87 => (F11, None),
        88 => (F12, None),
        96 => (KP_ENTER, None),
        97 => (CONTROL_R, None),
        100 => (ALT_R, None),
        102 => (HOME, None),
        103 => (UP, None),
        104 => (PAGE_UP, None),
        105 => (LEFT, None),
        106 => (RIGHT, None),
        107 => (END, None),
        108 => (DOWN, None),
        109 => (PAGE_DOWN, None),
        110 => (INSERT, None),
        111 => (DELETE, None),
        125 => (SUPER_L, None),
        126 => (SUPER_R, None),
        127 => (MENU, None),
        158 => (XF86_BACK, None),
        159 => (XF86_FORWARD, None),
        173 => (XF86_REFRESH, None),
        _ => (0, None),
    }
}
