//! Local video, following RubyFile's ffprobe / raw ffmpeg / ffplay approach.
//! All subprocesses and pipe reads belong to workers.
use crate::{
    files,
    geometry::Size,
    media::{CANCELLED, Motion, Picture, THUMB},
    sys,
};
use rf_image::RgbaImage;
use std::{
    fs::File,
    io::Read,
    os::{fd::AsRawFd, unix::fs::FileExt},
    path::Path,
    process::{Child, Command, Stdio},
    time::{Duration, Instant},
};

const MAX_FPS: f64 = 30.;

/// A named file may have no extension. Recognize common containers without
/// sending arbitrary files to ffprobe or reading an entire movie into RAM.
pub fn candidate(file: &File, path: &Path) -> bool {
    if files::image(path) {
        return false;
    }
    let mut head = [0; 12];
    if file.read_exact_at(&mut head, 0).is_ok() {
        if head.starts_with(b"GIF8")
            || head.starts_with(b"\xff\xd8")
            || head.starts_with(&rf_image::png::SIGNATURE)
            || &head[8..] == b"WEBP"
        {
            return false;
        }
        if &head[4..8] == b"ftyp"
            || head.starts_with(b"\x1a\x45\xdf\xa3")
            || head.starts_with(b"OggS")
            || head.starts_with(b"FLV")
            || head.starts_with(b"RIFF") && &head[8..] == b"AVI "
        {
            return true;
        }
    }
    files::video(path)
}

#[derive(Clone, Copy, Debug)]
pub struct Info {
    pub size: Size,
    pub duration: f64,
    pub audio: bool,
    pub fps: f64,
    start: f64,
    stream: u32,
}

fn parse(text: &str) -> Result<Info, String> {
    fn field<'a>(block: &'a str, key: &str) -> Option<&'a str> {
        block
            .lines()
            .find_map(|line| line.strip_prefix(key)?.strip_prefix('='))
    }
    let seconds = |block: &str, key| {
        field(block, key)
            .and_then(|v| v.parse::<f64>().ok())
            .filter(|v| v.is_finite())
            .unwrap_or(0.)
    };
    let format = text.split_once("[FORMAT]").map_or("", |(_, f)| f);
    let mut streams = text
        .split("[STREAM]")
        .skip(1)
        .filter_map(|s| s.split_once("[/STREAM]").map(|(s, _)| s));
    let audio = streams
        .clone()
        .any(|s| field(s, "codec_type") == Some("audio"));
    let video = streams
        .find(|s| {
            field(s, "codec_type") == Some("video")
                && field(s, "DISPOSITION:attached_pic") != Some("1")
        })
        .ok_or("No playable video stream")?;
    let number = |key| {
        field(video, key)
            .and_then(|n| n.parse::<u32>().ok())
            .ok_or("Invalid video stream")
    };
    let (mut w, mut h) = (number("width")?, number("height")?);
    if w == 0 || h == 0 || w.max(h) > 32768 || w as u64 * h as u64 > 1 << 27 {
        return Err("Invalid video dimensions".into());
    }
    if let Some((a, b)) = field(video, "sample_aspect_ratio").and_then(|s| s.split_once(':'))
        && let (Ok(a), Ok(b)) = (a.parse::<u32>(), b.parse::<u32>())
        && a > 0
        && b > 0
    {
        w = (w as f64 * a as f64 / b as f64).round().max(1.) as u32;
    }
    if w > 131072 || w as u64 * h as u64 > 1 << 27 {
        return Err("Invalid video aspect ratio".into());
    }
    let rotation = field(video, "rotation")
        .or_else(|| field(video, "TAG:rotate"))
        .and_then(|v| v.parse::<f64>().ok())
        .unwrap_or(0.);
    if rotation.round().rem_euclid(180.) == 90. {
        std::mem::swap(&mut w, &mut h);
    }
    let mut duration = seconds(video, "duration");
    if duration <= 0. {
        duration = seconds(format, "duration");
    }
    let fps = field(video, "avg_frame_rate")
        .and_then(|s| s.split_once('/'))
        .and_then(|(n, d)| Some(n.parse::<u32>().ok()? as f64 / d.parse::<u32>().ok()? as f64))
        .filter(|rate| rate.is_finite() && *rate >= 1.)
        .unwrap_or(MAX_FPS)
        .min(MAX_FPS);
    Ok(Info {
        fps,
        size: Size::new(w, h),
        duration: duration.max(0.),
        start: seconds(format, "start_time"),
        audio,
        stream: number("index")?,
    })
}

