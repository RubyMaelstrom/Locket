//! The `name` table: human-readable family and style names.

use crate::reader::{MAC_ROMAN_HIGH, u16_at};

/// Returns the first of the name ids in `ids` that the font has, decoded.
///
/// For each id, Windows Unicode records in US English are preferred, then
/// any Windows Unicode record, then Unicode-platform records, then English
/// Mac Roman ones.
pub(crate) fn find(d: &[u8], ids: &[u16]) -> Option<String> {
    let count = u16_at(d, 2)? as usize;
    let storage = u16_at(d, 4)? as usize;
    for &id in ids {
        let mut best: Option<(u32, usize)> = None;
        for i in 0..count {
            let rec = 6 + 12 * i;
            let (Some(platform), Some(encoding), Some(lang), Some(name_id)) = (
                u16_at(d, rec),
                u16_at(d, rec + 2),
                u16_at(d, rec + 4),
                u16_at(d, rec + 6),
            ) else {
                break;
            };
            if name_id != id {
                continue;
            }
            let score = match (platform, encoding) {
                (3, 1) | (3, 10) if lang == 0x0409 => 100,
                (3, 1) | (3, 10) => 80,
                (0, _) => 70,
                (1, 0) if lang == 0 => 60,
                _ => continue,
            };
            if best.is_none_or(|(s, _)| score > s) {
                best = Some((score, rec));
            }
        }
        let Some((_, rec)) = best else { continue };
        let platform = u16_at(d, rec)?;
        let len = u16_at(d, rec + 8)? as usize;
        let off = u16_at(d, rec + 10)? as usize;
        let start = storage + off;
        let Some(bytes) = d.get(start..start + len) else {
            continue;
        };
        let s = if platform == 1 {
            decode_mac_roman(bytes)
        } else {
            decode_utf16be(bytes)
        };
        let s = s.trim_matches('\0').to_string();
        if !s.is_empty() {
            return Some(s);
        }
    }
    None
}

fn decode_utf16be(b: &[u8]) -> String {
    let units = b.as_chunks::<2>().0.iter().map(|&c| u16::from_be_bytes(c));
    char::decode_utf16(units)
        .map(|r| r.unwrap_or('\u{FFFD}'))
        .collect()
}

fn decode_mac_roman(b: &[u8]) -> String {
    b.iter()
        .map(|&c| {
            if c < 0x80 {
                c as char
            } else {
                char::from_u32(MAC_ROMAN_HIGH[(c - 0x80) as usize] as u32).unwrap_or('\u{FFFD}')
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prefers_windows_english() {
        // Two records for name id 1: Mac Roman "Mac" and Windows "Win".
        let mut d = vec![0, 0, 0, 2, 0, 30];
        // platform 1, enc 0, lang 0, id 1, len 3, off 0
        d.extend_from_slice(&[0, 1, 0, 0, 0, 0, 0, 1, 0, 3, 0, 0]);
        // platform 3, enc 1, lang 0x409, id 1, len 6, off 3
        d.extend_from_slice(&[0, 3, 0, 1, 0x04, 0x09, 0, 1, 0, 6, 0, 3]);
        d.extend_from_slice(b"Mac");
        d.extend_from_slice(&[0, b'W', 0, b'i', 0, b'n']);
        assert_eq!(find(&d, &[1]).as_deref(), Some("Win"));
        assert_eq!(find(&d, &[16, 1]).as_deref(), Some("Win"));
        assert_eq!(find(&d, &[2]), None);
        for cut in 0..d.len() {
            let _ = find(&d[..cut], &[1]);
        }
    }

    #[test]
    fn mac_roman_high_bytes() {
        assert_eq!(decode_mac_roman(&[0x8E, b'x', 0xA5]), "éx•");
    }
}
