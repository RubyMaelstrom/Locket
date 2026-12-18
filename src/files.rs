//! Foreground siblings and recursive surrounds deliberately take separate paths.
use crate::config::{atomic, decode_path};
use std::{
    cmp::Ordering,
    collections::BinaryHeap,
    ffi::{OsStr, OsString},
    fs,
    io::{self, Read},
    os::unix::ffi::{OsStrExt, OsStringExt},
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant},
};

pub type Photo = Arc<Path>;
pub type Photos = Arc<Vec<Photo>>;

pub fn name(path: &Path) -> String {
    path.file_name()
        .unwrap_or(path.as_os_str())
        .to_string_lossy()
        .into_owned()
}

fn extension_in(path: &Path, list: &[&[u8]]) -> bool {
    path.extension()
        .is_some_and(|ext| list.iter().any(|x| ext.as_bytes().eq_ignore_ascii_case(x)))
}

pub fn video(path: &Path) -> bool {
    extension_in(
        path,
        &[
            b"mp4", b"m4v", b"mkv", b"webm", b"mov", b"qt", b"avi", b"wmv", b"flv", b"mpg",
            b"mpeg", b"m2v", b"ts", b"mts", b"m2ts", b"3gp", b"ogv",
        ],
    )
}

pub fn image(path: &Path) -> bool {
    extension_in(
        path,
        &[b"jpg", b"jpeg", b"jfif", b"jpe", b"png", b"webp", b"gif"],
    )
}

fn supported(path: &Path) -> bool {
    image(path) || video(path)
}

/// Compare numeric runs by significant length and digits, even for numbers
/// too long for an integer. Filesystem bytes are a final stable tie breaker.
pub fn natural(a: &OsStr, b: &OsStr) -> Ordering {
    let (mut l, mut r) = (a.as_bytes(), b.as_bytes());
    while let (Some(&x), Some(&y)) = (l.first(), r.first()) {
        if x.is_ascii_digit() && y.is_ascii_digit() {
            fn run(s: &[u8]) -> (&[u8], &[u8]) {
                s.split_at(
                    s.iter()
                        .position(|c| !c.is_ascii_digit())
                        .unwrap_or(s.len()),
                )
            }
            let (u, ul) = run(l);
            let (v, vl) = run(r);
            let skip = |s: &[u8]| s.iter().position(|&b| b != b'0').unwrap_or(s.len());
            let (n, m) = (&u[skip(u)..], &v[skip(v)..]);
            let cmp = n
                .len()
                .cmp(&m.len())
                .then_with(|| n.cmp(m))
                .then_with(|| u.len().cmp(&v.len()));
            if !cmp.is_eq() {
                return cmp;
            }
            (l, r) = (ul, vl);
        } else {
            let cmp = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
            if !cmp.is_eq() {
                return cmp;
            }
            l = &l[1..];
            r = &r[1..];
        }
    }
    l.len().cmp(&r.len()).then_with(|| a.cmp(b))
}

fn sort(items: &mut [Photo]) {
    items.sort_unstable_by(|a, b| natural(a.as_os_str(), b.as_os_str()));
}

// Limit the bookkeeping for a single exceptional directory. Pickers and
// siblings normally take only a few KiB. Leave headroom for a named file.
const MAX_LIST_BYTES: usize = 24 << 20;
fn cost(p: &Path) -> usize {
    p.as_os_str().len() + 48
}

pub fn siblings(dir: &Path, named: Option<&Path>) -> io::Result<Photos> {
    let mut list = Vec::new();
    let mut budget = MAX_LIST_BYTES;
    for entry in fs::read_dir(dir)?.flatten() {
        if !supported(Path::new(&entry.file_name())) {
            continue;
        }
        let Ok(kind) = entry.file_type() else {
            continue;
        };
        if !kind.is_file() && !(kind.is_symlink() && entry.path().is_file()) {
            continue;
        }
        let path = entry.path();
        let Some(left) = budget.checked_sub(cost(&path)) else {
            break;
        };
        budget = left;
        list.push(Photo::from(path));
    }
    if let Some(named) = named
        && !list.iter().any(|p| p.as_ref() == named)
    {
        list.push(named.into());
    }
    sort(&mut list);
    Ok(Arc::new(list))
}

#[derive(Debug, Clone)]
pub struct Entry {
    pub path: Photo,
    pub dir: bool,
}

pub struct Listing {
    pub entries: Vec<Entry>,
    pub images: usize,
}

