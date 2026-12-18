//! Pair kerning from the `GPOS` table (with a legacy `kern` fallback).
//!
//! Only horizontal pair adjustment is modelled: the lookups reached through
//! the `kern` feature of the default (DFLT/latn) language systems are
//! collected once, and each query walks their PairPos subtables with binary
//! searches over the raw table data — no per-pair tables are built.

use crate::reader::{i16_at, u16_at, u32_at};

const MAX_LOOKUPS: usize = 512;
const MAX_SUBTABLES: usize = 4096;

#[derive(Debug, Default)]
pub(crate) struct Kerning {
    /// For each kerning lookup, in LookupList order: offsets of its PairPos
    /// subtables within the GPOS table.
    lookups: Vec<Vec<u32>>,
    /// Legacy `kern` format-0 subtables: (offset of the pair array within the
    /// `kern` table, number of pairs).
    legacy: Vec<(u32, u32)>,
}

impl Kerning {
    pub(crate) fn build(gpos: Option<&[u8]>, kern: Option<&[u8]>) -> Kerning {
        let lookups = gpos.and_then(gpos_lookups).unwrap_or_default();
        let legacy = if lookups.is_empty() {
            kern.and_then(legacy_subtables).unwrap_or_default()
        } else {
            Vec::new()
        };
        Kerning { lookups, legacy }
    }

    /// The horizontal adjustment between glyphs `left` and `right`, in font units.
    pub(crate) fn get(&self, gpos: &[u8], kern: &[u8], left: u16, right: u16) -> i32 {
        if !self.lookups.is_empty() {
            let mut total = 0i32;
            for lookup in &self.lookups {
                // Within a lookup the first subtable that applies wins.
                for &st in lookup {
                    if let Some(v) = pair_pos(gpos, st as usize, left, right) {
                        total += v;
                        break;
                    }
                }
            }
            return total;
        }
        let key = (left as u32) << 16 | right as u32;
        let mut total = 0i32;
        for &(pairs, count) in &self.legacy {
            let (mut lo, mut hi) = (0usize, count as usize);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let rec = pairs as usize + 6 * mid;
                let Some(k) = u32_at(kern, rec) else { break };
                if k < key {
                    lo = mid + 1;
                } else if k > key {
                    hi = mid;
                } else {
                    total += i16_at(kern, rec + 4).unwrap_or(0) as i32;
                    break;
                }
            }
        }
        total
    }
}

fn tag_at(d: &[u8], off: usize) -> Option<&[u8]> {
    d.get(off..off.checked_add(4)?)
}

/// Collects the PairPos subtables of the lookups behind the `kern` feature.
fn gpos_lookups(d: &[u8]) -> Option<Vec<Vec<u32>>> {
    let script_list = u16_at(d, 4)? as usize;
    let feature_list = u16_at(d, 6)? as usize;
    let lookup_list = u16_at(d, 8)? as usize;

    // Feature indices of the default language systems of DFLT and latn.
    let mut features = Vec::new();
    let scripts = u16_at(d, script_list)? as usize;
    for i in 0..scripts {
        let rec = script_list + 2 + 6 * i;
        let tag = tag_at(d, rec)?;
        if tag != b"DFLT" && tag != b"latn" {
            continue;
        }
        let script = script_list + u16_at(d, rec + 4)? as usize;
        let default_lang = u16_at(d, script)? as usize;
        if default_lang == 0 {
            continue;
        }
        let lang = script + default_lang;
        let required = u16_at(d, lang + 2)?;
        if required != 0xFFFF {
            features.push(required);
        }
        let count = u16_at(d, lang + 4)? as usize;
        for k in 0..count {
            features.push(u16_at(d, lang + 6 + 2 * k)?);
        }
    }
    let feature_count = u16_at(d, feature_list)? as usize;
    let is_kern = |fi: usize| -> Option<usize> {
        let rec = feature_list + 2 + 6 * fi;
        (tag_at(d, rec)? == b"kern").then_some(feature_list + u16_at(d, rec + 4)? as usize)
    };
    let mut kern_features: Vec<usize> = features
        .iter()
        .filter_map(|&fi| is_kern(fi as usize))
        .collect();
    if kern_features.is_empty() {
        // No DFLT/latn language system mentions kerning: use every `kern`
        // feature, whatever script it belongs to.
        kern_features = (0..feature_count).filter_map(is_kern).collect();
    }

    let mut lookup_indices = Vec::new();
    for feature in kern_features {
        let count = u16_at(d, feature + 2)? as usize;
        for k in 0..count {
            lookup_indices.push(u16_at(d, feature + 4 + 2 * k)?);
        }
    }
    lookup_indices.sort_unstable();
    lookup_indices.dedup();
    lookup_indices.truncate(MAX_LOOKUPS);

    let lookup_count = u16_at(d, lookup_list)?;
    let mut lookups = Vec::new();
    let mut total_subtables = 0;
    for li in lookup_indices {
        if li >= lookup_count {
            continue;
        }
        let lookup = lookup_list + u16_at(d, lookup_list + 2 + 2 * li as usize)? as usize;
        let kind = u16_at(d, lookup)?;
        let count = u16_at(d, lookup + 4)? as usize;
        let mut subtables = Vec::new();
        for k in 0..count {
            if total_subtables >= MAX_SUBTABLES {
                break;
            }
            let Some(rel) = u16_at(d, lookup + 6 + 2 * k) else {
                break;
            };
            let mut st = lookup + rel as usize;
            let st_kind = if kind == 9 {
                // Extension lookups point at their real subtable with a
                // 32-bit offset.
                let Some(ext_kind) = u16_at(d, st + 2) else {
                    continue;
                };
                let Some(ext_off) = u32_at(d, st + 4) else {
                    continue;
                };
                st += ext_off as usize;
                ext_kind
            } else {
                kind
            };
            if st_kind != 2 || !matches!(u16_at(d, st), Some(1 | 2)) || st > u32::MAX as usize {
                continue;
            }
            subtables.push(st as u32);
            total_subtables += 1;
        }
        if !subtables.is_empty() {
            lookups.push(subtables);
        }
    }
    Some(lookups)
}

