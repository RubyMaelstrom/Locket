//! Compiles parsed keymap text into lookup tables and answers per-key queries.
//!
//! The semantics follow libxkbcommon: key types pick a shift level from the
//! active modifiers, virtual modifiers are mapped to real ones through the
//! compatibility interprets and the modifier map, keys without an explicit
//! type get one automatically, and repeat flags come from the interprets.

use std::collections::HashMap;

use crate::Error;
use crate::keysym::{
    keysym_is_keypad, keysym_is_lower, keysym_is_upper, keysym_to_upper, keysym_to_utf32,
};
use crate::parser::{self, InterpDef, MatchOp, ModExpr, ModMapItem, Parsed, RangeAction};

const REAL_MOD_NAMES: [&str; 8] = [
    "Shift", "Lock", "Control", "Mod1", "Mod2", "Mod3", "Mod4", "Mod5",
];
const REAL_MODS: u32 = 0xff;
/// libxkbcommon's limit: 8 real plus 24 virtual modifiers.
const MAX_MODS: usize = 32;
/// Keycodes above this are ignored rather than allocated for.
const MAX_KEYCODE: u32 = 0xffff;

const SHIFT: u32 = 1 << 0;
const LOCK: u32 = 1 << 1;
const CONTROL: u32 = 1 << 2;
const MOD1: u32 = 1 << 3;
const MOD2: u32 = 1 << 4;
const MOD3: u32 = 1 << 5;
const MOD4: u32 = 1 << 6;
const MOD5: u32 = 1 << 7;

/// Modifier state as reported by `wl_keyboard.modifiers`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModState {
    pub depressed: u32,
    pub latched: u32,
    pub locked: u32,
    /// The effective layout (group) index.
    pub group: u32,
}

impl ModState {
    /// The modifiers in effect: depressed, latched and locked together.
    pub fn effective(&self) -> u32 {
        self.depressed | self.latched | self.locked
    }
}

/// Masks for the modifiers applications care about, in the bit encoding the
/// compositor uses for `wl_keyboard.modifiers`.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ModMasks {
    pub shift: u32,
    /// Caps Lock.
    pub lock: u32,
    pub ctrl: u32,
    pub alt: u32,
    pub super_: u32,
    pub num_lock: u32,
    /// AltGr on most layouts.
    pub level3: u32,
}

#[derive(Debug, Clone)]
struct TypeEntry {
    /// Required modifiers, resolved to the event encoding.
    mask: u32,
    level: usize,
    preserve: u32,
    /// Entries naming only unmapped virtual modifiers never match.
    active: bool,
}

#[derive(Debug, Clone)]
struct KeyType {
    name: String,
    mask: u32,
    entries: Vec<TypeEntry>,
}

impl KeyType {
    fn entry_for(&self, effective: u32) -> Option<&TypeEntry> {
        let mods = effective & self.mask;
        self.entries.iter().find(|e| e.active && e.mask == mods)
    }
}

#[derive(Debug, Clone)]
struct Level {
    syms: Vec<u32>,
    /// `syms[0]` in upper case when there is exactly one keysym (the Caps
    /// Lock transformation applies only to single keysyms).
    upper: u32,
}

#[derive(Debug, Clone)]
struct Group {
    ty: usize,
    levels: Vec<Level>,
}

/// A group while compiling.
#[derive(Debug, Clone)]
struct GroupBuild {
    ty: usize,
    levels: Vec<Vec<u32>>,
}

#[derive(Debug, Clone)]
struct Key {
    name: String,
    groups: Vec<Group>,
    repeats: bool,
    range: RangeAction,
}

impl Key {
    fn group_index(&self, group: u32) -> Option<usize> {
        let n = self.groups.len() as u32;
        if n == 0 {
            return None;
        }
        let g = if group < n {
            group
        } else {
            match self.range {
                RangeAction::Wrap => group % n,
                RangeAction::Saturate => n - 1,
                RangeAction::Redirect(r) if r < n => r,
                RangeAction::Redirect(_) => 0,
            }
        };
        Some(g as usize)
    }
}

