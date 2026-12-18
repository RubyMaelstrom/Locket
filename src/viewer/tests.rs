//! Exercise the worker pool and viewer together without a display or home directory.
use super::*;
use crate::pixels::Raster;
use std::{fs, path::PathBuf, time::Duration};

struct Temp(PathBuf);
impl Temp {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "locket-test-{}-{}",
            std::process::id(),
            files::fresh_seed()
        ));
        fs::create_dir_all(&path).unwrap();
        Self(path)
    }
    fn image(&self, file: &str, color: u32) -> PathBuf {
        let path = self.0.join(file);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, Raster::new(Size::new(84, 126), color).png()).unwrap();
        path
    }
    fn dirs(&self) -> Locations {
        Locations {
            prefs: Some(self.0.join("config/settings")),
            cache: Some(self.0.join("cache")),
            home: self.0.clone(),
        }
    }
    fn viewer(&self, input: Option<PathBuf>, collection: Option<PathBuf>) -> Viewer {
        let opts = Options {
            input,
            seed: Some(731),
            collection: collection.map(Some),
            ..Options::default()
        };
        Viewer::new(&opts, &self.dirs(), Size::new(384, 216), Trace::start()).unwrap()
    }
}
impl Drop for Temp {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn wait(v: &mut Viewer, predicate: impl Fn(&Viewer) -> bool) {
    let end = Instant::now() + Duration::from_secs(6);
    loop {
        if v.post_frame {
            v.after_frame();
        }
        if predicate(v) {
            return;
        }
        let update = v
            .work
            .rx
            .recv_timeout(end.saturating_duration_since(Instant::now()))
            .unwrap_or_else(|e| {
                panic!(
                    "waiting for {} failed {e}, loading {} pending {} prints {} error {:?}",
                    v.title(),
                    v.loading,
                    v.book().pending,
                    v.table.pending(),
                    v.error
                );
            });
        v.update(update);
    }
}
fn settled(v: &mut Viewer) {
    wait(v, |v| {
        !v.loading && !v.book().pending && v.index.complete && v.table.complete()
    });
    assert!(v.error.is_none(), "{:?}", v.error);
}
fn frame(v: &Viewer) -> Vec<u32> {
    let mut pixels = vec![0; v.view.pixels()];
    v.scene(&mut pixels, None);
    pixels
}

#[test]
fn foreground_first_numeric_paging_reverse_and_deletion() {
    let t = Temp::new();
    let a = t.image("folder/2.png", 0xff221122);
    let b = t.image("folder/10.png", 0xff331133);
    let c = t.image("folder/11.png", 0xff441144);
    t.image("elsewhere/other.png", 0xff123456);
    let mut v = t.viewer(Some(b.clone()), None);
    while v.loading {
        let msg = v.work.rx.recv_timeout(Duration::from_secs(4)).unwrap();
        v.update(msg);
    }
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), b);
    assert!(v.book().pending);
    assert!(v.listing.is_none() && v.scan_ticket == 0);
    settled(&mut v);
    assert_eq!(v.book().list.len(), 3);
    assert_eq!(v.book().pos, 1);
    let reference = frame(&v);
    v.page(-1);
    assert_eq!(frame(&v), reference);
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), a);
    v.page(1);
    settled(&mut v);
    v.page(1);
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), c);
    for _ in 0..40 {
        v.page(1);
    }
    for _ in 0..17 {
        v.page(-1);
    }
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), b);
    assert_eq!(frame(&v), reference);
    fs::remove_file(&c).unwrap();
    v.page(1);
    wait(&mut v, |v| v.error.is_some());
    assert_eq!(frame(&v), reference);
    v.page(1);
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), a);
}

