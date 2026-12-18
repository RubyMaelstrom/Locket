//! Small XDG files. Paths on disk are raw Unix bytes, including newlines.
use crate::geometry::Size;
use std::{
    env,
    ffi::{OsStr, OsString},
    fs::{self, OpenOptions},
    io::{self, Write},
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
};

#[derive(Default, Debug, Copy, Clone, Eq, PartialEq, Hash)]
pub enum Mode {
    Mosaic,
    #[default]
    Prints,
    Prism,
}

impl Mode {
    pub fn name(self) -> &'static str {
        match self {
            Self::Mosaic => "Mosaic",
            Self::Prints => "Prints",
            Self::Prism => "Prism",
        }
    }
    fn parse(s: &str) -> Option<Self> {
        match s.to_ascii_lowercase().as_str() {
            "prints" | "2" => Some(Self::Prints),
            "mosaic" | "1" => Some(Self::Mosaic),
            "prism" | "3" => Some(Self::Prism),
            _ => None,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Style {
    pub mode: Mode,
    pub light: u8,
    pub density: u8,
}
impl Default for Style {
    fn default() -> Self {
        Self {
            mode: Mode::Prints,
            light: 65,
            density: 55,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Prefs {
    pub style: Style,
    pub collection: Option<PathBuf>,
}
#[derive(Clone, Debug)]
pub struct Locations {
    pub prefs: Option<PathBuf>,
    pub cache: Option<PathBuf>,
    pub home: PathBuf,
}
impl Locations {
    pub fn xdg() -> Self {
        let home = env::var_os("HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute());
        let dir = |key: &str, fallback: &str| {
            env::var_os(key)
                .map(PathBuf::from)
                .filter(|p| p.is_absolute())
                .or_else(|| home.as_ref().map(|p| p.join(fallback)))
                .map(|p| p.join("locket"))
        };
        Self {
            prefs: dir("XDG_CONFIG_HOME", ".config").map(|p| p.join("settings")),
            cache: dir("XDG_CACHE_HOME", ".cache"),
            home: home.unwrap_or_else(|| "/".into()),
        }
    }
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    fs::DirBuilder::new()
        .mode(0o700)
        .recursive(true)
        .create(path)
}

/// Simultaneous viewers never see half a thumbnail or half a settings file.
pub fn atomic(path: &Path, data: &[u8]) -> io::Result<()> {
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let parent = path.parent().ok_or(io::ErrorKind::InvalidInput)?;
    private_dir(parent)?;
    let tmp = parent.join(format!(
        ".part-{}-{}",
        std::process::id(),
        SERIAL.fetch_add(1, Ordering::Relaxed)
    ));
    let mut file = OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    let res = file.write_all(data).and_then(|_| fs::rename(&tmp, path));
    if res.is_err() {
        let _ = fs::remove_file(tmp);
    }
    res
}

fn encode_path(path: &Path) -> String {
    let mut out = String::new();
    for &b in path.as_os_str().as_bytes() {
        if (32..127).contains(&b) && b != b'%' {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

pub fn decode_path(s: &[u8]) -> Option<PathBuf> {
    let mut out = Vec::with_capacity(s.len());
    let mut i = 0;
    while let Some(&b) = s.get(i) {
        if b == b'%' {
            let code = std::str::from_utf8(s.get(i + 1..i + 3)?).ok()?;
            out.push(u8::from_str_radix(code, 16).ok()?);
            i += 3;
        } else {
            out.push(b);
            i += 1;
        }
    }
    if out.contains(&0) {
        return None;
    }
    Some(PathBuf::from(OsString::from_vec(out)))
}

impl Prefs {
    pub fn read(file: Option<&Path>) -> Self {
        let mut p = Self::default();
        if let Some(file) = file
            && let Ok(s) = fs::read_to_string(file)
        {
            for line in s.lines() {
                let Some((key, v)) = line.split_once('=') else {
                    continue;
                };
                match key {
                    "collection" => {
                        p.collection = decode_path(v.as_bytes()).filter(|s| s.is_absolute())
                    }
                    "mode" => p.style.mode = Mode::parse(v).unwrap_or_default(),
                    "brightness" => {
                        if let Ok(n) = v.parse::<u8>() {
                            p.style.light = n.clamp(15, 100);
                        }
                    }
                    "density" => {
                        if let Ok(n) = v.parse::<u8>() {
                            p.style.density = n.min(100);
                        }
                    }
                    _ => {}
                }
            }
        }
        p
    }
    pub fn write(&self, file: &Path) -> io::Result<()> {
        let path = self
            .collection
            .as_deref()
            .map(encode_path)
            .unwrap_or_default();
        let Style {
            mode,
            light,
            density,
        } = self.style;
        atomic(
            file,
            format!(
                "collection={path}\nmode={}\nbrightness={light}\ndensity={density}\n",
                mode.name()
            )
            .as_bytes(),
        )
    }
}

#[derive(Debug, Default)]
pub struct Options {
    pub input: Option<PathBuf>,
    pub collection: Option<Option<PathBuf>>,
    pub remember: bool,
    pub seed: Option<u64>,
    pub size: Option<Size>,
    pub mode: Option<Mode>,
    pub light: Option<u8>,
    pub density: Option<u8>,
    pub fullscreen: bool,
    pub trace: bool,
    pub render: Option<PathBuf>,
    pub controls: bool,
    pub no_cache: bool,
}

pub const HELP: &str = "Locket   •   Wayland image and video viewer

Usage   locket [OPTIONS] [FILE | DIRECTORY]

  --collection DIR       Surrounds for this session only
  --set-collection DIR   Remember a default collection and open the viewer
  --no-collection        Ignore the default collection for this session
  --mode STYLE           Start with prints, mosaic or prism (default: Lights Out)
  --brightness N         Surround brightness, 15–100
  --density N            Sparse to crowded, 0–100
  --seed N               Reproduce a deal
  --size WIDTHxHEIGHT    Initial window size, or physical size with --render
  -f, --fullscreen       Start fullscreen
  --render FILE.png      Save a still without connecting to Wayland
  --controls             Include the floating strip in a still
  --no-cache             Disable the persistent index and thumbnails
  --trace                Print request, decode, commit and presentation timings
  -h, --help             Show this help
  -V, --version          Print version

← → / wheel    Browse siblings          Esc    Back from a print or menu
O / B / C      Open / browse / collection      1 2 3    Surround style
K    Play / pause     J / L    Seek −5 / +5 seconds     M    Mute     Shift+L    Loop video
S    Shuffle       F    Fullscreen       Space    Toggle Lights Out       Q    Quit";

impl Options {
    pub fn parse(args: impl Iterator<Item = OsString>) -> Result<Option<Self>, String> {
        let mut args = args.peekable();
        let mut opts = Self::default();
        let mut flags = true;
        while let Some(arg) = args.next() {
            let mut value = || {
                args.next()
                    .ok_or_else(|| format!("{} needs a value", arg.to_string_lossy()))
            };
            let path = |s: OsString| std::path::absolute(s).map_err(|e| e.to_string());
            let num = |s: &OsStr| {
                s.to_string_lossy()
                    .parse::<u64>()
                    .map_err(|_| format!("expected a number for {}", arg.to_string_lossy()))
            };
            match arg.to_str().filter(|_| flags) {
                Some("--") => flags = false,
                Some("-h" | "--help") => {
                    println!("{HELP}");
                    return Ok(None);
                }
                Some("-V" | "--version") => {
                    println!("locket {}", env!("CARGO_PKG_VERSION"));
                    return Ok(None);
                }
                Some("--seed") => opts.seed = Some(num(&value()?)?),
                Some("--brightness") => opts.light = Some(num(&value()?)?.clamp(15, 100) as u8),
                Some("--density") => opts.density = Some(num(&value()?)?.min(100) as u8),
                Some("--mode") => {
                    opts.mode = Some(
                        Mode::parse(&value()?.to_string_lossy())
                            .ok_or("choose prints, mosaic or prism")?,
                    )
                }
                Some("--size") => {
                    let val = value()?;
                    let (w, h) = val
                        .to_str()
                        .and_then(|s| s.split_once(['x', 'X', '×']))
                        .ok_or("expected WIDTHxHEIGHT")?;
                    let size = Size::new(w.parse().unwrap_or(0), h.parse().unwrap_or(0));
                    if !size.valid_view() {
                        return Err("invalid window size (maximum 32 Mi pixels)".into());
                    }
                    opts.size = Some(size);
                }
                Some("--render") => opts.render = Some(path(value()?)?),
                Some("--collection" | "--set-collection") => {
                    opts.remember = arg == "--set-collection";
                    opts.collection = Some(Some(path(value()?)?));
                }
                Some("--no-collection") => {
                    opts.collection = Some(None);
                    opts.remember = false;
                }
                Some("-f" | "--fullscreen") => opts.fullscreen = true,
                Some("--trace") => opts.trace = true,
                Some("--controls") => opts.controls = true,
                Some("--no-cache") => opts.no_cache = true,
                Some(s) if s.starts_with('-') => {
                    return Err(format!("unknown option {s:?}, try --help"));
                }
                _ => {
                    if opts.input.replace(path(arg)?).is_some() {
                        return Err("expected one file or directory".into());
                    }
                }
            }
        }
        Ok(Some(opts))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn paths_round_trip() {
        let p = Path::new(OsStr::from_bytes(b"/tmp/hello 50%\n=tail\xfe"));
        assert_eq!(decode_path(encode_path(p).as_bytes()).as_deref(), Some(p));
        assert_eq!(decode_path(b"/x/%00"), None);
        assert_eq!(decode_path(b"/x/%2"), None);
    }
    #[test]
    fn flags_accept_unusual_paths() {
        let opt = Options::parse(
            ["--size", "1280x720", "--seed", "0", "--", "-cat.png"]
                .into_iter()
                .map(OsString::from),
        )
        .unwrap()
        .unwrap();
        assert_eq!(opt.seed, Some(0));
        assert!(opt.input.unwrap().ends_with("-cat.png"));
        assert_eq!(opt.size, Some(Size::new(1280, 720)));
    }
}
