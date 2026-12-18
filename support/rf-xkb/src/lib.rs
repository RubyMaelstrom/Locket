//! XKB keymap parsing and keysym translation for Wayland keyboards.
//!
//! A Wayland compositor describes the keyboard with a compiled XKB keymap in
//! text form (`wl_keyboard.keymap`), then reports raw keycodes
//! (`wl_keyboard.key`, evdev code + 8) and modifier masks
//! (`wl_keyboard.modifiers`). [`Keymap`] turns those into keysyms and text,
//! the way libxkbcommon would, without linking it:
//!
//! ```no_run
//! # let keymap_text = String::new();
//! let keymap = rf_xkb::Keymap::from_text(&keymap_text).unwrap();
//! let state = rf_xkb::ModState { depressed: 0x1, ..Default::default() }; // Shift held
//! let text = keymap.key_text(38, &state); // <AC01>: Some("A") on a US layout
//! ```

mod keymap;
mod keysym;
mod keysym_table;
pub mod keysyms;
mod parser;

pub use keymap::{Keymap, ModMasks, ModState};
pub use keysym::{
    keysym_from_name, keysym_is_keypad, keysym_is_modifier, keysym_name, keysym_to_char,
    keysym_to_lower, keysym_to_upper, keysym_to_utf32, utf32_to_keysym,
};

/// A keymap that could not be used at all.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Error {
    message: String,
}

impl Error {
    fn new(message: impl Into<String>) -> Error {
        Error {
            message: message.into(),
        }
    }
}

impl std::fmt::Display for Error {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for Error {}