#[test]
fn lights_out_defers_the_saved_collection_until_revealed() {
    let t = Temp::new();
    let main = t.image("album/main.png", 0xffaabbcc);
    t.image("side/print.png", 0xff778899);
    let dirs = t.dirs();
    let prefs = Prefs {
        style: Style {
            mode: Mode::Prism,
            ..Style::default()
        },
        collection: Some(t.0.join("side")),
    };
    prefs.write(dirs.prefs.as_deref().unwrap()).unwrap();
    let mut v = t.viewer(Some(main.clone()), None);
    settled(&mut v);
    assert!(v.nav.here.dark);
    assert_eq!(v.count(), None);
    assert!(v.hit(20, 20).is_none());
    let dark = frame(&v);
    assert_eq!(dark[0], crate::board::DARK);
    v.dark();
    settled(&mut v);
    assert_eq!(v.style().mode, Mode::Prism);
    assert_eq!(v.count(), Some(1));
    assert!(v.table.visible().is_some());
    v.dark();
    assert_eq!(frame(&v), dark);

    let opts = Options {
        input: Some(main),
        mode: Some(Mode::Prints),
        ..Options::default()
    };
    let mut explicit = Viewer::new(&opts, &dirs, v.view, Trace::start()).unwrap();
    settled(&mut explicit);
    assert!(!explicit.nav.here.dark);
    assert_eq!(explicit.style().mode, Mode::Prints);
    assert!(explicit.table.visible().is_some());
    assert_eq!(Prefs::read(dirs.prefs.as_deref()), prefs);
}

#[test]
fn nested_detours_restore_the_exact_pixels_and_navigation_context() {
    let t = Temp::new();
    let a = t.image("album/10.png", 0xffa33377);
    t.image("album/2.png", 0xffb23456);
    t.image("album/11.png", 0xff432167);
    for i in 0..36 {
        t.image(
            &format!("prints/{}/{}.png", i % 4, i),
            0xff123456 + i * 1234,
        );
    }
    let mut v = t.viewer(Some(a), Some(t.0.join("prints")));
    v.set_style(Mode::Prints);
    settled(&mut v);
    let click = |v: &mut Viewer| {
        let path = v.hit(48, 97).or_else(|| v.hit(342, 115)).unwrap().1;
        v.visit(path.clone());
        settled(v);
        assert_eq!(v.book().current(), Some(&path));
        assert_eq!(v.book().list.len(), 9);
        assert!(v.book().list.iter().all(|p| p.parent() == path.parent()));
        assert!(!v.nav.here.deal.visible().contains(&path));
    };
    let first = (v.nav.here.clone(), frame(&v));
    click(&mut v);
    v.page(1);
    settled(&mut v);
    v.shuffle();
    settled(&mut v);
    let second = (v.nav.here.clone(), frame(&v));
    click(&mut v);
    v.set_style(Mode::Prism);
    v.set_level(false, 31);
    settled(&mut v);
    assert!(v.back());
    settled(&mut v);
    assert_eq!(v.nav.here, second.0);
    assert!(frame(&v) == second.1);
    assert!(v.back());
    settled(&mut v);
    assert_eq!(v.nav.here, first.0);
    assert!(frame(&v) == first.1);
    assert_eq!(v.collection.as_deref(), Some(t.0.join("prints").as_path()));
}

#[test]
fn folders_broken_first_empty_missing_and_recovery() {
    let t = Temp::new();
    let first = t.image("album/2.png", 0xff117733);
    fs::write(t.0.join("album/1.jpg"), b"not JPEG").unwrap();
    let mut v = t.viewer(Some(t.0.join("album")), Some(t.0.join("missing")));
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), first);
    assert!(v.table.visible().is_none());
    let empty = t.0.join("empty");
    fs::create_dir(&empty).unwrap();
    v.open(empty.clone().into());
    wait(&mut v, |v| v.error.is_some());
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), first);
    let later = t.image("empty/1.png", 0xff442211);
    v.retry();
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), later);
    v.choose(Some(t.0.join("missing").into()));
    wait(&mut v, |v| v.index.complete);
    assert!(v.table.visible().is_none());
}

