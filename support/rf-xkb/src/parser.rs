//! Lexer and lenient parser for XKB keymap text.
//!
//! The input is normally the fully compiled keymap a compositor sends
//! (`xkb_keymap { xkb_keycodes …; xkb_types …; xkb_compatibility …;
//! xkb_symbols …; };`). The parser keeps only what [`crate::Keymap`] needs and
//! skips every statement it does not understand, so newer keymap syntax
//! degrades gracefully instead of failing outright.

use crate::keysym::{keysym_from_name, utf32_to_keysym};

#[derive(Debug, Clone, PartialEq)]
enum Tok<'a> {
    Word(&'a str),
    Num(i64),
    Str(String),
    Key(&'a str),
    Punct(u8),
}

fn lex(src: &str) -> Vec<Tok<'_>> {
    let b = src.as_bytes();
    let mut out = Vec::with_capacity(src.len() / 4);
    let mut i = 0;
    while i < b.len() {
        let c = b[i];
        match c {
            b'/' if b.get(i + 1) == Some(&b'/') => i = line_end(b, i),
            b'#' => i = line_end(b, i),
            b'/' if b.get(i + 1) == Some(&b'*') => {
                i = find(b, i + 2, b"*/").map_or(b.len(), |p| p + 2);
            }
            b'"' => {
                let (s, next) = lex_string(b, i + 1);
                out.push(Tok::Str(s));
                i = next;
            }
            b'<' => {
                // Key names are short and never span lines.
                let end = b[i + 1..]
                    .iter()
                    .take(64)
                    .position(|&c| c == b'>' || c == b'\n')
                    .map(|p| i + 1 + p);
                match end {
                    Some(e) if b[e] == b'>' => {
                        out.push(Tok::Key(&src[i + 1..e]));
                        i = e + 1;
                    }
                    _ => {
                        out.push(Tok::Punct(b'<'));
                        i += 1;
                    }
                }
            }
            c if c.is_ascii_alphanumeric() || c == b'_' => {
                let start = i;
                while i < b.len() && (b[i].is_ascii_alphanumeric() || b[i] == b'_') {
                    i += 1;
                }
                let word = &src[start..i];
                out.push(classify_word(word));
            }
            c if c.is_ascii_punctuation() => {
                out.push(Tok::Punct(c));
                i += 1;
            }
            _ => i += 1,
        }
    }
    out
}

fn classify_word(word: &str) -> Tok<'_> {
    if let Some(hex) = word.strip_prefix("0x").or_else(|| word.strip_prefix("0X")) {
        if !hex.is_empty()
            && hex.bytes().all(|c| c.is_ascii_hexdigit())
            && let Ok(v) = i64::from_str_radix(hex, 16)
        {
            return Tok::Num(v);
        }
    } else if word.bytes().all(|c| c.is_ascii_digit())
        && let Ok(v) = word.parse()
    {
        return Tok::Num(v);
    }
    Tok::Word(word)
}

fn line_end(b: &[u8], from: usize) -> usize {
    b[from..]
        .iter()
        .position(|&c| c == b'\n')
        .map_or(b.len(), |p| from + p)
}

