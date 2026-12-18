//! Keysym names, their Unicode meaning, and case conversion.
//!
//! The rules mirror libxkbcommon's `xkb_keysym_*` functions: Latin-1 keysyms
//! are their own code points, `0x0100_0000 + cp` encodes any other code point,
//! a handful of function and keypad keysyms map to ASCII, and every remaining
//! legacy keysym is looked up in the generated table.

use crate::keysym_table::{CANONICAL, FROM_UNICODE, NAMES, TO_UNICODE};

const UNICODE_OFFSET: u32 = 0x0100_0000;
const KEYSYM_MAX: u32 = 0x1fff_ffff;

/// Looks up a keysym by name, as written in keymaps and Compose files.
///
/// Besides the names from the keysym header this accepts `U20AC`-style
/// Unicode names and `0x1008ff26`-style numbers. `NoSymbol` yields `Some(0)`.
pub fn keysym_from_name(name: &str) -> Option<u32> {
    if let Ok(i) = NAMES.binary_search_by(|(n, _)| n.as_bytes().cmp(name.as_bytes())) {
        return Some(NAMES[i].1);
    }
    if let Some(hex) = name.strip_prefix('U')
        && let Some(cp) = parse_hex(hex)
    {
        return match cp {
            0..0x20 | 0x7f..0xa0 | 0x11_0000.. => None,
            0x20..0x100 => Some(cp),
            _ => Some(cp | UNICODE_OFFSET),
        };
    }
    if let Some(hex) = name.strip_prefix("0x") {
        return parse_hex(hex).filter(|&v| v <= KEYSYM_MAX);
    }
    // Old XKeysymDB spellings put an underscore after "XF86".
    if let Some(rest) = name.strip_prefix("XF86_") {
        return keysym_from_name(&format!("XF86{rest}"));
    }
    None
}

fn parse_hex(s: &str) -> Option<u32> {
    if s.is_empty() || s.len() > 8 || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
        return None;
    }
    u32::from_str_radix(s, 16).ok()
}

/// The canonical name of a keysym, if it has one in the keysym header.
pub fn keysym_name(sym: u32) -> Option<&'static str> {
    CANONICAL
        .binary_search_by_key(&sym, |&(s, _)| s)
        .ok()
        .map(|i| CANONICAL[i].1)
}

/// The Unicode code point a keysym stands for, or 0 when there is none.
///
/// Like libxkbcommon this maps `BackSpace`, `Tab`, `Return`, `Escape`,
/// `Delete` and keypad keysyms to their ASCII values, control characters
/// included. Use [`keysym_to_char`] for printable characters only.
pub fn keysym_to_utf32(sym: u32) -> u32 {
    match sym {
        0x20..=0x7e | 0xa0..=0xff => return sym,
        0xff80 => return 0x20, // KP_Space
        // BackSpace..Clear, Return, Escape, KP_Tab, KP_Enter,
        // KP_Multiply..KP_9, KP_Equal, Delete.
        0xff08..=0xff0b | 0xff0d | 0xff1b | 0xff89 | 0xff8d | 0xffaa..=0xffb9 | 0xffbd | 0xffff => {
            return sym & 0x7f;
        }
        _ => {}
    }
    if sym & 0xff00_0000 == UNICODE_OFFSET {
        let cp = sym - UNICODE_OFFSET;
        return if cp <= 0x10_ffff && !(0xd800..=0xdfff).contains(&cp) {
            cp
        } else {
            0
        };
    }
    TO_UNICODE
        .binary_search_by_key(&sym, |&(s, _)| s)
        .map(|i| TO_UNICODE[i].1)
        .unwrap_or(0)
}

/// The printable character a keysym types, if any (no control characters).
pub fn keysym_to_char(sym: u32) -> Option<char> {
    char::from_u32(keysym_to_utf32(sym)).filter(|c| *c != '\0' && !c.is_control())
}