pub fn picker(dir: &Path, folders_only: bool, hidden: bool) -> io::Result<Listing> {
    let mut images = 0;
    let mut entries = Vec::new();
    let mut budget = MAX_LIST_BYTES;
    for item in fs::read_dir(dir)?.flatten() {
        if !hidden && item.file_name().as_bytes().starts_with(b".") {
            continue;
        }
        let Ok(kind) = item.file_type() else { continue };
        let path = item.path();
        let kind = if kind.is_symlink() {
            let Ok(m) = fs::metadata(&path) else { continue };
            m.file_type()
        } else {
            kind
        };
        if !kind.is_dir() {
            if !kind.is_file() || !supported(&path) {
                continue;
            }
            images += 1;
            if folders_only {
                continue;
            }
        }
        let Some(left) = budget.checked_sub(cost(&path)) else {
            break;
        };
        budget = left;
        entries.push(Entry {
            path: path.into(),
            dir: kind.is_dir(),
        });
    }
    entries.sort_unstable_by(|a, b| {
        b.dir
            .cmp(&a.dir)
            .then_with(|| natural(a.path.as_os_str(), b.path.as_os_str()))
    });
    Ok(Listing { entries, images })
}

pub fn drop_path(bytes: &[u8]) -> Option<PathBuf> {
    bytes.split(|&b| b == b'\n').find_map(|s| {
        let uri = s
            .strip_suffix(b"\r")
            .unwrap_or(s)
            .strip_prefix(b"file://")?;
        let path = uri.strip_prefix(b"localhost").unwrap_or(uri);
        if !path.starts_with(b"/") {
            return None;
        }
        decode_path(path)
    })
}