fn find(b: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    b.get(from..)?
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

/// Lexes a string body starting after the opening quote; returns the string
/// and the index after the closing quote.
fn lex_string(b: &[u8], mut i: usize) -> (String, usize) {
    let mut out = Vec::new();
    while i < b.len() {
        let c = b[i];
        i += 1;
        match c {
            b'"' => break,
            b'\\' if i < b.len() => {
                let e = b[i];
                i += 1;
                match e {
                    b'n' => out.push(b'\n'),
                    b't' => out.push(b'\t'),
                    b'r' => out.push(b'\r'),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'v' => out.push(0x0b),
                    b'e' => out.push(0x1b),
                    b'0'..=b'7' => {
                        let mut v = u32::from(e - b'0');
                        for _ in 0..2 {
                            match b.get(i) {
                                Some(&d @ b'0'..=b'7') => {
                                    v = v * 8 + u32::from(d - b'0');
                                    i += 1;
                                }
                                _ => break,
                            }
                        }
                        out.push(v as u8);
                    }
                    other => out.push(other),
                }
            }
            c => out.push(c),
        }
    }
    (String::from_utf8_lossy(&out).into_owned(), i)
}

/// A modifier expression whose names are resolved once every
/// `virtual_modifiers` declaration has been seen.
#[derive(Debug, Clone, Default, PartialEq)]
pub(crate) struct ModExpr {
    pub names: Vec<String>,
    /// Bits given numerically, in modifier-index space.
    pub raw: u32,
}

impl ModExpr {
    fn all_real() -> Self {
        ModExpr {
            names: Vec::new(),
            raw: 0xff,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub(crate) struct TypeDef {
    pub name: String,
    pub mods: ModExpr,
    pub entries: Vec<(ModExpr, usize)>,
    pub preserve: Vec<(ModExpr, ModExpr)>,
    pub named_levels: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum MatchOp {
    Exactly,
    AllOf,
    NoneOf,
    AnyOf,
    AnyOfOrNone,
}

#[derive(Debug, Clone)]
pub(crate) struct InterpDef {
    /// 0 matches any keysym.
    pub sym: u32,
    pub op: MatchOp,
    pub mods: ModExpr,
    pub vmod: Option<String>,
    pub repeat: bool,
    pub level_one_only: bool,
}

impl Default for InterpDef {
    fn default() -> Self {
        InterpDef {
            sym: 0,
            op: MatchOp::AnyOfOrNone,
            mods: ModExpr::all_real(),
            vmod: None,
            repeat: false,
            level_one_only: false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(crate) enum RangeAction {
    #[default]
    Wrap,
    Saturate,
    Redirect(u32),
}

#[derive(Debug, Clone, Default)]
pub(crate) struct GroupDef {
    pub levels: Option<Vec<Vec<u32>>>,
    pub type_name: Option<String>,
    pub has_actions: bool,
}

#[derive(Debug, Clone, Default)]
pub(crate) struct KeyDef {
    pub name: String,
    pub groups: Vec<GroupDef>,
    pub default_type: Option<String>,
    pub repeat: Option<bool>,
    pub vmods: Option<ModExpr>,
    pub explicit_actions: bool,
    pub range: Option<RangeAction>,
}

impl KeyDef {
    fn group_mut(&mut self, index: usize) -> &mut GroupDef {
        if self.groups.len() <= index {
            self.groups.resize_with(index + 1, GroupDef::default);
        }
        &mut self.groups[index]
    }
}

#[derive(Debug, Clone)]
pub(crate) enum ModMapItem {
    Key(String),
    Sym(u32),
}

#[derive(Debug, Default)]
pub(crate) struct Parsed {
    pub keycodes: Vec<(String, u32)>,
    pub aliases: Vec<(String, String)>,
    pub vmods: Vec<(String, Option<ModExpr>)>,
    pub types: Vec<TypeDef>,
    pub interps: Vec<InterpDef>,
    pub keys: Vec<KeyDef>,
    pub modmaps: Vec<(String, Vec<ModMapItem>)>,
    pub group_names: Vec<(usize, String)>,
}

#[derive(Clone, Copy, PartialEq)]
enum Section {
    Keycodes,
    Types,
    Compat,
    Symbols,
    Other,
}

/// Maximum nesting of `xkb_keymap`-like blocks, a guard against hostile input.
const MAX_DEPTH: u32 = 8;

pub(crate) fn parse(src: &str) -> Parsed {
    let mut p = Parser {
        toks: lex(src),
        i: 0,
        depth: 0,
        interp_default: InterpDef::default(),
    };
    let mut out = Parsed::default();
    p.items(&mut out, false);
    out
}

struct Parser<'a> {
    toks: Vec<Tok<'a>>,
    i: usize,
    depth: u32,
    /// Changed by `interpret.field = value;` statements.
    interp_default: InterpDef,
}

fn eq_ic(a: &str, b: &str) -> bool {
    a.eq_ignore_ascii_case(b)
}

impl<'a> Parser<'a> {
    fn peek(&self) -> Option<&Tok<'a>> {
        self.toks.get(self.i)
    }

    fn peek_at(&self, n: usize) -> Option<&Tok<'a>> {
        self.toks.get(self.i + n)
    }

    fn bump(&mut self) -> Option<Tok<'a>> {
        let t = self.toks.get(self.i).cloned();
        if t.is_some() {
            self.i += 1;
        }
        t
    }

    fn is_punct(&self, c: u8) -> bool {
        self.peek() == Some(&Tok::Punct(c))
    }

    fn eat(&mut self, c: u8) -> bool {
        if self.is_punct(c) {
            self.i += 1;
            true
        } else {
            false
        }
    }

    fn expect(&mut self, c: u8) -> Option<()> {
        self.eat(c).then_some(())
    }

    fn word(&mut self) -> Option<&'a str> {
        match self.peek() {
            Some(&Tok::Word(w)) => {
                self.i += 1;
                Some(w)
            }
            _ => None,
        }
    }

    fn string(&mut self) -> Option<String> {
        match self.bump()? {
            Tok::Str(s) => Some(s),
            _ => None,
        }
    }

    fn number(&mut self) -> Option<i64> {
        let negative = self.eat(b'-');
        match self.bump()? {
            Tok::Num(n) => Some(if negative { -n } else { n }),
            _ => None,
        }
    }

    /// Consumes one token, or a whole bracketed group.
    fn skip_balanced(&mut self) {
        let mut depth = 0usize;
        while let Some(t) = self.bump() {
            match t {
                Tok::Punct(b'{' | b'[' | b'(') => depth += 1,
                Tok::Punct(b'}' | b']' | b')') => depth = depth.saturating_sub(1),
                _ => {}
            }
            if depth == 0 {
                return;
            }
        }
    }

    /// Skips to the end of the current statement: past the next `;` at this
    /// nesting level, or up to (not past) an unmatched `}`.
    fn skip_statement(&mut self) {
        while let Some(t) = self.peek() {
            match t {
                Tok::Punct(b';') => {
                    self.i += 1;
                    return;
                }
                Tok::Punct(b'}') => return,
                Tok::Punct(b'{' | b'[' | b'(') => self.skip_balanced(),
                _ => self.i += 1,
            }
        }
    }

    /// Skips to the end of a key-body item: up to the next `,` or `}`.
    fn skip_item(&mut self) {
        while let Some(t) = self.peek() {
            match t {
                Tok::Punct(b',' | b'}' | b';') => return,
                Tok::Punct(b'{' | b'[' | b'(') => self.skip_balanced(),
                _ => self.i += 1,
            }
        }
    }

    /// Runs `f`; if it fails, rewinds and skips the statement instead.
    fn statement(&mut self, out: &mut Parsed, f: fn(&mut Self, &mut Parsed) -> Option<()>) {
        let start = self.i;
        if f(self, out).is_none() {
            self.i = start;
            self.skip_statement();
            if self.i == start && !self.is_punct(b'}') {
                self.i += 1;
            }
        }
    }

    fn items(&mut self, out: &mut Parsed, in_block: bool) {
        while let Some(tok) = self.peek() {
            match tok {
                Tok::Punct(b'}') if in_block => return,
                Tok::Word(w) => {
                    let w = w.to_ascii_lowercase();
                    match w.as_str() {
                        "partial" | "default" | "hidden" | "alphanumeric_keys"
                        | "modifier_keys" | "keypad_keys" | "function_keys" | "alternate_group" => {
                            self.i += 1
                        }
                        "xkb_keymap" | "xkb_semantics" | "xkb_layout" => {
                            self.i += 1;
                            if matches!(self.peek(), Some(Tok::Str(_))) {
                                self.i += 1;
                            }
                            if self.eat(b'{') && self.depth < MAX_DEPTH {
                                self.depth += 1;
                                self.items(out, true);
                                self.depth -= 1;
                                self.eat(b'}');
                                self.eat(b';');
                            } else {
                                self.skip_statement();
                            }
                        }
                        "xkb_keycodes" => self.section(out, Section::Keycodes),
                        "xkb_types" => self.section(out, Section::Types),
                        "xkb_compatibility"
                        | "xkb_compatibility_map"
                        | "xkb_compat"
                        | "xkb_compat_map" => self.section(out, Section::Compat),
                        "xkb_symbols" => self.section(out, Section::Symbols),
                        _ => self.section(out, Section::Other),
                    }
                }
                _ => {
                    self.i += 1;
                }
            }
        }
    }

    fn section(&mut self, out: &mut Parsed, kind: Section) {
        self.i += 1; // the section keyword
        if matches!(self.peek(), Some(Tok::Str(_))) {
            self.i += 1;
        }
        if !self.eat(b'{') {
            self.skip_statement();
            return;
        }
        loop {
            match self.peek() {
                None => return,
                Some(Tok::Punct(b'}')) => {
                    self.i += 1;
                    self.eat(b';');
                    return;
                }
                Some(Tok::Punct(b';')) => self.i += 1,
                Some(_) => {
                    // Merge modes only matter when combining source files.
                    while let Some(Tok::Word(w)) = self.peek() {
                        if ["augment", "override", "replace", "alternate"]
                            .iter()
                            .any(|m| eq_ic(w, m))
                        {
                            self.i += 1;
                        } else {
                            break;
                        }
                    }
                    match kind {
                        Section::Keycodes => self.statement(out, Self::keycodes_stmt),
                        Section::Types => self.statement(out, Self::types_stmt),
                        Section::Compat => self.statement(out, Self::compat_stmt),
                        Section::Symbols => self.statement(out, Self::symbols_stmt),
                        Section::Other => self.statement(out, |_, _| None),
                    }
                }
            }
        }
    }

    // ---- xkb_keycodes ------------------------------------------------------

    fn keycodes_stmt(&mut self, out: &mut Parsed) -> Option<()> {
        match self.bump()? {
            Tok::Key(name) => {
                self.expect(b'=')?;
                let code = u32::try_from(self.number()?).ok()?;
                self.expect(b';')?;
                out.keycodes.push((name.to_string(), code));
            }
            Tok::Word(w) if eq_ic(w, "alias") => {
                let Tok::Key(alias) = self.bump()? else {
                    return None;
                };
                self.expect(b'=')?;
                let Tok::Key(real) = self.bump()? else {
                    return None;
                };
                self.expect(b';')?;
                out.aliases.push((alias.to_string(), real.to_string()));
            }
            _ => return None,
        }
        Some(())
    }

    // ---- shared pieces -----------------------------------------------------

    fn vmod_decls(&mut self, out: &mut Parsed) -> Option<()> {
        loop {
            let name = self.word()?;
            let mapping = if self.eat(b'=') {
                Some(self.mod_expr()?)
            } else {
                None
            };
            out.vmods.push((name.to_string(), mapping));
            if self.eat(b';') {
                return Some(());
            }
            self.expect(b',')?;
        }
    }

    fn mod_expr(&mut self) -> Option<ModExpr> {
        let mut e = ModExpr::default();
        loop {
            match self.bump()? {
                Tok::Word(w) => e.names.push(w.to_string()),
                Tok::Num(n) => e.raw |= u32::try_from(n).ok()?,
                Tok::Punct(b'(') => {
                    let inner = self.mod_expr()?;
                    self.expect(b')')?;
                    e.names.extend(inner.names);
                    e.raw |= inner.raw;
                }
                _ => return None,
            }
            if !(self.eat(b'+') || self.eat(b'|')) {
                return Some(e);
            }
        }
    }

    /// `Level3`, `level3` or `3` → 2.
    fn level(&mut self) -> Option<usize> {
        index_value(self.bump()?, "level")
    }

    /// `Group2`, `group2` or `2` → 1.
    fn group(&mut self) -> Option<usize> {
        index_value(self.bump()?, "group")
    }

    fn boolean(&mut self) -> Option<bool> {
        let w = self.word()?;
        ["true", "yes", "on"]
            .iter()
            .any(|t| eq_ic(w, t))
            .then_some(true)
            .or_else(|| {
                ["false", "no", "off"]
                    .iter()
                    .any(|f| eq_ic(w, f))
                    .then_some(false)
            })
    }

    /// A keysym in a symbols list or interpret statement.
    fn keysym(&mut self) -> Option<u32> {
        match self.bump()? {
            Tok::Word(w) => Some(resolve_keysym(w)),
            Tok::Num(n) if (0..10).contains(&n) => Some(0x30 + n as u32),
            Tok::Num(n) => u32::try_from(n).ok(),
            _ => None,
        }
    }

    // ---- xkb_types ---------------------------------------------------------

    fn types_stmt(&mut self, out: &mut Parsed) -> Option<()> {
        let w = self.word()?;
        if eq_ic(w, "virtual_modifiers") {
            return self.vmod_decls(out);
        }
        if !eq_ic(w, "type") {
            return None;
        }
        let mut def = TypeDef {
            name: self.string()?,
            ..TypeDef::default()
        };
        self.expect(b'{')?;
        loop {
            match self.peek()? {
                Tok::Punct(b'}') => {
                    self.i += 1;
                    break;
                }
                Tok::Punct(b';') => self.i += 1,
                _ => {
                    let start = self.i;
                    if self.type_field(&mut def).is_none() {
                        self.i = start;
                        self.skip_statement();
                        if self.i == start {
                            return None;
                        }
                    }
                }
            }
        }
        self.eat(b';');
        out.types.push(def);
        Some(())
    }

    fn type_field(&mut self, def: &mut TypeDef) -> Option<()> {
        let field = self.word()?.to_ascii_lowercase();
        match field.as_str() {
            "modifiers" => {
                self.expect(b'=')?;
                def.mods = self.mod_expr()?;
            }
            "map" => {
                self.expect(b'[')?;
                let mods = self.mod_expr()?;
                self.expect(b']')?;
                self.expect(b'=')?;
                let level = self.level()?;
                def.entries.push((mods, level));
            }
            "preserve" => {
                self.expect(b'[')?;
                let mods = self.mod_expr()?;
                self.expect(b']')?;
                self.expect(b'=')?;
                let preserve = self.mod_expr()?;
                def.preserve.push((mods, preserve));
            }
            "level_name" | "levelname" => {
                self.expect(b'[')?;
                let level = self.level()?;
                self.expect(b']')?;
                self.expect(b'=')?;
                self.string()?;
                def.named_levels = def.named_levels.max(level + 1);
            }
            _ => return None,
        }
        self.expect(b';')
    }

    // ---- xkb_compatibility -------------------------------------------------

    fn compat_stmt(&mut self, out: &mut Parsed) -> Option<()> {
        let w = self.word()?;
        if eq_ic(w, "virtual_modifiers") {
            return self.vmod_decls(out);
        }
        if !eq_ic(w, "interpret") {
            return None; // indicators, group compat maps, defaults of other kinds
        }
        if self.eat(b'.') {
            // `interpret.repeat= False;` changes the default for later statements.
            let mut defaults = self.interp_default.clone();
            self.interp_field(&mut defaults)?;
            self.interp_default = defaults;
            return Some(());
        }
        let sym = self.keysym()?;
        let (op, mods) = if self.eat(b'+') {
            self.interp_predicate()?
        } else {
            (MatchOp::AnyOfOrNone, ModExpr::all_real())
        };
        let mut def = InterpDef {
            sym,
            op,
            mods,
            ..self.interp_default.clone()
        };
        self.expect(b'{')?;
        loop {
            match self.peek()? {
                Tok::Punct(b'}') => {
                    self.i += 1;
                    break;
                }
                Tok::Punct(b';') => self.i += 1,
                _ => {
                    let start = self.i;
                    if self.interp_field(&mut def).is_none() {
                        self.i = start;
                        self.skip_statement();
                        if self.i == start {
                            return None;
                        }
                    }
                }
            }
        }
        self.eat(b';');
        out.interps.push(def);
        Some(())
    }

    fn interp_predicate(&mut self) -> Option<(MatchOp, ModExpr)> {
        if let (Some(Tok::Word(w)), Some(Tok::Punct(b'('))) = (self.peek(), self.peek_at(1)) {
            let op = match w.to_ascii_lowercase().as_str() {
                "noneof" => MatchOp::NoneOf,
                "anyofornone" => MatchOp::AnyOfOrNone,
                "anyof" => MatchOp::AnyOf,
                "allof" => MatchOp::AllOf,
                "exactly" => MatchOp::Exactly,
                _ => return None,
            };
            self.i += 2;
            let mods = self.mod_expr()?;
            self.expect(b')')?;
            return Some((op, mods));
        }
        if let Some(Tok::Word(w)) = self.peek()
            && eq_ic(w, "any")
        {
            self.i += 1;
            return Some((MatchOp::AnyOf, ModExpr::all_real()));
        }
        Some((MatchOp::Exactly, self.mod_expr()?))
    }

    fn interp_field(&mut self, def: &mut InterpDef) -> Option<()> {
        let field = self.word()?.to_ascii_lowercase();
        match field.as_str() {
            "usemodmapmods" | "usemodmap" => {
                self.expect(b'=')?;
                let v = self.word()?.to_ascii_lowercase();
                def.level_one_only = matches!(v.as_str(), "level1" | "levelone" | "level_one");
            }
            "virtualmodifier" | "virtualmod" => {
                self.expect(b'=')?;
                def.vmod = Some(self.word()?.to_string());
            }
            "repeat" => {
                self.expect(b'=')?;
                def.repeat = self.boolean()?;
            }
            _ => return None,
        }
        self.expect(b';')
    }

    // ---- xkb_symbols -------------------------------------------------------

    fn symbols_stmt(&mut self, out: &mut Parsed) -> Option<()> {
        let w = self.word()?.to_ascii_lowercase();
        match w.as_str() {
            "key" => self.key_def(out),
            "modifier_map" | "mod_map" | "modmap" => {
                let modifier = self.word()?.to_string();
                self.expect(b'{')?;
                let mut items = Vec::new();
                loop {
                    match self.bump()? {
                        Tok::Punct(b'}') => break,
                        Tok::Punct(b',') => {}
                        Tok::Key(k) => items.push(ModMapItem::Key(k.to_string())),
                        Tok::Word(w) => items.push(ModMapItem::Sym(resolve_keysym(w))),
                        Tok::Num(n) if (0..10).contains(&n) => {
                            items.push(ModMapItem::Sym(0x30 + n as u32))
                        }
                        _ => return None,
                    }
                }
                self.eat(b';');
                out.modmaps.push((modifier, items));
                Some(())
            }
            "name" => {
                self.expect(b'[')?;
                let group = self.group()?;
                self.expect(b']')?;
                self.expect(b'=')?;
                let name = self.string()?;
                self.expect(b';')?;
                out.group_names.push((group, name));
                Some(())
            }
            "virtual_modifiers" => self.vmod_decls(out),
            _ => None,
        }
    }

    fn key_def(&mut self, out: &mut Parsed) -> Option<()> {
        let Tok::Key(name) = self.bump()? else {
            return None;
        };
        self.expect(b'{')?;
        let mut def = KeyDef {
            name: name.to_string(),
            ..KeyDef::default()
        };
        let mut next_group = 0usize;
        loop {
            match self.peek()? {
                Tok::Punct(b'}') => {
                    self.i += 1;
                    break;
                }
                Tok::Punct(b',') => self.i += 1,
                Tok::Punct(b'[') => {
                    let levels = self.sym_list()?;
                    def.group_mut(next_group).levels = Some(levels);
                    next_group += 1;
                }
                Tok::Punct(b';') => return None,
                _ => {
                    let start = self.i;
                    if self.key_field(&mut def, &mut next_group).is_none() {
                        self.i = start;
                        self.skip_item();
                        if self.i == start {
                            return None;
                        }
                    }
                }
            }
        }
        self.eat(b';');
        out.keys.push(def);
        Some(())
    }

    /// An optional `[GroupN]` index.
    fn opt_group_index(&mut self) -> Option<Option<usize>> {
        if self.eat(b'[') {
            let g = self.group()?;
            self.expect(b']')?;
            Some(Some(g))
        } else {
            Some(None)
        }
    }

    fn key_field(&mut self, def: &mut KeyDef, next_group: &mut usize) -> Option<()> {
        let negated = self.eat(b'!');
        let field = self.word()?.to_ascii_lowercase();
        match field.as_str() {
            "symbols" => {
                let index = self.opt_group_index()?;
                self.expect(b'=')?;
                let levels = self.sym_list()?;
                let g = index.unwrap_or(*next_group);
                *next_group = (*next_group).max(g + 1);
                def.group_mut(g).levels = Some(levels);
            }
            "actions" => {
                let index = self.opt_group_index()?;
                self.expect(b'=')?;
                if !self.is_punct(b'[') {
                    return None;
                }
                self.skip_balanced();
                def.group_mut(index.unwrap_or(0)).has_actions = true;
                def.explicit_actions = true;
            }
            "type" => {
                let index = self.opt_group_index()?;
                self.expect(b'=')?;
                let name = self.string()?;
                match index {
                    Some(g) => def.group_mut(g).type_name = Some(name),
                    None => def.default_type = Some(name),
                }
            }
            "repeat" | "repeats" | "autorepeat" => {
                def.repeat = Some(if self.eat(b'=') {
                    match self.peek()? {
                        Tok::Word(w) if eq_ic(w, "default") => {
                            self.i += 1;
                            return Some(());
                        }
                        _ => self.boolean()?,
                    }
                } else {
                    !negated
                });
            }
            "vmods" | "virtualmods" | "virtualmodifiers" => {
                self.expect(b'=')?;
                def.vmods = Some(self.mod_expr()?);
            }
            "groupswrap" | "wrapgroups" => def.range = Some(RangeAction::Wrap),
            "groupsclamp" | "clampgroups" => def.range = Some(RangeAction::Saturate),
            "groupsredirect" | "redirectgroups" => {
                self.expect(b'=')?;
                def.range = Some(RangeAction::Redirect(self.group()? as u32));
            }
            _ => return None,
        }
        Some(())
    }

    /// `[ a, A, {b, c}, NoSymbol ]` → per-level keysym lists.
    fn sym_list(&mut self) -> Option<Vec<Vec<u32>>> {
        self.expect(b'[')?;
        let mut levels = Vec::new();
        if self.eat(b']') {
            return Some(levels);
        }
        loop {
            let mut syms = Vec::new();
            if self.eat(b'{') {
                loop {
                    if self.eat(b'}') {
                        break;
                    }
                    if self.eat(b',') {
                        continue;
                    }
                    self.sym_or_string(&mut syms)?;
                }
            } else {
                self.sym_or_string(&mut syms)?;
            }
            levels.push(syms);
            if self.eat(b']') {
                return Some(levels);
            }
            self.expect(b',')?;
        }
    }

    fn sym_or_string(&mut self, syms: &mut Vec<u32>) -> Option<()> {
        if let Some(Tok::Str(s)) = self.peek() {
            // Newer keymaps may spell a level as the text it types.
            syms.extend(
                s.chars()
                    .map(|c| utf32_to_keysym(c as u32))
                    .filter(|&s| s != 0),
            );
            self.i += 1;
            return Some(());
        }
        let sym = self.keysym()?;
        if sym != 0 {
            syms.push(sym);
        }
        Some(())
    }
}

fn index_value(tok: Tok<'_>, prefix: &str) -> Option<usize> {
    let n = match tok {
        Tok::Num(n) => n,
        Tok::Word(w) => {
            let digits = w.get(prefix.len()..)?;
            if !w.get(..prefix.len())?.eq_ignore_ascii_case(prefix) {
                return None;
            }
            digits.parse::<i64>().ok()?
        }
        _ => return None,
    };
    usize::try_from(n)
        .ok()
        .filter(|&n| (1..=64).contains(&n))
        .map(|n| n - 1)
}

/// Resolves a keysym name the way the XKB parser does: `Any`/`NoSymbol`
/// mean no symbol, `None`/`VoidSymbol` the void symbol, unknown names none.
fn resolve_keysym(name: &str) -> u32 {
    if eq_ic(name, "any") || eq_ic(name, "nosymbol") {
        return 0;
    }
    if eq_ic(name, "none") || eq_ic(name, "voidsymbol") {
        return 0x00ff_ffff;
    }
    keysym_from_name(name).unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lexes_the_usual_tokens() {
        let toks = lex(
            "key <AE01> { [ 1, exclam ] }; // comment\n/* block */ \"a\\\"b\" 0x4000 3270_Attn",
        );
        assert_eq!(toks[0], Tok::Word("key"));
        assert_eq!(toks[1], Tok::Key("AE01"));
        assert_eq!(toks[4], Tok::Num(1));
        assert_eq!(toks[6], Tok::Word("exclam"));
        assert!(toks.contains(&Tok::Str("a\"b".into())));
        assert!(toks.contains(&Tok::Num(0x4000)));
        assert!(toks.contains(&Tok::Word("3270_Attn")));
    }

    #[test]
    fn survives_garbage() {
        for src in [
            "",
            "{{{{",
            "xkb_keymap { xkb_symbols { key <A> { [ ",
            "}}};;",
            "key <",
            "\"unterminated",
        ] {
            let _ = parse(src);
        }
    }
}
