//! EXIF metadata from the TIFF structure inside an APP1 segment.

use crate::Exif;

const TAG_MAKE: u16 = 0x010F;
const TAG_MODEL: u16 = 0x0110;
const TAG_ORIENTATION: u16 = 0x0112;
const TAG_DATE_TIME: u16 = 0x0132;
const TAG_EXIF_IFD: u16 = 0x8769;
const TAG_GPS_IFD: u16 = 0x8825;
const TAG_EXPOSURE_TIME: u16 = 0x829A;
const TAG_F_NUMBER: u16 = 0x829D;
const TAG_ISO: u16 = 0x8827;
const TAG_DATE_TIME_ORIGINAL: u16 = 0x9003;
const TAG_FOCAL_LENGTH: u16 = 0x920A;
const TAG_LENS_MODEL: u16 = 0xA434;
const TAG_GPS_LAT_REF: u16 = 0x0001;
const TAG_GPS_LAT: u16 = 0x0002;
const TAG_GPS_LON_REF: u16 = 0x0003;
const TAG_GPS_LON: u16 = 0x0004;

/// Entries we are willing to read from one IFD.
const MAX_ENTRIES: usize = 512;

/// A TIFF byte buffer with its byte order.
struct Tiff<'a> {
    d: &'a [u8],
    le: bool,
}

/// One IFD entry, with its value located (inline or at an offset).
struct Entry {
    tag: u16,
    kind: u16,
    count: usize,
    /// Offset of the value bytes within the TIFF data.
    at: usize,
}

impl<'a> Tiff<'a> {
    fn new(d: &'a [u8]) -> Option<Self> {
        let le = match d.get(..2)? {
            b"II" => true,
            b"MM" => false,
            _ => return None,
        };
        let t = Tiff { d, le };
        (t.u16(2)? == 42).then_some(t)
    }

    fn u16(&self, at: usize) -> Option<u16> {
        let b: [u8; 2] = self.d.get(at..at + 2)?.try_into().ok()?;
        Some(if self.le {
            u16::from_le_bytes(b)
        } else {
            u16::from_be_bytes(b)
        })
    }

    fn u32(&self, at: usize) -> Option<u32> {
        let b: [u8; 4] = self.d.get(at..at + 4)?.try_into().ok()?;
        Some(if self.le {
            u32::from_le_bytes(b)
        } else {
            u32::from_be_bytes(b)
        })
    }

    /// The entries of the IFD at `offset`.
    fn ifd(&self, offset: usize) -> Vec<Entry> {
        let Some(n) = self.u16(offset) else {
            return Vec::new();
        };
        let mut entries = Vec::new();
        for i in 0..(n as usize).min(MAX_ENTRIES) {
            let e = offset + 2 + 12 * i;
            let (Some(tag), Some(kind), Some(count)) =
                (self.u16(e), self.u16(e + 2), self.u32(e + 4))
            else {
                break;
            };
            let size: usize = match kind {
                1 | 2 | 6 | 7 => 1,
                3 | 8 => 2,
                4 | 9 | 11 => 4,
                5 | 10 | 12 => 8,
                _ => continue,
            };
            let count = count as usize;
            let Some(bytes) = size.checked_mul(count) else {
                continue;
            };
            let at = if bytes <= 4 {
                e + 8
            } else {
                match self.u32(e + 8) {
                    Some(o) => o as usize,
                    None => continue,
                }
            };
            if at.checked_add(bytes).is_none_or(|end| end > self.d.len()) {
                continue;
            }
            entries.push(Entry {
                tag,
                kind,
                count,
                at,
            });
        }
        entries
    }

    /// An unsigned integer value (BYTE, SHORT or LONG), the first if there are several.
    fn uint(&self, e: &Entry) -> Option<u32> {
        match e.kind {
            1 | 7 => self.d.get(e.at).map(|&b| b as u32),
            3 => self.u16(e.at).map(u32::from),
            4 => self.u32(e.at),
            _ => None,
        }
        .filter(|_| e.count > 0)
    }

    /// The `i`-th RATIONAL of an entry.
    fn rational(&self, e: &Entry, i: usize) -> Option<(u32, u32)> {
        if !matches!(e.kind, 5 | 10) || i >= e.count {
            return None;
        }
        Some((self.u32(e.at + 8 * i)?, self.u32(e.at + 8 * i + 4)?))
    }

    /// An ASCII string, trimmed of padding.
    fn string(&self, e: &Entry) -> Option<String> {
        if e.kind != 2 {
            return None;
        }
        let bytes = self.d.get(e.at..e.at + e.count)?;
        let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
        let s = String::from_utf8_lossy(&bytes[..end]).trim().to_string();
        (!s.is_empty()).then_some(s)
    }
}

/// Just the orientation, 1..=8.
pub fn orientation(tiff: &[u8]) -> Option<u8> {
    let t = Tiff::new(tiff)?;
    let ifd0 = t.u32(4)? as usize;
    t.ifd(ifd0)
        .iter()
        .find(|e| e.tag == TAG_ORIENTATION)
        .and_then(|e| t.uint(e))
        .filter(|o| (1..=8).contains(o))
        .map(|o| o as u8)
}