/// A compiled XKB keymap.
#[derive(Debug, Clone)]
pub struct Keymap {
    keys: Vec<Option<Key>>,
    types: Vec<KeyType>,
    /// Modifier names and their mappings, indexed like the event bits: the
    /// eight real modifiers first, then the virtual ones in declaration order.
    mods: Vec<(String, u32)>,
    masks: ModMasks,
    layout_names: Vec<String>,
    keycodes: HashMap<String, u32>,
}

/// What [`Keymap::lookup`] found for a key in a given state.
struct Lookup<'a> {
    key: &'a Key,
    group_index: usize,
    group: &'a Group,
    ty: &'a KeyType,
    entry: Option<&'a TypeEntry>,
    effective: u32,
}

impl<'a> Lookup<'a> {
    /// The level's keysyms with the Caps Lock transformation applied, as
    /// libxkbcommon (since 1.9) does in `xkb_state_key_get_syms`.
    fn syms(&self) -> &'a [u32] {
        let level = self.entry.map_or(0, |e| e.level);
        let Some(level) = self.group.levels.get(level) else {
            return &[];
        };
        if level.syms.len() == 1 && self.effective & LOCK != 0 && self.consumed() & LOCK == 0 {
            std::slice::from_ref(&level.upper)
        } else {
            &level.syms
        }
    }

    fn consumed(&self) -> u32 {
        self.ty.mask & !self.entry.map_or(0, |e| e.preserve)
    }
}

impl Keymap {
    /// Parses and compiles keymap text (`XKB_KEYMAP_FORMAT_TEXT_V1`, as sent
    /// by Wayland compositors). Unknown statements are skipped; an error is
    /// returned only when no keys at all could be found.
    pub fn from_text(text: &str) -> Result<Keymap, Error> {
        let parsed = parser::parse(text);
        if parsed.keycodes.is_empty() || parsed.keys.is_empty() {
            return Err(Error::new("no keycodes or key symbols found in keymap"));
        }
        Ok(Compiler::new(&parsed).compile(&parsed))
    }