#[test]
fn remembered_collection_descends_past_bad_candidates() {
    let t = Temp::new();
    let root = t.0.join("collection");
    let first = t.image("collection/d/e/f/2.png", 0xff453263);
    fs::write(root.join("a.jpg"), b"bad").unwrap();
    fs::write(root.join("d/b.png"), b"bad").unwrap();
    let mut v = t.viewer(None, None);
    assert!(v.needs_picker);
    v.choose(Some(root.clone().into()));
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), first);
    v.set_level(false, 40);
    v.set_level(true, 82);
    drop(v);
    let mut v = t.viewer(None, None);
    settled(&mut v);
    assert_eq!(v.collection.as_deref(), Some(root.as_path()));
    assert_eq!(v.book().list.len(), 1);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), first);
    assert_eq!(v.style().light, 40);
    assert_eq!(v.style().density, 82);
}

#[test]
fn no_repeated_files_including_hard_links_and_in_place_invalidation() {
    let t = Temp::new();
    let main = t.image("album/img.png", 0xffaaffcc);
    let other = t.image("prints/other.png", 0xff336644);
    fs::hard_link(&main, t.0.join("prints/alias.png")).unwrap();
    let mut v = t.viewer(Some(main), Some(t.0.join("prints")));
    v.set_style(Mode::Prints);
    settled(&mut v);
    assert_eq!(v.nav.here.deal.visible().len(), 1);
    assert_eq!(v.nav.here.deal.visible()[0].as_ref(), other);
    let colors = |v: &Viewer| {
        v.table
            .visible()
            .unwrap()
            .plan
            .images
            .iter()
            .flatten()
            .map(|img| img.raster.data[0])
            .collect::<Vec<_>>()
    };
    assert_eq!(colors(&v), [0xff336644]);
    t.image("prints/other.png", 0xff574317);
    v.shuffle();
    settled(&mut v);
    assert_eq!(colors(&v), [0xff574317]);
}

#[test]
fn exact_fit_defers_even_the_index_until_a_resize_exposes_prints() {
    let t = Temp::new();
    let file = t.image("album/first.png", 0xff6a7498);
    t.image("side/print.png", 0xffa56142);
    let mut v = t.viewer(Some(file), Some(t.0.join("side")));
    v.set_style(Mode::Prints);
    v.resize(Size::new(120, 180));
    settled(&mut v);
    assert_eq!(v.count(), None);
    assert!(v.table.visible().is_none());
    assert!(frame(&v).iter().all(|&p| p == 0xff6a7498));
    v.resize(Size::new(380, 214));
    settled(&mut v);
    assert_eq!(v.count(), Some(1));
    assert!(v.table.visible().unwrap().shows_print(v.rect().unwrap()));
}

#[test]
fn selecting_a_new_collection_inside_a_detour_keeps_it_after_return() {
    let t = Temp::new();
    let original = t.image("work/item.png", 0xff22aabb);
    let visit = t.image("garden/one.png", 0xffddaaff);
    let replacement = t.image("sea/two.png", 0xff123454);
    let mut v = t.viewer(Some(original.clone()), Some(t.0.join("garden")));
    settled(&mut v);
    v.visit(visit.into());
    settled(&mut v);
    v.choose(Some(t.0.join("sea").into()));
    settled(&mut v);
    v.back();
    settled(&mut v);
    assert_eq!(v.shown.as_ref().unwrap().path.as_ref(), original);
    assert_eq!(v.nav.here.deal.visible()[0].as_ref(), replacement);
    assert_eq!(v.collection.as_deref(), Some(t.0.join("sea").as_path()));
}

// Two 1×1 LZW frames, red then green, with distinct delays.
fn gif(animated: bool) -> Vec<u8> {
    let mut bytes = b"GIF89a\x01\0\x01\0\x80\0\0\xff\0\0\0\xff\0".to_vec();
    for (delay, data) in [(5, 0x44), (15, 0x4c)] {
        bytes.extend([
            0x21, 0xf9, 4, 0, delay, 0, 0, 0, 0x2c, 0, 0, 0, 0, 1, 0, 1, 0, 0, 2, 2, data, 1, 0,
        ]);
        if !animated {
            break;
        }
    }
    bytes.push(0x3b);
    bytes
}

