//! The `cmap` table: mapping Unicode scalars to glyph ids.
//!
//! A font usually carries several subtables for different platforms and
//! encodings. We pick the single best Unicode subtable once, at load time,
//! and answer lookups from it with binary searches over the raw data.

use crate::reader::{u8_at, u16_at, u32_at, unicode_to_mac_roman};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Format {
    /// Byte encoding table; `mac_roman` means codes are Mac OS Roman bytes.
    F0 {
        mac_roman: bool,
    },
    F4,
    /// Trimmed table; `mac_roman` as for format 0.
    F6 {
        mac_roman: bool,
    },
    F10,
    F12,
    F13,
}

/// The chosen subtable, as an offset into the `cmap` table.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Subtable {
    off: usize,
    format: Format,
    /// A Windows symbol (3,0) subtable: characters live at U+F000..U+F0FF.
    symbol: bool,
}

/// Chooses the best supported Unicode subtable in a `cmap` table.
pub(crate) fn select(cmap: &[u8]) -> Option<Subtable> {
    let count = u16_at(cmap, 2)? as usize;
    let mut best: Option<(u32, Subtable)> = None;
    for i in 0..count {
        let rec = 4 + 8 * i;
        let (Some(platform), Some(encoding), Some(off)) = (
            u16_at(cmap, rec),
            u16_at(cmap, rec + 2),
            u32_at(cmap, rec + 4),
        ) else {
            break;
        };
        let off = off as usize;
        let Some(raw_format) = u16_at(cmap, off) else {
            continue;
        };
        let mac_roman = platform == 1;
        let format = match raw_format {
            0 => Format::F0 { mac_roman },
            4 => Format::F4,
            6 => Format::F6 { mac_roman },
            10 => Format::F10,
            12 => Format::F12,
            13 => Format::F13,
            _ => continue,
        };
        let full_range = matches!(format, Format::F10 | Format::F12 | Format::F13);
        // Higher is better: full-repertoire Unicode, then BMP Unicode, then
        // symbol fonts, then the legacy Macintosh tables.
        let score = match (platform, encoding) {
            (3, 10) | (0, 4) | (0, 6) if full_range => 100,
            (0, _) if full_range => 95,
            (3, 1) => 90,
            (0, _) => 85,
            (3, 0) => 40,
            (1, 0) if !full_range => 10,
            _ => continue,
        };
        // Format 13 (many-to-one, "last resort") tables are a poor primary
        // map; only take them when nothing else is around.
        let score = if format == Format::F13 {
            score.min(30)
        } else {
            score
        };
        let st = Subtable {
            off,
            format,
            symbol: platform == 3 && encoding == 0,
        };
        if best.as_ref().is_none_or(|(s, _)| score > *s) {
            best = Some((score, st));
        }
    }
    best.map(|(_, st)| st)
}

/// Looks up the glyph for `cp`; 0 (.notdef) when it is not mapped.
pub(crate) fn lookup(cmap: &[u8], st: &Subtable, cp: u32) -> u16 {
    if st.symbol && cp <= 0xFF {
        // Symbol fonts map their glyphs into the private use area.
        let g = lookup_raw(cmap, st, 0xF000 + cp).unwrap_or(0);
        if g != 0 {
            return g;
        }
    }
    lookup_raw(cmap, st, cp).unwrap_or(0)
}

fn lookup_raw(d: &[u8], st: &Subtable, cp: u32) -> Option<u16> {
    let off = st.off;
    match st.format {
        Format::F0 { mac_roman } => {
            let code = if mac_roman {
                unicode_to_mac_roman(cp)?
            } else {
                u8::try_from(cp).ok()?
            };
            Some(u8_at(d, off + 6 + code as usize)? as u16)
        }
        Format::F4 => format4(d, off, cp),
        Format::F6 { mac_roman } => {
            let code = if mac_roman {
                unicode_to_mac_roman(cp)? as u32
            } else {
                cp
            };
            let first = u16_at(d, off + 6)? as u32;
            let count = u16_at(d, off + 8)? as u32;
            if code < first || code - first >= count {
                return None;
            }
            u16_at(d, off + 10 + 2 * (code - first) as usize)
        }
        Format::F10 => {
            let first = u32_at(d, off + 12)?;
            let count = u32_at(d, off + 16)?;
            if cp < first || cp - first >= count {
                return None;
            }
            u16_at(d, off + 20 + 2 * (cp - first) as usize)
        }
        Format::F12 | Format::F13 => {
            let groups = u32_at(d, off + 12)? as usize;
            // Never trust the count beyond what the data can hold.
            let groups = groups.min(d.len().saturating_sub(off + 16) / 12);
            let (mut lo, mut hi) = (0usize, groups);
            while lo < hi {
                let mid = (lo + hi) / 2;
                let g = off + 16 + 12 * mid;
                let start = u32_at(d, g)?;
                let end = u32_at(d, g + 4)?;
                if cp < start {
                    hi = mid;
                } else if cp > end {
                    lo = mid + 1;
                } else {
                    let gid = u32_at(d, g + 8)?;
                    let gid = if st.format == Format::F12 {
                        gid.checked_add(cp - start)?
                    } else {
                        gid
                    };
                    return u16::try_from(gid).ok();
                }
            }
            None
        }
    }
}