// Give each tool the already validated file, seekable via procfs. Never
// interpret a filename as an option, URL, sequence pattern or playlist.
fn input(cmd: &mut Command) -> &mut Command {
    cmd.args([
        "-protocol_whitelist",
        "file",
        "-format_whitelist",
        "mov,mp4,m4a,3gp,3g2,mj2,matroska,webm,avi,asf,flv,mpeg,mpegts,mpegvideo,ogg",
        "-i",
        "/proc/self/fd/0",
    ])
}

pub struct Process(Child);
impl Drop for Process {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl Process {
    pub fn failed(&mut self) -> bool {
        matches!(self.0.try_wait(), Ok(Some(status)) if !status.success())
    }

    fn start(cmd: &mut Command, file: &File, pipe: bool) -> Result<Self, String> {
        cmd.stdin(file.try_clone().map_err(|e| e.to_string())?)
            .stdout(if pipe { Stdio::piped() } else { Stdio::null() })
            .stderr(Stdio::null())
            .spawn()
            .map(Self)
            .map_err(|e| {
                let tool = cmd.get_program().to_string_lossy();
                if e.kind() == std::io::ErrorKind::NotFound {
                    format!("Video needs {tool} · check your FFmpeg installation")
                } else {
                    format!("Could not start {tool} · {e}")
                }
            })
    }
    /// Bound both output and time. A blocking read_exact could hold a decode
    /// slot indefinitely after the user paged away from a damaged movie.
    fn read(&mut self, buf: &mut [u8], stale: &impl Fn() -> bool) -> Result<usize, String> {
        let out = self.0.stdout.as_mut().unwrap();
        let mut poll = [sys::pollfd {
            fd: out.as_raw_fd(),
            events: sys::POLLIN,
            revents: 0,
        }];
        let start = Instant::now();
        let mut used = 0;
        while used < buf.len() {
            if stale() {
                return Err(CANCELLED.into());
            }
            if start.elapsed() >= Duration::from_secs(12) {
                return Err("Video decoder timed out".into());
            }
            if sys::poll_fds(&mut poll, 40).map_err(|e| e.to_string())? == 0 {
                continue;
            }
            let n = out.read(&mut buf[used..]).map_err(|e| e.to_string())?;
            if n == 0 {
                break;
            }
            used += n;
        }
        Ok(used)
    }
}

fn probe(file: &File, stale: &impl Fn() -> bool) -> Result<Info, String> {
    let mut cmd = Command::new("ffprobe");
    cmd.args(["-v", "error", "-show_entries",
        "format=duration,start_time:stream=index,codec_type,width,height,sample_aspect_ratio,avg_frame_rate,duration:stream_disposition=attached_pic:stream_tags=rotate:stream_side_data=rotation",
        "-of", "default"]);
    let mut child = Process::start(input(&mut cmd), file, true)?;
    let mut buf = vec![0; 128 << 10];
    let n = child.read(&mut buf, stale)?;
    if n == buf.len() {
        return Err("Too many video streams".into());
    }
    parse(&String::from_utf8_lossy(&buf[..n]))
}

pub struct Decoder {
    child: Process,
    pub image: RgbaImage,
}

impl Decoder {
    pub fn new(
        file: &File,
        info: Info,
        view: Option<Size>,
        at: f64,
        single: bool,
    ) -> Result<Self, String> {
        let mut size = view
            .unwrap_or(Size::new(THUMB, THUMB))
            .fit(info.size)
            .size();
        if size.w > info.size.w || size.h > info.size.h {
            size = info.size;
        }
        // Keep raw pipe traffic and the working set bounded on large displays.
        if size.pixels() > 3840 * 2160 {
            let k = (3840. * 2160. / size.pixels() as f64).sqrt();
            size = Size::new((size.w as f64 * k) as u32, (size.h as f64 * k) as u32);
        }
        let mut cmd = Command::new("ffmpeg");
        cmd.args([
            "-v",
            "error",
            "-nostdin",
            "-threads",
            "2",
            "-filter_threads",
            "1",
        ]);
        if at > 0. {
            cmd.args(["-ss", &format!("{at:.6}")]);
        }
        input(&mut cmd).args(["-map", &format!("0:{}", info.stream), "-an", "-sn", "-dn"]);
        let mut filter = format!("scale={}:{}:flags=bilinear", size.w, size.h);
        if single {
            cmd.args(["-frames:v", "1"]);
        } else {
            filter = format!("fps={:.6}:eof_action=pass,{filter}", info.fps);
        }
        cmd.args([
            "-vf", &filter, "-threads", "1", "-f", "rawvideo", "-pix_fmt", "rgba", "-",
        ]);
        Ok(Self {
            child: Process::start(&mut cmd, file, true)?,
            image: RgbaImage::new(size.w, size.h).map_err(|e| e.to_string())?,
        })
    }