fn playback(v: &mut Viewer, predicate: impl Fn(&Viewer) -> bool) {
    let end = Instant::now() + Duration::from_secs(5);
    loop {
        v.work.wake.drain();
        v.tick_playback();
        assert!(v.message.is_none(), "{:?}", v.message);
        if predicate(v) {
            return;
        }
        let mut fd = [crate::sys::pollfd {
            fd: v.work.wake.raw(),
            events: crate::sys::POLLIN,
            revents: 0,
        }];
        assert!(
            Instant::now() < end,
            "playback stalled at {}",
            v.player.position
        );
        crate::sys::poll_fds(&mut fd, 50).unwrap();
    }
}

#[test]
fn animated_gifs_play_loop_pause_and_stop_on_page() {
    let t = Temp::new();
    let album = t.0.join("album");
    fs::create_dir(&album).unwrap();
    fs::write(album.join("2.GIF"), gif(true)).unwrap();
    fs::write(album.join("10.gif"), gif(false)).unwrap();
    let mut v = t.viewer(Some(album), None);
    settled(&mut v);
    assert!(v.player.playing);
    let id = v.request;
    let color = |v: &Viewer| frame(v)[v.view.pixels() / 2 + v.view.w as usize / 2];
    assert_eq!(color(&v), 0xffff0000);
    playback(&mut v, |v| v.player.position == 0.05);
    assert_eq!(color(&v), 0xff00ff00);
    v.control(Control::Toggle);
    v.resize(Size::new(280, 180));
    assert_eq!(v.request, id);
    assert!(!v.player.playing);
    assert_eq!(color(&v), 0xff00ff00);
    v.visit(t.image("detour/photo.png", 0xff553377).into());
    settled(&mut v);
    assert!(v.back());
    settled(&mut v);
    playback(&mut v, |v| v.shown.as_ref().unwrap().frame.is_some());
    assert!(!v.player.playing);
    assert_eq!(color(&v), 0xff00ff00);
    v.control(Control::Toggle);
    playback(&mut v, |v| v.player.position == 0.);
    assert_eq!(color(&v), 0xffff0000);
    v.page(1);
    assert!(!v.player.playing);
    settled(&mut v);
    assert!(matches!(v.motion(), Motion::Still));
    v.tick_playback();
    assert!(v.shown.as_ref().unwrap().frame.is_none());
    v.page(-1);
    settled(&mut v);
    assert!(v.player.playing);
}

#[test]
fn animated_prints_are_still_until_visited() {
    let t = Temp::new();
    let main = t.image("album/main.png", 0xff335577);
    let prints = t.0.join("prints");
    fs::create_dir(&prints).unwrap();
    let path = prints.join("visit.gif");
    fs::write(&path, gif(true)).unwrap();
    let mut v = t.viewer(Some(main), Some(prints));
    v.set_style(Mode::Prints);
    settled(&mut v);
    let board = v.table.visible().unwrap();
    let print = board.plan.images[0].as_ref().unwrap();
    assert!(matches!(print.motion, Motion::Still));
    assert_eq!(print.raster.data, [0xffff0000]);
    v.visit(path.into());
    settled(&mut v);
    playback(&mut v, |v| v.player.position > 0.);
    assert!(v.back());
    settled(&mut v);
    assert!(!v.player.playing);
    assert!(matches!(v.motion(), Motion::Still));
}

fn make_video(t: &Temp, audio: bool) -> PathBuf {
    let clip = t.0.join("2 sample.MP4");
    let mut encoder = std::process::Command::new("ffmpeg");
    encoder.args([
        "-nostdin",
        "-v",
        "error",
        "-f",
        "lavfi",
        "-i",
        "testsrc2=size=96x64:rate=8:duration=1",
    ]);
    if audio {
        encoder.args([
            "-f",
            "lavfi",
            "-i",
            "anullsrc=r=48000:cl=stereo:d=1",
            "-c:a",
            "aac",
        ]);
    }
    assert!(
        encoder
            .args(["-c:v", "mpeg4", "-threads", "1"])
            .arg(&clip)
            .status()
            .unwrap()
            .success()
    );
    clip
}