    fn lookup(&self, keycode: u32, state: &ModState) -> Option<Lookup<'_>> {
        let key = self.keys.get(keycode as usize)?.as_ref()?;
        let group_index = key.group_index(state.group)?;
        let group = &key.groups[group_index];
        let ty = &self.types[group.ty];
        let effective = state.effective();
        Some(Lookup {
            key,
            group_index,
            group,
            ty,
            entry: ty.entry_for(effective),
            effective,
        })
    }

    /// The keysyms at the key's active shift level (usually exactly one;
    /// empty for unbound keys). A single keysym is capitalized when Caps Lock
    /// is on and the key's type does not consume Lock itself.
    pub fn key_syms(&self, keycode: u32, state: &ModState) -> &[u32] {
        self.lookup(keycode, state).map_or(&[], |l| l.syms())
    }

    /// The single keysym the key produces, with Caps Lock applied to keys
    /// whose type does not handle it; 0 (NoSymbol) when there is not exactly
    /// one keysym.
    pub fn key_sym(&self, keycode: u32, state: &ModState) -> u32 {
        self.lookup(keycode, state).map_or(0, |l| self.one_sym(&l))
    }

    fn one_sym(&self, l: &Lookup<'_>) -> u32 {
        match l.syms() {
            &[sym] => sym,
            _ => 0,
        }
    }

    /// The UTF-8 a key produces exactly as libxkbcommon's
    /// `xkb_state_key_get_utf8` computes it, control characters (and the
    /// Ctrl transformation, Ctrl+A → U+0001) included.
    pub fn key_utf8(&self, keycode: u32, state: &ModState) -> String {
        let Some(l) = self.lookup(keycode, state) else {
            return String::new();
        };
        let control = l.effective & CONTROL != 0 && l.consumed() & CONTROL == 0;
        let mut text = self.raw_text(&l, control);
        if text.len() == 1 && control {
            text = String::from(char::from(to_control(text.as_bytes()[0])));
        }
        text
    }

    /// The text without the Ctrl transformation; empty when any keysym lacks
    /// a character. With `control_fallback`, a non-ASCII keysym is replaced by
    /// an ASCII one from another layout, so that Ctrl+C still means C on
    /// Cyrillic or Greek layouts.
    fn raw_text(&self, l: &Lookup<'_>, control_fallback: bool) -> String {
        let mut one = self.one_sym(l);
        // The fallback looks at the keysym before Caps Lock capitalized it.
        let raw = match l.group.levels.get(l.entry.map_or(0, |e| e.level)) {
            Some(level) if level.syms.len() == 1 => level.syms[0],
            _ => 0,
        };
        if control_fallback && raw > 0x7f {
            for (i, group) in l.key.groups.iter().enumerate() {
                if i == l.group_index {
                    continue;
                }
                let level = self.types[group.ty]
                    .entry_for(l.effective)
                    .map_or(0, |e| e.level);
                if let Some(&[sym]) = group.levels.get(level).map(|lv| lv.syms.as_slice())
                    && sym <= 0x7f
                {
                    one = sym;
                    break;
                }
            }
        }
        let single = [one];
        let syms = if one != 0 { &single[..] } else { l.syms() };
        let mut text = String::new();
        for &sym in syms {
            match char::from_u32(keysym_to_utf32(sym)).filter(|&c| c != '\0') {
                Some(c) => text.push(c),
                None => return String::new(),
            }
        }
        text
    }

    /// The text a key press types, for feeding a text field.
    ///
    /// `None` for keys without printable text (Return, BackSpace, F1…) and
    /// while Ctrl, Alt or Super is held, unless the key's type itself uses
    /// that modifier; AltGr (level 3) text comes through normally.
    pub fn key_text(&self, keycode: u32, state: &ModState) -> Option<String> {
        let l = self.lookup(keycode, state)?;
        let shortcut = self.masks.ctrl | self.masks.alt | self.masks.super_;
        if l.effective & shortcut & !l.consumed() != 0 {
            return None;
        }
        let text = self.raw_text(&l, false);
        (!text.is_empty() && !text.chars().any(char::is_control)).then_some(text)
    }

    /// Whether holding the key down should repeat it.
    pub fn repeats(&self, keycode: u32) -> bool {
        self.keys
            .get(keycode as usize)
            .and_then(Option::as_ref)
            .is_some_and(|k| k.repeats)
    }

    /// Masks for Shift, Caps Lock, Ctrl, Alt, Super, NumLock and AltGr.
    pub fn mod_masks(&self) -> ModMasks {
        self.masks
    }

    /// The mask of a real or virtual modifier by name (`"Shift"`, `"Mod1"`,
    /// `"Alt"`, `"LevelThree"`…).
    pub fn mod_mask_by_name(&self, name: &str) -> Option<u32> {
        self.mods.iter().find(|(n, _)| n == name).map(|&(_, m)| m)
    }

    /// The layout (group) names, e.g. `["English (US)", "Russian"]`.
    pub fn layout_names(&self) -> Vec<String> {
        self.layout_names.clone()
    }

    /// The keycode of a key by its XKB name (`"AE01"`, `"RTRN"`…).
    pub fn keycode(&self, name: &str) -> Option<u32> {
        self.keycodes.get(name).copied()
    }

    /// The key type a key uses in a layout, e.g. `"ALPHABETIC"`.
    pub fn key_type_name(&self, keycode: u32, group: u32) -> Option<&str> {
        let key = self.keys.get(keycode as usize)?.as_ref()?;
        let g = key.group_index(group)?;
        Some(self.types[key.groups[g].ty].name.as_str())
    }

    /// The XKB name of a keycode.
    pub fn key_name(&self, keycode: u32) -> Option<&str> {
        self.keys
            .get(keycode as usize)?
            .as_ref()
            .map(|k| k.name.as_str())
    }
}

/// libxkbcommon's `XkbToControl`.
fn to_control(c: u8) -> u8 {
    match c {
        b'@'..=0x7e | b' ' => c & 0x1f,
        b'2' => 0,
        b'3'..=b'7' => c - (b'3' - 0x1b),
        b'8' => 0x7f,
        b'/' => b'_' & 0x1f,
        _ => c,
    }
}

struct Compiler {
    /// Virtual modifier names, index i ↔ modifier bit 8 + i.
    vmods: Vec<String>,
    explicit: Vec<u32>,
}