/// SplitMix64 finalizer. Stable across machines and Rust hash implementation changes.
pub fn mix(mut x: u64) -> u64 {
    x = (x ^ (x >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94d049bb133111eb);
    x ^ (x >> 31)
}
pub fn hash(bytes: &[u8]) -> u64 {
    let mut h = 0xcbf29ce484222325u64;
    for &b in bytes {
        h = (h ^ u64::from(b)).wrapping_mul(0x100000001b3);
    }
    mix(h)
}
pub fn path_hash(path: &Path) -> u64 {
    hash(path.as_os_str().as_bytes())
}

pub fn fresh_seed() -> u64 {
    let ticks = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    mix(ticks ^ u64::from(std::process::id()))
}

/// A bounded bottom-k sample over files, independent of directory size,
/// nesting and enumeration order. The incoming stream never needs sorting.
pub const INDEX_LIMIT: usize = 8192;
struct Sample {
    heap: BinaryHeap<(u64, Photo)>,
    count: u64,
    seed: u64,
    limit: usize,
}
impl Sample {
    fn new(seed: u64, limit: usize) -> Self {
        Self {
            heap: BinaryHeap::new(),
            count: 0,
            seed,
            limit,
        }
    }
    fn push(&mut self, path: PathBuf) {
        self.count += 1;
        let key = mix(path_hash(&path) ^ self.seed);
        if self.heap.len() < self.limit {
            self.heap.push((key, path.into()));
        } else if let Some(mut max) = self.heap.peek_mut()
            && key < max.0
        {
            *max = (key, path.into());
        }
    }
    fn snapshot(&self, complete: bool) -> Index {
        let mut photos: Vec<_> = self.heap.iter().map(|(_, p)| p.clone()).collect();
        sort(&mut photos);
        Index {
            photos: Arc::new(photos),
            count: self.count,
            complete,
        }
    }
}

#[derive(Default, Clone, Debug)]
pub struct Index {
    pub photos: Photos,
    pub count: u64,
    pub complete: bool,
}

impl Index {
    fn cache_path(cache: &Path, root: &Path) -> PathBuf {
        cache.join(format!("index-{:016x}", path_hash(root)))
    }
    fn save(&self, cache: &Path, root: &Path) -> io::Result<()> {
        let mut data = b"LKI1".to_vec();
        data.extend_from_slice(&self.count.to_le_bytes());
        data.extend_from_slice(root.as_os_str().as_bytes());
        data.push(0);
        for path in self.photos.iter() {
            if let Ok(rel) = path.strip_prefix(root) {
                data.extend_from_slice(rel.as_os_str().as_bytes());
                data.push(0);
            }
        }
        atomic(&Self::cache_path(cache, root), &data)
    }
    fn load(cache: &Path, root: &Path) -> Option<Self> {
        let mut buf = Vec::new();
        fs::File::open(Self::cache_path(cache, root))
            .ok()?
            .take(34 << 20)
            .read_to_end(&mut buf)
            .ok()?;
        if !buf.starts_with(b"LKI1") || !buf.ends_with(&[0]) {
            return None;
        }
        let count = u64::from_le_bytes(buf.get(4..12)?.try_into().ok()?);
        let mut fields = buf.get(12..buf.len() - 1)?.split(|&b| b == 0);
        if fields.next()? != root.as_os_str().as_bytes() {
            return None;
        }
        let mut photos = Vec::new();
        for item in fields {
            if photos.len() >= INDEX_LIMIT || item.is_empty() || item.len() > 4096 {
                return None;
            }
            let rel = PathBuf::from(OsString::from_vec(item.to_vec()));
            if !supported(&rel)
                || rel
                    .components()
                    .any(|c| !matches!(c, std::path::Component::Normal(_)))
            {
                return None;
            }
            photos.push(Photo::from(root.join(rel)));
        }
        if photos.len() as u64 != count.min(INDEX_LIMIT as u64) {
            return None;
        }
        Some(Self {
            photos: Arc::new(photos),
            complete: false,
            count,
        })
    }
}

/// Do not descend into symlinks. Holding directory iterators, not lists of
/// children, keeps the live traversal proportional to depth. Also guard
/// ancestor device/inode pairs against recursive bind mounts.
pub fn scan(
    root: &Path,
    cache: Option<&Path>,
    seed: u64,
    mut active: impl FnMut() -> bool,
    mut emit: impl FnMut(Index),
) -> io::Result<()> {
    use std::os::unix::fs::MetadataExt;
    let metadata = fs::metadata(root)?;
    let first = fs::read_dir(root)?;
    let mut stack = vec![((metadata.dev(), metadata.ino()), first)];
    let mut staged = false;
    if let Some(cache) = cache
        && let Some(old) = Index::load(cache, root)
        && !old.photos.is_empty()
    {
        emit(old);
        staged = true;
    }
    let mut sample = Sample::new(seed, INDEX_LIMIT);
    let start = Instant::now();
    let mut next = Duration::from_millis(12);
    let mut reports = 0;
    while let Some((_, dir)) = stack.last_mut() {
        if !active() {
            return Ok(());
        }
        let Some(entry) = dir.next() else {
            stack.pop();
            continue;
        };
        let Ok(entry) = entry else { continue };
        let Ok(t) = entry.file_type() else { continue };
        if t.is_dir() {
            if let Ok(meta) = entry.metadata() {
                let id = (meta.dev(), meta.ino());
                if !stack.iter().any(|(seen, _)| seen == &id)
                    && let Ok(iter) = fs::read_dir(entry.path())
                {
                    stack.push((id, iter));
                }
            }
        } else if t.is_file() && supported(Path::new(&entry.file_name())) {
            sample.push(entry.path());
            if !staged
                && reports < 3
                && (start.elapsed() >= next || (reports == 0 && sample.count >= 256))
            {
                emit(sample.snapshot(false));
                next = start.elapsed() + Duration::from_millis(250 << reports);
                reports += 1;
            }
        }
    }
    let index = sample.snapshot(true);
    if active() {
        emit(index.clone());
        if let Some(cache) = cache {
            let _ = index.save(cache, root);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn numeric_order_without_overflow() {
        let mut files = [
            "Image11.JPG",
            "image2.jpg",
            "Image10.jpg",
            "image02.jpg",
            "image123456789012345678901234567890.png",
        ];
        files.sort_by(|a, b| natural(a.as_ref(), b.as_ref()));
        assert_eq!(
            &files[..4],
            ["image2.jpg", "image02.jpg", "Image10.jpg", "Image11.JPG"]
        );
    }
    #[test]
    fn sampling_is_independent_of_traversal_and_depth() {
        let mut wins = [0u32; 20];
        for seed in 0..1000 {
            let mut a = Sample::new(seed, 4);
            let mut b = Sample::new(seed, 4);
            let path = |i| PathBuf::from(format!("{}{i}.jpg", "sub/".repeat(i)));
            for i in 0..20 {
                a.push(path(i));
                b.push(path(19 - i));
            }
            let result = a.snapshot(true);
            assert_eq!(result.photos, b.snapshot(true).photos);
            for item in result.photos.iter() {
                wins[item.components().count() - 1] += 1;
            }
        }
        assert!(wins.iter().all(|&w| (155..245).contains(&w)), "{wins:?}");
    }
    #[test]
    fn local_only() {
        assert_eq!(
            drop_path(b"# comment\r\nfile:///tmp/f%20x.JPG\r\n"),
            Some("/tmp/f x.JPG".into())
        );
        assert_eq!(drop_path(b"file://host/tmp/x.jpg"), None);
        assert_eq!(drop_path(b"https://example.org"), None);
    }
    #[test]
    fn loop_and_cache_revalidation() {
        let tmp = std::env::temp_dir().join(format!("locket-test-{}", fresh_seed()));
        let root = tmp.join("collection");
        let deep = root.join("a/b/c");
        fs::create_dir_all(&deep).unwrap();
        fs::write(deep.join("2.webp"), []).unwrap();
        fs::write(root.join("10.jpg"), []).unwrap();
        std::os::unix::fs::symlink(&root, deep.join("loop")).unwrap();
        let check = || {
            let mut events = vec![];
            scan(
                &root,
                Some(&tmp),
                12,
                || true,
                |i| events.push((i.count, i.complete)),
            )
            .unwrap();
            events
        };
        assert_eq!(check().last(), Some(&(2, true)));
        fs::remove_file(deep.join("2.webp")).unwrap();
        assert_eq!(check(), [(2, false), (1, true)]);
        assert_eq!(siblings(&root, None).unwrap().len(), 1);
        fs::remove_dir_all(tmp).unwrap();
    }
}