#[test]
#[ignore = "requires libmpv.so.2, ffmpeg and ffprobe with MPEG-4 and AAC"]
fn video_poster_and_timed_audio_playback_share_the_selected_stream() {
    use crate::video::{
        self,
        mpv::{Playback, Update},
    };
    use std::sync::atomic::{AtomicBool, Ordering};

    let t = Temp::new();
    let clip = make_video(&t, true);
    let file = crate::media::open(&clip).unwrap();
    let view = Size::new(64, 48);
    let poster = video::poster(&file, Some(view), || false).unwrap();
    let Motion::Video(info) = poster.motion else {
        panic!("missing video metadata")
    };
    assert!(info.audio);
    // The test build selects mpv's clocked null output, never the desktop device.
    let mute = AtomicBool::new(false);
    let mut playback = Playback::start(&file, info, view, 0.25, Trace::start()).unwrap();
    let mut positions = vec![];
    let mut saw_audio = false;
    let mut first = None;
    let mut last = None;
    let start = Instant::now();
    loop {
        match playback
            .next(&mute, || start.elapsed() > Duration::from_secs(5))
            .unwrap()
        {
            Update::Frame(frame, pos) => {
                assert_eq!(frame.size, poster.raster.size);
                assert!(frame.data.iter().all(|p| *p >> 24 == 255));
                positions.push(pos);
                first.get_or_insert_with(|| frame.data.clone());
                last = Some(frame.data);
                mute.store(positions.len() == 2, Ordering::Relaxed);
            }
            Update::Silent => saw_audio = true,
            Update::End => break,
        }
    }
    assert!(saw_audio);
    assert!(positions.len() >= 4, "{positions:?}");
    assert!(
        positions[0] >= 0.24 && *positions.last().unwrap() >= 0.75,
        "{positions:?}"
    );
    assert_ne!(first, last);
    assert!(start.elapsed() >= Duration::from_millis(500));
    drop(playback);
    let mut restarted = Playback::start(&file, info, view, 0., Trace::start()).unwrap();
    assert!(matches!(restarted.next(&mute, ||true),Err(e) if e==crate::media::CANCELLED));
}

#[test]
#[ignore = "requires ffmpeg and ffprobe with the testsrc2 filter and MPEG-4 encoder"]
fn video_poster_seek_resume_end_replay_and_page() {
    let t = Temp::new();
    let clip = make_video(&t, false);
    // A sparse tail puts this valid video over the still-image input limit.
    fs::OpenOptions::new()
        .write(true)
        .open(&clip)
        .unwrap()
        .set_len(120 << 20)
        .unwrap();
    let unnamed = t.0.join("clip");
    fs::hard_link(&clip, &unnamed).unwrap();
    t.image("10.png", 0xff225544);
    let mut v = t.viewer(Some(clip), None);
    settled(&mut v);
    assert_eq!(v.book().list.len(), 2);
    let Motion::Video(info) = v.motion() else {
        panic!("missing video metadata")
    };
    assert_eq!(info.size, Size::new(96, 64));
    assert!(!info.audio);
    assert!(v.player.playing);
    assert!(!v.player.looping);
    v.control(Control::Toggle);
    let poster = frame(&v);
    v.control(Control::Seek(0.5));
    playback(&mut v, |v| v.shown.as_ref().unwrap().frame.is_some());
    assert!(frame(&v) != poster);
    assert!(!v.player.playing);
    v.control(Control::Toggle);
    playback(&mut v, |v| v.player.position > 0.5);
    v.control(Control::Toggle);
    let pos = v.player.position;
    assert!(!v.player.playing);
    v.resize(Size::new(352, 260));
    assert_eq!(v.player.position, pos);
    v.visit(t.0.join("10.png").into());
    settled(&mut v);
    assert!(v.back());
    settled(&mut v);
    playback(&mut v, |v| v.shown.as_ref().unwrap().frame.is_some());
    assert!(!v.player.playing);
    assert_eq!(v.player.position, pos);
    assert!(!v.can_replay_at(176, 130));
    v.control(Control::Seek(5.));
    v.control(Control::Toggle);
    playback(&mut v, |v| v.player.ended);
    assert!(!v.player.playing);
    assert!(v.can_replay_at(176, 130));
    assert!(!v.can_replay_at(176, 0));
    v.control(Control::Toggle);
    assert_eq!(v.player.position, 0.);
    assert!(!v.can_replay_at(176, 130));
    playback(&mut v, |v| v.player.position > 0.);
    v.page(1);
    settled(&mut v);
    v.tick_playback();
    assert!(!v.player.playing);
    assert!(v.shown.as_ref().unwrap().frame.is_none());
    v.open(unnamed.into());
    settled(&mut v);
    assert!(matches!(v.motion(), Motion::Video(_)));
    assert!(v.player.playing);
}