/// A key while compiling, before modifiers are resolved.
struct KeyBuild {
    name: String,
    groups: Vec<GroupBuild>,
    repeats: bool,
    explicit_repeat: bool,
    explicit_interp: bool,
    explicit_vmodmap: bool,
    modmap: u32,
    vmodmap: u32,
    range: RangeAction,
}

struct TypeBuild {
    name: String,
    mods: u32,
    num_levels: usize,
    entries: Vec<(u32, usize, u32)>,
}

impl Compiler {
    fn new(parsed: &Parsed) -> Compiler {
        let mut c = Compiler {
            vmods: Vec::new(),
            explicit: Vec::new(),
        };
        for (name, _) in &parsed.vmods {
            if REAL_MOD_NAMES.iter().any(|r| r.eq_ignore_ascii_case(name)) {
                continue;
            }
            if !c.vmods.contains(name) && c.vmods.len() + 8 < MAX_MODS {
                c.vmods.push(name.clone());
                c.explicit.push(0);
            }
        }
        for (name, mapping) in &parsed.vmods {
            if let (Some(i), Some(expr)) = (c.vmods.iter().position(|v| v == name), mapping) {
                c.explicit[i] = c.resolve(expr);
            }
        }
        c
    }

    /// Resolves a modifier expression to bits in modifier-index space.
    fn resolve(&self, expr: &ModExpr) -> u32 {
        let mut mods = expr.raw;
        for name in &expr.names {
            mods |= self.mod_bit(name);
        }
        mods
    }

    fn mod_bit(&self, name: &str) -> u32 {
        let lower = name.to_ascii_lowercase();
        match lower.as_str() {
            "none" => return 0,
            "all" => return REAL_MODS,
            "ctrl" => return CONTROL,
            _ => {}
        }
        if let Some(i) = REAL_MOD_NAMES
            .iter()
            .position(|r| r.eq_ignore_ascii_case(name))
        {
            return 1 << i;
        }
        let index = self
            .vmods
            .iter()
            .position(|v| v == name)
            .or_else(|| self.vmods.iter().position(|v| v.eq_ignore_ascii_case(name)));
        index.map_or(0, |i| 1 << (8 + i))
    }

    fn vmod_index(&self, name: &str) -> Option<usize> {
        self.vmods
            .iter()
            .position(|v| v == name)
            .or_else(|| self.vmods.iter().position(|v| v.eq_ignore_ascii_case(name)))
    }