/// Size in bytes of a ValueRecord with the given ValueFormat.
fn value_size(format: u16) -> usize {
    2 * (format & 0xFF).count_ones() as usize
}

/// The XAdvance field of a ValueRecord at `pos`, if present.
fn x_advance(d: &[u8], format: u16, pos: usize) -> i32 {
    if format & 0x0004 == 0 {
        return 0;
    }
    // XAdvance follows XPlacement and YPlacement when those are present.
    let skip = 2 * (format & 0x0003).count_ones() as usize;
    i16_at(d, pos + skip).unwrap_or(0) as i32
}

/// The XPlacement field of a ValueRecord at `pos`, if present.
fn x_placement(d: &[u8], format: u16, pos: usize) -> i32 {
    if format & 0x0001 == 0 {
        0
    } else {
        i16_at(d, pos).unwrap_or(0) as i32
    }
}

/// Applies one PairPos subtable to the pair. `None` when it does not apply,
/// so the next subtable of the lookup gets a chance.
fn pair_pos(d: &[u8], st: usize, left: u16, right: u16) -> Option<i32> {
    let format = u16_at(d, st)?;
    let coverage = st + u16_at(d, st + 2)? as usize;
    let vf1 = u16_at(d, st + 4)?;
    let vf2 = u16_at(d, st + 6)?;
    let cov = coverage_index(d, coverage, left)?;
    let (s1, s2) = (value_size(vf1), value_size(vf2));
    // Adjust the first glyph's advance, and count the second glyph's
    // placement shift too since we have no separate positioning.
    let value = |rec: usize| x_advance(d, vf1, rec) + x_placement(d, vf2, rec + s1);
    match format {
        1 => {
            let sets = u16_at(d, st + 8)? as usize;
            if cov >= sets {
                return None;
            }
            let set = st + u16_at(d, st + 10 + 2 * cov)? as usize;
            let count = u16_at(d, set)? as usize;
            let rec_size = 2 + s1 + s2;
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let rec = set + 2 + rec_size * mid;
                let second = u16_at(d, rec)?;
                if second < right {
                    lo = mid + 1;
                } else if second > right {
                    hi = mid;
                } else {
                    return Some(value(rec + 2));
                }
            }
            None
        }
        2 => {
            let class_def1 = st + u16_at(d, st + 8)? as usize;
            let class_def2 = st + u16_at(d, st + 10)? as usize;
            let class1_count = u16_at(d, st + 12)? as usize;
            let class2_count = u16_at(d, st + 14)? as usize;
            let c1 = class_of(d, class_def1, left);
            let c2 = class_of(d, class_def2, right);
            if c1 >= class1_count || c2 >= class2_count {
                return None;
            }
            let rec = st + 16 + (c1 * class2_count + c2) * (s1 + s2);
            Some(value(rec))
        }
        _ => None,
    }
}

