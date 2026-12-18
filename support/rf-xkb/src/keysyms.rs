//! Keysym values for the keys an application usually handles itself.
//!
//! Printable keys are better handled through their text; these constants
//! cover editing, navigation, function, modifier and multimedia keys.

pub const NO_SYMBOL: u32 = 0x0000;
pub const SPACE: u32 = 0x0020;

pub const BACKSPACE: u32 = 0xff08;
pub const TAB: u32 = 0xff09;
pub const LINEFEED: u32 = 0xff0a;
pub const CLEAR: u32 = 0xff0b;
pub const RETURN: u32 = 0xff0d;
pub const PAUSE: u32 = 0xff13;
pub const SCROLL_LOCK: u32 = 0xff14;
pub const SYS_REQ: u32 = 0xff15;
pub const ESCAPE: u32 = 0xff1b;
pub const MULTI_KEY: u32 = 0xff20;
pub const DELETE: u32 = 0xffff;

pub const HOME: u32 = 0xff50;
pub const LEFT: u32 = 0xff51;
pub const UP: u32 = 0xff52;
pub const RIGHT: u32 = 0xff53;
pub const DOWN: u32 = 0xff54;
/// `Prior` in the keysym header.
pub const PAGE_UP: u32 = 0xff55;
/// `Next` in the keysym header.
pub const PAGE_DOWN: u32 = 0xff56;
pub const END: u32 = 0xff57;
pub const BEGIN: u32 = 0xff58;

pub const SELECT: u32 = 0xff60;
pub const PRINT: u32 = 0xff61;
pub const EXECUTE: u32 = 0xff62;
pub const INSERT: u32 = 0xff63;
pub const UNDO: u32 = 0xff65;
pub const REDO: u32 = 0xff66;
pub const MENU: u32 = 0xff67;
pub const FIND: u32 = 0xff68;
pub const CANCEL: u32 = 0xff69;
pub const HELP: u32 = 0xff6a;
pub const BREAK: u32 = 0xff6b;
pub const MODE_SWITCH: u32 = 0xff7e;
pub const NUM_LOCK: u32 = 0xff7f;

pub const KP_SPACE: u32 = 0xff80;
pub const KP_TAB: u32 = 0xff89;
pub const KP_ENTER: u32 = 0xff8d;
pub const KP_HOME: u32 = 0xff95;
pub const KP_LEFT: u32 = 0xff96;
pub const KP_UP: u32 = 0xff97;
pub const KP_RIGHT: u32 = 0xff98;
pub const KP_DOWN: u32 = 0xff99;
pub const KP_PAGE_UP: u32 = 0xff9a;
pub const KP_PAGE_DOWN: u32 = 0xff9b;
pub const KP_END: u32 = 0xff9c;
pub const KP_BEGIN: u32 = 0xff9d;
pub const KP_INSERT: u32 = 0xff9e;
pub const KP_DELETE: u32 = 0xff9f;
pub const KP_MULTIPLY: u32 = 0xffaa;
pub const KP_ADD: u32 = 0xffab;
pub const KP_SEPARATOR: u32 = 0xffac;
pub const KP_SUBTRACT: u32 = 0xffad;
pub const KP_DECIMAL: u32 = 0xffae;
pub const KP_DIVIDE: u32 = 0xffaf;
pub const KP_0: u32 = 0xffb0;
pub const KP_9: u32 = 0xffb9;
pub const KP_EQUAL: u32 = 0xffbd;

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
pub const SHIFT_LOCK: u32 = 0xffe6;
pub const META_L: u32 = 0xffe7;
pub const META_R: u32 = 0xffe8;
pub const ALT_L: u32 = 0xffe9;
pub const ALT_R: u32 = 0xffea;
pub const SUPER_L: u32 = 0xffeb;
pub const SUPER_R: u32 = 0xffec;
pub const HYPER_L: u32 = 0xffed;
pub const HYPER_R: u32 = 0xffee;

pub const ISO_LEVEL3_SHIFT: u32 = 0xfe03;
pub const ISO_LEVEL5_SHIFT: u32 = 0xfe11;
/// Shift+Tab on most layouts.
pub const ISO_LEFT_TAB: u32 = 0xfe20;

pub const DEAD_GRAVE: u32 = 0xfe50;
pub const DEAD_ACUTE: u32 = 0xfe51;
pub const DEAD_CIRCUMFLEX: u32 = 0xfe52;
pub const DEAD_TILDE: u32 = 0xfe53;
pub const DEAD_DIAERESIS: u32 = 0xfe57;

pub const XF86_HOME_PAGE: u32 = 0x1008ff18;
pub const XF86_SEARCH: u32 = 0x1008ff1b;
pub const XF86_BACK: u32 = 0x1008ff26;
pub const XF86_FORWARD: u32 = 0x1008ff27;
pub const XF86_STOP: u32 = 0x1008ff28;
pub const XF86_REFRESH: u32 = 0x1008ff29;
pub const XF86_FAVORITES: u32 = 0x1008ff30;
pub const XF86_MY_COMPUTER: u32 = 0x1008ff33;
pub const XF86_CLOSE: u32 = 0x1008ff56;
pub const XF86_COPY: u32 = 0x1008ff57;
pub const XF86_CUT: u32 = 0x1008ff58;
pub const XF86_DOCUMENTS: u32 = 0x1008ff5b;
pub const XF86_EXPLORER: u32 = 0x1008ff5d;
pub const XF86_NEW: u32 = 0x1008ff68;
pub const XF86_OPEN: u32 = 0x1008ff6b;
pub const XF86_PASTE: u32 = 0x1008ff6d;
pub const XF86_RELOAD: u32 = 0x1008ff73;
pub const XF86_SAVE: u32 = 0x1008ff77;

#[cfg(test)]
mod tests {
    use crate::keysym_from_name;

    #[test]
    fn constants_match_the_header() {
        let named = [
            ("BackSpace", super::BACKSPACE),
            ("Tab", super::TAB),
            ("Return", super::RETURN),
            ("Escape", super::ESCAPE),
            ("Delete", super::DELETE),
            ("Multi_key", super::MULTI_KEY),
            ("Prior", super::PAGE_UP),
            ("Next", super::PAGE_DOWN),
            ("KP_Prior", super::KP_PAGE_UP),
            ("KP_Next", super::KP_PAGE_DOWN),
            ("KP_Enter", super::KP_ENTER),
            ("KP_Equal", super::KP_EQUAL),
            ("F12", super::F12),
            ("Hyper_R", super::HYPER_R),
            ("ISO_Left_Tab", super::ISO_LEFT_TAB),
            ("ISO_Level3_Shift", super::ISO_LEVEL3_SHIFT),
            ("dead_diaeresis", super::DEAD_DIAERESIS),
            ("XF86Back", super::XF86_BACK),
            ("XF86Forward", super::XF86_FORWARD),
            ("XF86Paste", super::XF86_PASTE),
            ("XF86Save", super::XF86_SAVE),
        ];
        for (name, value) in named {
            assert_eq!(keysym_from_name(name), Some(value), "{name}");
        }
    }
}