#[test]
#[ignore = "requires ffmpeg and ffprobe with the testsrc2 filter and MPEG-4 encoder"]
fn video_poster_stays_still_in_proofs_and_loops_only_in_foreground() {
    let t = Temp::new();
    let clip = make_video(&t, false);
    let opts = Options {
        input: Some(clip.clone()),
        render: Some(t.0.join("proof.png")),
        ..Options::default()
    };
    let mut proof = Viewer::new(&opts, &t.dirs(), Size::new(320, 200), Trace::start()).unwrap();
    settled(&mut proof);
    assert!(!proof.player.playing);
    assert!(proof.shown.as_ref().unwrap().frame.is_none());
    drop(proof);

    let photo = t.image("10.png", 0xff225544);
    let mut v = t.viewer(Some(photo), None);
    settled(&mut v);
    assert!(!v.player.playing);
    v.page(-1);
    settled(&mut v);
    assert_eq!(v.book().current().unwrap().as_ref(), clip);
    assert!(v.player.playing);
    playback(&mut v, |v| v.player.position >= 0.25);
    let pos = v.player.position;
    v.control(Control::Loop);
    assert!(v.player.looping);
    assert_eq!(v.player.position, pos);
    playback(&mut v, |v| v.player.position < pos);
    assert!(v.player.playing && !v.player.ended);
    playback(&mut v, |v| v.player.position >= 0.125);
    v.control(Control::Toggle);
    v.control(Control::Loop);
    assert!(!v.player.looping && !v.player.playing);
    v.control(Control::Toggle);
    playback(&mut v, |v| v.player.ended);
    v.control(Control::Loop);
    assert!(v.player.looping && v.player.playing);
    assert_eq!(v.player.position, 0.);
    v.page(1);
    settled(&mut v);
    assert!(!v.player.playing);
    assert!(v.player.looping);
    v.page(-1);
    settled(&mut v);
    assert!(v.player.playing && v.player.looping);
}

#[test]
fn mixed_folder_picker_siblings_and_collection_agree() {
    let t = Temp::new();
    let names = ["1.GIF", "2.png", "9.WeBm", "10.mp4", "11.mkv", "12.MOV"];
    for name in names.into_iter().chain(["unsupported.txt", "audio.mp3"]) {
        fs::write(t.0.join(name), []).unwrap();
    }
    let expected = names.map(|name| Photo::from(t.0.join(name)));
    let listing = files::picker(&t.0, false, false).unwrap();
    assert_eq!(listing.images, names.len());
    assert_eq!(
        listing
            .entries
            .into_iter()
            .map(|item| item.path)
            .collect::<Vec<_>>(),
        expected
    );
    assert_eq!(files::siblings(&t.0, None).unwrap().as_slice(), expected);
    let mut index = Index::default();
    files::scan(&t.0, None, 1, || true, |idx| index = idx).unwrap();
    assert!(index.complete);
    assert_eq!(index.photos.as_slice(), expected);
}