    fn compile(&self, parsed: &Parsed) -> Keymap {
        let types = self.build_types(parsed);
        let type_index: HashMap<String, usize> = types
            .iter()
            .enumerate()
            .map(|(i, t)| (t.name.clone(), i))
            .collect();

        // Key names to keycodes, including aliases.
        let mut keycodes: HashMap<String, u32> = HashMap::new();
        for (name, code) in &parsed.keycodes {
            if *code <= MAX_KEYCODE {
                keycodes.insert(name.clone(), *code);
            }
        }
        for (alias, real) in &parsed.aliases {
            if let Some(&code) = keycodes.get(real) {
                keycodes.entry(alias.clone()).or_insert(code);
            }
        }

        // Each keycode's own (non-alias) name; the first definition wins.
        let mut code_names: HashMap<u32, &str> = HashMap::new();
        for (name, code) in &parsed.keycodes {
            code_names.entry(*code).or_insert(name);
        }

        let max_code = keycodes.values().copied().max().unwrap_or(0) as usize;
        let mut keys: Vec<Option<KeyBuild>> = (0..=max_code).map(|_| None).collect();
        for def in &parsed.keys {
            let Some(&code) = keycodes.get(&def.name) else {
                continue;
            };
            let slot = &mut keys[code as usize];
            let key = slot.get_or_insert_with(|| KeyBuild {
                name: code_names
                    .get(&code)
                    .map_or_else(|| def.name.clone(), |n| n.to_string()),
                groups: Vec::new(),
                repeats: false,
                explicit_repeat: false,
                explicit_interp: false,
                explicit_vmodmap: false,
                modmap: 0,
                vmodmap: 0,
                range: RangeAction::Wrap,
            });
            self.apply_key_def(key, def, &types, &type_index);
        }

        // The modifier map: real modifiers bound to keys.
        for (modifier, items) in &parsed.modmaps {
            let Some(bit) = REAL_MOD_NAMES
                .iter()
                .position(|r| r.eq_ignore_ascii_case(modifier))
            else {
                continue;
            };
            for item in items {
                let code = match item {
                    ModMapItem::Key(name) => keycodes.get(name).map(|&c| c as usize),
                    ModMapItem::Sym(sym) => find_key_for_sym(&keys, *sym, &types),
                };
                if let Some(Some(key)) = code.and_then(|c| keys.get_mut(c)) {
                    key.modmap |= 1 << bit;
                }
            }
        }

        // Interprets decide repeat flags and which keys carry virtual modifiers.
        let interps = self.sorted_interps(parsed);
        for key in keys.iter_mut().flatten() {
            self.apply_interps(key, &interps, &types);
        }

        // Virtual modifier mappings: explicit values plus the real modifiers of
        // every key that binds them.
        let mut mapping: Vec<u32> = self.explicit.clone();
        for key in keys.iter().flatten() {
            for (i, m) in mapping.iter_mut().enumerate() {
                if key.vmodmap & (1 << (8 + i)) != 0 {
                    *m |= key.modmap;
                }
            }
        }
        if parsed.modmaps.is_empty() {
            // Without any modifier map nothing can be derived; assume the
            // conventional assignments so that levels and shortcuts work.
            for (i, name) in self.vmods.iter().enumerate() {
                if mapping[i] == 0 {
                    mapping[i] = conventional_mapping(name);
                }
            }
        }
        let effective = |mods: u32| -> u32 {
            let mut mask = mods & REAL_MODS;
            for (i, m) in mapping.iter().enumerate() {
                if mods & (1 << (8 + i)) != 0 {
                    mask |= m;
                }
            }
            mask
        };

        let types: Vec<KeyType> = types
            .into_iter()
            .map(|t| KeyType {
                mask: effective(t.mods),
                entries: t
                    .entries
                    .iter()
                    .map(|&(mods, level, preserve)| TypeEntry {
                        mask: effective(mods),
                        level,
                        preserve: effective(preserve),
                        active: mods == 0 || effective(mods) != 0,
                    })
                    .collect(),
                name: t.name,
            })
            .collect();

        let mut mods: Vec<(String, u32)> = REAL_MOD_NAMES
            .iter()
            .enumerate()
            .map(|(i, n)| (n.to_string(), 1 << i))
            .collect();
        mods.extend(self.vmods.iter().cloned().zip(mapping.iter().copied()));

        let vmod_mask = |name: &str, fallback: u32| -> u32 {
            match self.vmod_index(name).map(|i| mapping[i]) {
                Some(m) if m != 0 => m,
                _ => fallback,
            }
        };
        let masks = ModMasks {
            shift: SHIFT,
            lock: LOCK,
            ctrl: CONTROL,
            alt: vmod_mask("Alt", MOD1),
            super_: vmod_mask("Super", MOD4),
            num_lock: vmod_mask("NumLock", MOD2),
            level3: vmod_mask("LevelThree", MOD5),
        };

        let mut layout_names = Vec::new();
        for (group, name) in &parsed.group_names {
            if layout_names.len() <= *group {
                layout_names.resize(group + 1, String::new());
            }
            layout_names[*group] = name.clone();
        }

        let keys = keys
            .into_iter()
            .map(|k| {
                k.map(|k| Key {
                    name: k.name,
                    groups: k.groups.into_iter().map(finish_group).collect(),
                    repeats: k.repeats,
                    range: k.range,
                })
            })
            .collect();
        Keymap {
            keys,
            types,
            mods,
            masks,
            layout_names,
            keycodes,
        }
    }