    pub fn next(&mut self, stale: &impl Fn() -> bool) -> Result<bool, String> {
        let n = self.child.read(&mut self.image.pixels, stale)?;
        if n == self.image.pixels.len() {
            return Ok(true);
        }
        if n > 0 {
            return Err("Incomplete video frame".into());
        }
        Ok(false)
    }
}

pub fn poster(
    file: &File,
    view: Option<Size>,
    stale: impl Fn() -> bool,
) -> Result<Picture, String> {
    let info = probe(file, &stale)?;
    if stale() {
        return Err(CANCELLED.into());
    }
    let mut decoder = Decoder::new(file, info, view, 0., true)?;
    if !decoder.next(&stale)? {
        return Err("Cannot decode the first video frame".into());
    }
    let mut poster = Picture::new(&decoder.image, info.size);
    if view.is_some() {
        poster.motion = Motion::Video(info);
    }
    Ok(poster)
}

pub fn audio(file: &File, info: Info, at: f64) -> Result<Process, String> {
    let mut cmd = Command::new("ffplay");
    cmd.args(["-nodisp", "-autoexit", "-vn", "-sn", "-loglevel", "quiet"]);
    // ffplay seeks to a preceding keyframe. Trim the leading audio samples
    // as well, especially when resuming a clip with long GOPs.
    if at > 0. {
        cmd.args([
            "-ss",
            &format!("{at:.6}"),
            "-af",
            &format!("atrim=start={:.6}", at + info.start),
        ]);
    }
    Process::start(input(&mut cmd), file, false)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_album_art_and_uses_display_aspect_and_rotation() {
        let info = parse(
            "[STREAM]
index=0
codec_type=video
width=128
height=128
DISPOSITION:attached_pic=1
[/STREAM]
[STREAM]
index=1
codec_type=audio
[/STREAM]
[STREAM]
index=2
codec_type=video
width=720
height=576
sample_aspect_ratio=16:15
avg_frame_rate=25/1
[SIDE_DATA]
rotation=-90
[/SIDE_DATA]
[/STREAM]
[FORMAT]
duration=90.5
[/FORMAT]",
        )
        .unwrap();
        assert_eq!(info.stream, 2);
        assert_eq!(info.size, Size::new(576, 768));
        assert!(info.audio);
        assert_eq!(info.fps, 25.);
        assert_eq!(info.duration, 90.5);
    }

    #[test]
    fn missing_video_and_invalid_dimensions_fail_before_allocating() {
        assert!(parse("[STREAM]\ncodec_type=audio\n[/STREAM]").is_err());
        for w in ["0", "4294967295", "N/A"] {
            assert!(
                parse(&format!(
                    "[STREAM]\nindex=2\ncodec_type=video\nwidth={w}\nheight=1\n[/STREAM]"
                ))
                .is_err()
            );
        }
        let clip = parse("[STREAM]\nindex=0\ncodec_type=video\nwidth=1\nheight=1\navg_frame_rate=0/0\nduration=NaN\n[/STREAM]").unwrap();
        assert_eq!(clip.fps, MAX_FPS);
        assert_eq!(clip.duration, 0.);
    }
}