/// Bounds-checked JPEGInterchangeFormat and JPEGInterchangeFormatLength.
pub(crate) fn preview(data: &[u8]) -> Option<&[u8]> {
    let t = Tiff::new(data)?;
    let first = t.u32(4)? as usize;
    let next = first + 2 + 12 * t.u16(first)? as usize;
    let offset = t.u32(next)? as usize;
    if offset == 0 {
        return None;
    }
    let entries = t.ifd(offset);
    let tag = |id| t.uint(entries.iter().find(|e| e.tag == id)?);
    let start = tag(0x0201)? as usize;
    let len = tag(0x0202)? as usize;
    data.get(start..start + len)
        .filter(|d| d.starts_with(b"\xff\xd8"))
}

/// Degrees, minutes and seconds to decimal degrees.
fn gps_coordinate(t: &Tiff, e: &Entry) -> Option<f64> {
    let mut value = 0.0;
    for (i, scale) in [1.0, 60.0, 3600.0].into_iter().enumerate() {
        let (n, d) = t.rational(e, i)?;
        if d == 0 {
            return None;
        }
        value += n as f64 / d as f64 / scale;
    }
    Some(value)
}

/// Parses the fields of `Exif` from a TIFF structure.
pub(crate) fn parse(tiff: &[u8]) -> Option<Exif> {
    let t = Tiff::new(tiff)?;
    let ifd0 = t.u32(4)? as usize;
    let mut exif = Exif::default();
    let mut date_time = None;
    let mut sub_ifds = Vec::new();

    for e in t.ifd(ifd0) {
        match e.tag {
            TAG_MAKE => exif.make = t.string(&e),
            TAG_MODEL => exif.model = t.string(&e),
            TAG_ORIENTATION => {
                exif.orientation = t.uint(&e).filter(|o| (1..=8).contains(o)).map(|o| o as u8);
            }
            TAG_DATE_TIME => date_time = t.string(&e),
            TAG_EXIF_IFD | TAG_GPS_IFD => {
                if let Some(o) = t.uint(&e) {
                    sub_ifds.push((e.tag, o as usize));
                }
            }
            _ => {}
        }
    }

    for (kind, offset) in sub_ifds {
        if offset == ifd0 {
            continue;
        }
        let entries = t.ifd(offset);
        if kind == TAG_EXIF_IFD {
            for e in &entries {
                match e.tag {
                    TAG_EXPOSURE_TIME => exif.exposure_time = t.rational(e, 0),
                    TAG_F_NUMBER => exif.f_number = t.rational(e, 0),
                    TAG_ISO => exif.iso = t.uint(e),
                    TAG_DATE_TIME_ORIGINAL => exif.date_time_original = t.string(e),
                    TAG_FOCAL_LENGTH => exif.focal_length = t.rational(e, 0),
                    TAG_LENS_MODEL => exif.lens_model = t.string(e),
                    _ => {}
                }
            }
        } else {
            let find = |tag| entries.iter().find(|e| e.tag == tag);
            let lat = find(TAG_GPS_LAT).and_then(|e| gps_coordinate(&t, e));
            let lon = find(TAG_GPS_LON).and_then(|e| gps_coordinate(&t, e));
            let negative = |tag, neg: &str| {
                find(tag)
                    .and_then(|e| t.string(e))
                    .is_some_and(|s| s.eq_ignore_ascii_case(neg))
            };
            if let (Some(lat), Some(lon)) = (lat, lon) {
                let lat = if negative(TAG_GPS_LAT_REF, "S") {
                    -lat
                } else {
                    lat
                };
                let lon = if negative(TAG_GPS_LON_REF, "W") {
                    -lon
                } else {
                    lon
                };
                exif.gps = Some((lat, lon));
            }
        }
    }
    if exif.date_time_original.is_none() {
        exif.date_time_original = date_time;
    }
    Some(exif)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a big-endian TIFF with the given IFD0 entries (tag, type, count, value).
    fn tiff_be(entries: &[(u16, u16, u32, u32)]) -> Vec<u8> {
        let mut d = b"MM\0\x2a\0\0\0\x08".to_vec();
        d.extend((entries.len() as u16).to_be_bytes());
        for &(tag, kind, count, value) in entries {
            d.extend(tag.to_be_bytes());
            d.extend(kind.to_be_bytes());
            d.extend(count.to_be_bytes());
            if kind == 3 && count == 1 {
                d.extend((value as u16).to_be_bytes());
                d.extend([0, 0]);
            } else {
                d.extend(value.to_be_bytes());
            }
        }
        d.extend([0, 0, 0, 0]);
        d
    }

    #[test]
    fn reads_orientation_and_strings() {
        let mut d = tiff_be(&[(TAG_ORIENTATION, 3, 1, 6), (TAG_MAKE, 2, 6, 0)]);
        // Point the Make string at data appended after the IFD.
        let at = d.len() as u32;
        let make_entry = 8 + 2 + 12;
        d[make_entry + 8..make_entry + 12].copy_from_slice(&at.to_be_bytes());
        d.extend(b"Canon\0");
        assert_eq!(orientation(&d), Some(6));
        let e = parse(&d).unwrap();
        assert_eq!(e.orientation, Some(6));
        assert_eq!(e.make.as_deref(), Some("Canon"));
    }

    #[test]
    fn rejects_garbage_without_panicking() {
        assert!(parse(b"II\x2a\0").is_none());
        assert!(parse(b"XX\0\x2a\0\0\0\x08").is_none());
        let mut d = tiff_be(&[
            (TAG_EXIF_IFD, 4, 1, 0xFFFF_FFF0),
            (TAG_ORIENTATION, 3, 1, 9),
        ]);
        d.truncate(d.len() - 6);
        let e = parse(&d).unwrap();
        assert_eq!(e.orientation, None);
    }
}