    fn build_types(&self, parsed: &Parsed) -> Vec<TypeBuild> {
        let mut types: Vec<TypeBuild> = Vec::new();
        for def in &parsed.types {
            let mods = self.resolve(&def.mods);
            let mut entries: Vec<(u32, usize, u32)> = Vec::new();
            let mut num_levels = def.named_levels.max(1);
            for (expr, level) in &def.entries {
                let m = self.resolve(expr) & mods;
                num_levels = num_levels.max(level + 1);
                match entries.iter_mut().find(|e| e.0 == m) {
                    Some(e) => e.1 = *level,
                    None => entries.push((m, *level, 0)),
                }
            }
            for (expr, preserve) in &def.preserve {
                let m = self.resolve(expr) & mods;
                let p = self.resolve(preserve) & m;
                match entries.iter_mut().find(|e| e.0 == m) {
                    Some(e) => e.2 = p,
                    None => entries.push((m, 0, p)),
                }
            }
            let build = TypeBuild {
                name: def.name.clone(),
                mods,
                num_levels,
                entries,
            };
            // A later definition of the same type replaces the earlier one.
            match types.iter_mut().find(|t| t.name == def.name) {
                Some(t) => *t = build,
                None => types.push(build),
            }
        }
        if types.is_empty() {
            types.push(TypeBuild {
                name: "ONE_LEVEL".into(),
                mods: 0,
                num_levels: 1,
                entries: Vec::new(),
            });
        }
        types
    }

    fn apply_key_def(
        &self,
        key: &mut KeyBuild,
        def: &parser::KeyDef,
        types: &[TypeBuild],
        type_index: &HashMap<String, usize>,
    ) {
        if let Some(r) = def.repeat {
            key.repeats = r;
            key.explicit_repeat = true;
        }
        if let Some(v) = &def.vmods {
            key.vmodmap = self.resolve(v) & !REAL_MODS;
            key.explicit_vmodmap = true;
        }
        if def.explicit_actions {
            key.explicit_interp = true;
        }
        if let Some(r) = def.range {
            key.range = r;
        }
        let defined = def
            .groups
            .iter()
            .rposition(|g| g.levels.is_some() || g.type_name.is_some() || g.has_actions)
            .map_or(0, |i| i + 1);
        if defined == 0 && def.default_type.is_none() {
            return;
        }
        if key.groups.len() < defined {
            key.groups.resize_with(defined, || GroupBuild {
                ty: 0,
                levels: Vec::new(),
            });
        }
        for (g, gdef) in def.groups.iter().enumerate().take(defined) {
            let old = std::mem::take(&mut key.groups[g].levels);
            let levels = gdef.levels.clone().unwrap_or(old);
            let explicit = gdef.type_name.as_deref().or(def.default_type.as_deref());
            let ty = explicit
                .and_then(|n| type_index.get(n).copied())
                .or_else(|| type_index.get(automatic_type(&levels)).copied())
                .unwrap_or(0);
            let mut levels = levels;
            levels.truncate(types[ty].num_levels);
            key.groups[g] = GroupBuild { ty, levels };
        }
    }

    /// Interprets ordered from most to least specific, as libxkbcommon does.
    fn sorted_interps(&self, parsed: &Parsed) -> Vec<Interp> {
        let mut out: Vec<Interp> = parsed
            .interps
            .iter()
            .map(|d: &InterpDef| Interp {
                sym: d.sym,
                op: d.op,
                mods: self.resolve(&d.mods) & REAL_MODS,
                vmod: d.vmod.as_deref().and_then(|v| self.vmod_index(v)),
                repeat: d.repeat,
                level_one_only: d.level_one_only,
            })
            .collect();
        out.sort_by_key(|i| (i.sym == 0, i.op));
        out
    }

    fn apply_interps(&self, key: &mut KeyBuild, interps: &[Interp], types: &[TypeBuild]) {
        if key.explicit_interp {
            return;
        }
        let mut vmodmap = 0u32;
        for (g, group) in key.groups.iter().enumerate() {
            for level in 0..types[group.ty].num_levels {
                let syms = group.levels.get(level).map_or(&[][..], Vec::as_slice);
                if syms.is_empty() {
                    continue;
                }
                let interp = find_interp(interps, syms, key.modmap, level);
                // Keys repeat when their base level matches no interpret, or
                // one that asks for repeat.
                if g == 0 && level == 0 && !key.explicit_repeat && interp.is_none_or(|i| i.repeat) {
                    key.repeats = true;
                }
                let Some(interp) = interp else { continue };
                if ((g == 0 && level == 0) || !interp.level_one_only)
                    && let Some(v) = interp.vmod
                {
                    vmodmap |= 1 << (8 + v);
                }
            }
        }
        if !key.explicit_vmodmap {
            key.vmodmap = vmodmap;
        }
    }
}