/// Index of `glyph` in a Coverage table, if covered.
fn coverage_index(d: &[u8], cov: usize, glyph: u16) -> Option<usize> {
    let format = u16_at(d, cov)?;
    let count = u16_at(d, cov + 2)? as usize;
    match format {
        1 => {
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = u16_at(d, cov + 4 + 2 * mid)?;
                if g < glyph {
                    lo = mid + 1;
                } else if g > glyph {
                    hi = mid;
                } else {
                    return Some(mid);
                }
            }
            None
        }
        2 => {
            let (mut lo, mut hi) = (0usize, count);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let rec = cov + 4 + 6 * mid;
                let start = u16_at(d, rec)?;
                let end = u16_at(d, rec + 2)?;
                if glyph < start {
                    hi = mid;
                } else if glyph > end {
                    lo = mid + 1;
                } else {
                    return Some(u16_at(d, rec + 4)? as usize + (glyph - start) as usize);
                }
            }
            None
        }
        _ => None,
    }
}

/// Class of `glyph` in a ClassDef table; unlisted glyphs are class 0.
fn class_of(d: &[u8], cd: usize, glyph: u16) -> usize {
    let lookup = || -> Option<usize> {
        match u16_at(d, cd)? {
            1 => {
                let start = u16_at(d, cd + 2)?;
                let count = u16_at(d, cd + 4)?;
                if glyph < start || glyph - start >= count {
                    return Some(0);
                }
                Some(u16_at(d, cd + 6 + 2 * (glyph - start) as usize)? as usize)
            }
            2 => {
                let count = u16_at(d, cd + 2)? as usize;
                let (mut lo, mut hi) = (0usize, count);
                while lo < hi {
                    let mid = (lo + hi) / 2;
                    let rec = cd + 4 + 6 * mid;
                    let start = u16_at(d, rec)?;
                    let end = u16_at(d, rec + 2)?;
                    if glyph < start {
                        hi = mid;
                    } else if glyph > end {
                        lo = mid + 1;
                    } else {
                        return Some(u16_at(d, rec + 4)? as usize);
                    }
                }
                Some(0)
            }
            _ => Some(0),
        }
    };
    lookup().unwrap_or(0)
}

/// Format-0 horizontal subtables of an OpenType (v0) or Apple (v1) `kern` table.
fn legacy_subtables(d: &[u8]) -> Option<Vec<(u32, u32)>> {
    let mut out = Vec::new();
    if u16_at(d, 0)? == 0 {
        let count = u16_at(d, 2)? as usize;
        let mut st = 4usize;
        for _ in 0..count.min(64) {
            let length = u16_at(d, st + 2)? as usize;
            let coverage = u16_at(d, st + 4)?;
            let horizontal = coverage & 0x1 != 0;
            let cross_stream = coverage & 0x4 != 0;
            if coverage >> 8 == 0 && horizontal && !cross_stream {
                push_format0(d, st + 6, &mut out);
            }
            if length < 6 {
                break;
            }
            st += length;
        }
    } else if u32_at(d, 0)? == 0x0001_0000 {
        let count = u32_at(d, 4)? as usize;
        let mut st = 8usize;
        for _ in 0..count.min(64) {
            let length = u32_at(d, st)? as usize;
            let coverage = u16_at(d, st + 4)?;
            let vertical = coverage & 0x8000 != 0;
            let cross_stream = coverage & 0x4000 != 0;
            let variation = coverage & 0x2000 != 0;
            if coverage & 0xFF == 0 && !vertical && !cross_stream && !variation {
                push_format0(d, st + 8, &mut out);
            }
            if length < 8 {
                break;
            }
            st += length;
        }
    }
    Some(out)
}

fn push_format0(d: &[u8], at: usize, out: &mut Vec<(u32, u32)>) {
    let Some(pairs) = u16_at(d, at) else { return };
    let first = at + 8;
    // Clamp the declared count to what the data can actually hold.
    let available = d.len().saturating_sub(first) / 6;
    let count = (pairs as usize).min(available);
    if count > 0 && first <= u32::MAX as usize {
        out.push((first as u32, count as u32));
    }
}
