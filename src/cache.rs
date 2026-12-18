//! A byte-charged RAM cache and a direct, rebuildable thumbnail cache.
//! Revalidation uses the *open file*, including inode, ctime and nanoseconds.
use crate::{
    config::atomic,
    files::{Photo, mix, path_hash},
    geometry::Size,
    media::{Picture, THUMB},
    pixels::{Ink, Raster},
};
use std::{
    collections::VecDeque,
    fs,
    io::{self, Read},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    sync::Arc,
};

pub type Image = Arc<Picture>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Key {
    pub path: Photo,
    pub view: Option<Size>,
    pub identity: (u64, u64),
    pub stamp: u64,
}
impl Key {
    pub fn new(path: Photo, view: Option<Size>, m: &fs::Metadata) -> Self {
        let stamp = [
            m.dev(),
            m.ino(),
            m.len(),
            m.mtime() as u64,
            m.mtime_nsec() as u64,
            m.ctime() as u64,
            m.ctime_nsec() as u64,
        ]
        .into_iter()
        .fold(path_hash(&path), |acc, x| mix(acc ^ x));
        Self {
            path,
            view,
            stamp,
            identity: (m.dev(), m.ino()),
        }
    }
    pub fn small(&self) -> Self {
        Self {
            view: None,
            ..self.clone()
        }
    }
    fn disk(&self, cache: &Path) -> PathBuf {
        cache
            .join("prints")
            .join(format!("{:016x}.lkt", path_hash(&self.path)))
    }
    pub fn read(&self, cache: &Path) -> Option<Image> {
        let file = fs::File::open(self.disk(cache)).ok()?;
        let len = file.metadata().ok()?.len() as usize;
        if !(52..=48 + THUMB as usize * THUMB as usize * 4).contains(&len) {
            return None;
        }
        let mut bytes = Vec::with_capacity(len);
        file.take(len as u64).read_to_end(&mut bytes).ok()?;
        if bytes.len() != len
            || !bytes.starts_with(b"LKT2")
            || bytes[4..12] != self.stamp.to_le_bytes()
        {
            return None;
        }
        let word = |i: usize| u32::from_le_bytes(bytes[i..i + 4].try_into().unwrap());
        let size = Size::new(word(12), word(16));
        let original = Size::new(word(20), word(24));
        if size.w.max(size.h) > THUMB
            || size.pixels() == 0
            || size.pixels() * 4 + 48 != bytes.len()
            || original.pixels() == 0
            || original.pixels() > 1 << 27
            || original.w.max(original.h) > 131072
            || word(44) != rf_image::zlib::crc32(&bytes[48..])
        {
            return None;
        }
        let data = bytes[48..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|b| u32::from_le_bytes(*b))
            .collect();
        let sides = Ink {
            accent: word(28),
            key: word(32),
        };
        let bands = Ink {
            accent: word(36),
            key: word(40),
        };
        Some(Arc::new(Picture {
            motion: Default::default(),
            original,
            sides,
            bands,
            identity: self.identity,
            raster: Raster { size, data },
        }))
    }
    pub fn save(&self, cache: &Path, pic: &Picture) -> io::Result<()> {
        let mut bytes = Vec::with_capacity(pic.bytes() + 48);
        bytes.extend_from_slice(b"LKT2");
        bytes.extend_from_slice(&self.stamp.to_le_bytes());
        for c in [
            pic.raster.size.w,
            pic.raster.size.h,
            pic.original.w,
            pic.original.h,
            pic.sides.accent,
            pic.sides.key,
            pic.bands.accent,
            pic.bands.key,
            0,
        ] {
            bytes.extend_from_slice(&c.to_le_bytes());
        }
        for p in &pic.raster.data {
            bytes.extend_from_slice(&p.to_le_bytes());
        }
        let checksum = rf_image::zlib::crc32(&bytes[48..]);
        bytes[44..48].copy_from_slice(&checksum.to_le_bytes());
        atomic(&self.disk(cache), &bytes)
    }
}