fn finish_group(g: GroupBuild) -> Group {
    let levels = g
        .levels
        .into_iter()
        .map(|syms| {
            let upper = if syms.len() == 1 {
                keysym_to_upper(syms[0])
            } else {
                0
            };
            Level { syms, upper }
        })
        .collect();
    Group { ty: g.ty, levels }
}

struct Interp {
    sym: u32,
    op: MatchOp,
    mods: u32,
    vmod: Option<usize>,
    repeat: bool,
    level_one_only: bool,
}

fn find_interp<'a>(
    interps: &'a [Interp],
    syms: &[u32],
    modmap: u32,
    level: usize,
) -> Option<&'a Interp> {
    if syms.is_empty() {
        return None;
    }
    interps.iter().find(|i| {
        if i.sym != 0 && (syms.len() > 1 || syms[0] != i.sym) {
            return false;
        }
        let mods = if i.level_one_only && level != 0 {
            0
        } else {
            modmap
        };
        match i.op {
            MatchOp::NoneOf => i.mods & mods == 0,
            MatchOp::AnyOfOrNone => mods == 0 || i.mods & mods != 0,
            MatchOp::AnyOf => i.mods & mods != 0,
            MatchOp::AllOf => i.mods & mods == i.mods,
            MatchOp::Exactly => i.mods == mods,
        }
    })
}

/// The key (lowest group, then level, then keycode) carrying `sym` alone.
fn find_key_for_sym(keys: &[Option<KeyBuild>], sym: u32, types: &[TypeBuild]) -> Option<usize> {
    let max_groups = keys
        .iter()
        .flatten()
        .map(|k| k.groups.len())
        .max()
        .unwrap_or(0);
    for g in 0..max_groups {
        let max_levels = keys
            .iter()
            .flatten()
            .filter_map(|k| k.groups.get(g))
            .map(|grp| types[grp.ty].num_levels)
            .max()
            .unwrap_or(0);
        for level in 0..max_levels {
            for (code, key) in keys.iter().enumerate() {
                let Some(group) = key.as_ref().and_then(|k| k.groups.get(g)) else {
                    continue;
                };
                if level < types[group.ty].num_levels
                    && group.levels.get(level).map(Vec::as_slice) == Some(&[sym])
                {
                    return Some(code);
                }
            }
        }
    }
    None
}

/// The type libxkbcommon assigns to a group without an explicit type.
fn automatic_type(levels: &[Vec<u32>]) -> &'static str {
    let sym = |i: usize| levels.get(i).and_then(|l| l.first()).copied().unwrap_or(0);
    let alpha = |a: u32, b: u32| keysym_is_lower(a) && keysym_is_upper(b);
    let keypad = |a: u32, b: u32| keysym_is_keypad(a) || keysym_is_keypad(b);
    match levels.len() {
        0 | 1 => "ONE_LEVEL",
        2 if alpha(sym(0), sym(1)) => "ALPHABETIC",
        2 if keypad(sym(0), sym(1)) => "KEYPAD",
        2 => "TWO_LEVEL",
        3 | 4 if alpha(sym(0), sym(1)) => {
            if alpha(sym(2), sym(3)) {
                "FOUR_LEVEL_ALPHABETIC"
            } else {
                "FOUR_LEVEL_SEMIALPHABETIC"
            }
        }
        3 | 4 if keypad(sym(0), sym(1)) => "FOUR_LEVEL_KEYPAD",
        3 | 4 => "FOUR_LEVEL",
        _ if alpha(sym(0), sym(1)) => {
            if alpha(sym(2), sym(3)) {
                "EIGHT_LEVEL_ALPHABETIC"
            } else {
                "EIGHT_LEVEL_SEMIALPHABETIC"
            }
        }
        _ => "EIGHT_LEVEL",
    }
}

fn conventional_mapping(vmod: &str) -> u32 {
    match vmod {
        "NumLock" => MOD2,
        "Alt" | "Meta" => MOD1,
        "Super" => MOD4,
        "LevelThree" => MOD5,
        "LevelFive" => MOD3,
        _ => 0,
    }
}