/// The keysym for a Unicode code point, preferring legacy keysyms the way
/// libxkbcommon's `xkb_utf32_to_keysym` does. Returns 0 for code points that
/// cannot be keysyms (NUL, surrogates, out of range).
pub fn utf32_to_keysym(cp: u32) -> u32 {
    match cp {
        0 => return 0,
        0x20..=0x7e | 0xa0..=0xff => return cp,
        0x08..=0x0b | 0x0d | 0x1b => return cp | 0xff00,
        0x7f => return 0xffff,
        _ => {}
    }
    if cp > 0x10_ffff || (0xd800..=0xdfff).contains(&cp) {
        return 0;
    }
    if let Ok(i) = FROM_UNICODE.binary_search_by_key(&cp, |&(c, _)| c) {
        return FROM_UNICODE[i].1;
    }
    cp | UNICODE_OFFSET
}

/// Whether the keysym is a modifier key (Shift, Control, ISO_Level3_Shift…).
pub fn keysym_is_modifier(sym: u32) -> bool {
    (0xffe1..=0xffee).contains(&sym) // Shift_L ..= Hyper_R
        || (0xfe01..=0xfe0f).contains(&sym) // ISO_Lock ..= ISO_Last_Group_Lock
        || sym == 0xff7e // Mode_switch
        || sym == 0xff7f // Num_Lock
}

/// Whether the keysym is one of the keypad keysyms (`KP_Space` ..= `KP_Equal`).
pub fn keysym_is_keypad(sym: u32) -> bool {
    (0xff80..=0xffbd).contains(&sym)
}

/// Converts a keysym to upper case, keeping it unchanged if it has no
/// single-character upper case form.
pub fn keysym_to_upper(sym: u32) -> u32 {
    convert_case(sym, |c| match c {
        // libxkbcommon capitalizes ß to ẞ rather than leaving it alone.
        'ß' => Some('ẞ'),
        _ => simple_case(c.to_uppercase()),
    })
}

/// Converts a keysym to lower case, keeping it unchanged if it has no
/// single-character lower case form.
pub fn keysym_to_lower(sym: u32) -> u32 {
    convert_case(sym, |c| match c {
        // The simple mapping; the full one appends a combining dot.
        'İ' => Some('i'),
        _ => simple_case(c.to_lowercase()),
    })
}

/// Has an upper case form and no lower case form.
pub(crate) fn keysym_is_lower(sym: u32) -> bool {
    keysym_to_upper(sym) != sym && keysym_to_lower(sym) == sym
}

/// Has a lower case form and no upper case form.
pub(crate) fn keysym_is_upper(sym: u32) -> bool {
    keysym_to_lower(sym) != sym && keysym_to_upper(sym) == sym
}

fn simple_case(mut it: impl Iterator<Item = char>) -> Option<char> {
    match (it.next(), it.next()) {
        (Some(c), None) => Some(c),
        _ => None,
    }
}

fn convert_case(sym: u32, f: impl Fn(char) -> Option<char>) -> u32 {
    // Keypad and function keysyms map to ASCII but have no case, and neither
    // do the redundant Unicode spellings of Latin-1 characters.
    if (0xff00..=0xffff).contains(&sym) || (UNICODE_OFFSET..UNICODE_OFFSET + 0x100).contains(&sym) {
        return sym;
    }
    let Some(c) = char::from_u32(keysym_to_utf32(sym)).filter(|&c| c != '\0') else {
        return sym;
    };
    let Some(converted) = f(c).filter(|&d| d != c) else {
        return sym;
    };
    let cp = converted as u32;
    if sym & 0xff00_0000 == UNICODE_OFFSET && cp >= 0x100 {
        // Keep Unicode keysyms in the Unicode encoding.
        return cp | UNICODE_OFFSET;
    }
    match utf32_to_keysym(cp) {
        0 => sym,
        s => s,
    }
}