pub struct Memory {
    order: VecDeque<(Key, Image)>,
    limit: usize,
    used: usize,
}

impl Memory {
    pub fn new(limit: usize) -> Self {
        Self {
            order: VecDeque::new(),
            limit,
            used: 0,
        }
    }
    pub fn get(&mut self, key: &Key) -> Option<Image> {
        let index = self.order.iter().position(|(k, _)| k == key)?;
        let entry = self.order.remove(index)?;
        let image = entry.1.clone();
        self.order.push_back(entry);
        Some(image)
    }
    pub fn add(&mut self, key: Key, image: Image) {
        let cost = image.bytes();
        if cost > self.limit || self.get(&key).is_some() {
            return;
        }
        while self.used + cost > self.limit || self.order.len() >= 128 {
            let Some((_, old)) = self.order.pop_front() else {
                break;
            };
            self.used -= old.bytes();
        }
        self.used += cost;
        self.order.push_back((key, image));
    }
}

/// Prune only our own recognizable cache entries. Called on a background
/// thread after indexing. A single deal can temporarily exceed these limits.
pub fn prune(cache: &Path) {
    for (dir, limit, ext) in [
        (cache.join("prints"), 256u64 << 20, "lkt"),
        (cache.to_owned(), 32u64 << 20, ""),
    ] {
        let Ok(files) = fs::read_dir(dir) else {
            continue;
        };
        let mut items = Vec::new();
        let mut total = 0;
        for item in files.flatten() {
            let path = item.path();
            let Some(n) = path.file_name().and_then(|s| s.to_str()) else {
                continue;
            };
            let key = if ext.is_empty() {
                n.strip_prefix("index-")
            } else {
                n.strip_suffix(".lkt")
            };
            if !key.is_some_and(|k| k.len() == 16 && k.bytes().all(|c| c.is_ascii_hexdigit())) {
                continue;
            }
            let Ok(m) = item.metadata() else { continue };
            if m.is_file() {
                total += m.len();
                items.push((m.mtime(), m.len(), path));
            }
        }
        if total > limit {
            items.sort_unstable();
            for (_, len, file) in items {
                if total <= limit * 9 / 10 {
                    break;
                }
                if fs::remove_file(file).is_ok() {
                    total -= len;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn picture() -> Image {
        Arc::new(Picture {
            motion: Default::default(),
            original: Size::new(2, 2),
            identity: (0, 0),
            raster: Raster::new(Size::new(2, 2), 0xff557799),
            sides: Ink::default(),
            bands: Ink::default(),
        })
    }
    #[test]
    fn invalidate_even_on_equal_length_replacement() {
        let temp =
            std::env::temp_dir().join(format!("locket-thumb-{}", crate::files::fresh_seed()));
        let p = temp.join("sample.png");
        fs::create_dir_all(&temp).unwrap();
        fs::write(&p, b"hello").unwrap();
        let key = || Key::new(p.clone().into(), None, &fs::metadata(&p).unwrap());
        let first = key();
        first.save(&temp, &picture()).unwrap();
        assert_eq!(
            key().read(&temp).unwrap().raster.data,
            picture().raster.data
        );
        fs::write(temp.join("new"), b"other").unwrap();
        fs::rename(temp.join("new"), &p).unwrap();
        assert!(key().read(&temp).is_none());
        let mut bytes = fs::read(first.disk(&temp)).unwrap();
        bytes[54] ^= 16;
        fs::write(first.disk(&temp), bytes).unwrap();
        assert!(first.read(&temp).is_none());
        fs::remove_dir_all(temp).unwrap();
    }
    #[test]
    fn lru_is_bounded_by_bytes() {
        let mut cache = Memory::new(32);
        let key = |stamp| Key {
            path: Path::new("file").into(),
            view: None,
            identity: (0, 0),
            stamp,
        };
        cache.add(key(1), picture());
        cache.add(key(2), picture());
        assert!(cache.get(&key(1)).is_some());
        cache.add(key(3), picture());
        assert!(cache.get(&key(2)).is_none());
        assert_eq!(cache.used, 32);
    }
}