fn format4(d: &[u8], off: usize, cp: u32) -> Option<u16> {
    if cp > 0xFFFF {
        return None;
    }
    let seg_x2 = u16_at(d, off + 6)? as usize;
    let seg_count = seg_x2 / 2;
    let ends = off + 14;
    let starts = ends + seg_x2 + 2;
    let deltas = starts + seg_x2;
    let range_offsets = deltas + seg_x2;
    // Binary search for the first segment whose end code is >= cp.
    let (mut lo, mut hi) = (0usize, seg_count);
    while lo < hi {
        let mid = (lo + hi) / 2;
        if (u16_at(d, ends + 2 * mid)? as u32) < cp {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    if lo >= seg_count {
        return None;
    }
    let i = lo;
    let start = u16_at(d, starts + 2 * i)? as u32;
    if cp < start {
        return None;
    }
    let delta = u16_at(d, deltas + 2 * i)?;
    let ro_pos = range_offsets + 2 * i;
    let ro = u16_at(d, ro_pos)? as usize;
    if ro == 0 {
        return Some((cp as u16).wrapping_add(delta));
    }
    let g = u16_at(d, ro_pos + ro + 2 * (cp - start) as usize)?;
    if g == 0 {
        Some(0)
    } else {
        Some(g.wrapping_add(delta))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a cmap with one (3,1) format-4 subtable from `(start, end, delta)`
    /// segments (idRangeOffset 0) plus the mandatory 0xFFFF terminator.
    fn format4_cmap(segs: &[(u16, u16, i16)]) -> Vec<u8> {
        let mut segs = segs.to_vec();
        segs.push((0xFFFF, 0xFFFF, 1));
        let n = segs.len() as u16;
        let mut st = Vec::new();
        st.extend_from_slice(&4u16.to_be_bytes());
        st.extend_from_slice(&0u16.to_be_bytes()); // length, patched below
        st.extend_from_slice(&0u16.to_be_bytes());
        st.extend_from_slice(&(n * 2).to_be_bytes());
        st.extend_from_slice(&[0; 6]);
        for s in &segs {
            st.extend_from_slice(&s.1.to_be_bytes());
        }
        st.extend_from_slice(&0u16.to_be_bytes());
        for s in &segs {
            st.extend_from_slice(&s.0.to_be_bytes());
        }
        for s in &segs {
            st.extend_from_slice(&s.2.to_be_bytes());
        }
        for _ in &segs {
            st.extend_from_slice(&0u16.to_be_bytes());
        }
        let len = st.len() as u16;
        st[2..4].copy_from_slice(&len.to_be_bytes());
        let mut cmap = vec![0, 0, 0, 1, 0, 3, 0, 1, 0, 0, 0, 12];
        cmap.extend_from_slice(&st);
        cmap
    }

    #[test]
    fn format4_lookup() {
        let cmap = format4_cmap(&[(0x41, 0x5A, -0x40), (0x61, 0x7A, -0x40)]);
        let st = select(&cmap).unwrap();
        assert_eq!(st.format, Format::F4);
        assert_eq!(lookup(&cmap, &st, 'A' as u32), 1);
        assert_eq!(lookup(&cmap, &st, 'Z' as u32), 26);
        assert_eq!(lookup(&cmap, &st, 'a' as u32), 0x21);
        assert_eq!(lookup(&cmap, &st, '@' as u32), 0);
        assert_eq!(lookup(&cmap, &st, 0x1F600), 0);
    }

    #[test]
    fn truncated_cmap_is_harmless() {
        let cmap = format4_cmap(&[(0x41, 0x5A, -0x40)]);
        for cut in 0..cmap.len() {
            let d = &cmap[..cut];
            if let Some(st) = select(d) {
                let _ = lookup(d, &st, 'B' as u32);
            }
        }
    }
}
