# Locket guide

## Build and open a file

From the project root, with Rust 1.90 or newer and the system WebP decoder
available to the linker, run

~~~sh
cargo build --release --locked --offline
./target/release/locket /path/to/photo.jpg
./target/release/locket /path/to/animation.gif
./target/release/locket /path/to/clip.mp4
~~~

Videos start playing when you open them or page to them. Click anywhere
on a finished video to replay it. To repeat continuously, click the loop
button beside the timeline or press **Shift+L**. Looping is off by default.
Your choice applies to videos in the current window. Animated GIFs always loop.

Video requires `ffprobe` and `ffmpeg` on PATH. For sound, install the
mpv playback library (`libmpv.so.2`). Locket loads it on demand. If the
library or audio output is unavailable, Locket shows a notice and plays
silently. Images and GIFs work without these dependencies.

Locket starts in **Lights Out** with dark margins. **Press C to choose a
collection** and click **Use for prints**. Press **Space** to reveal the
surrounds or hide them again. Locket remembers the folder and the last
style you chose. The files you page through stay in their own directory.
With an exact fit, even the accent disappears.

~~~sh
# Remember a collection, and view a different folder.
./target/release/locket --set-collection "$HOME/Pictures" /path/to/album

# Show Prints immediately with a temporary collection and a repeatable deal.
./target/release/locket --mode prints --collection /path/to/prints --seed 731 /path/to/photo.png

# Open the configured collection or bring up the local picker.
./target/release/locket
~~~

A directory argument starts at its first decodable image or video.
A file argument starts at that exact file. The arrow keys wrap within the
directory, in filename order with numeric runs compared by value. A configured
collection can contain nested folders. When opened without arguments, Locket
also looks below the root if the root has no usable files.

## Using the viewer

Move the pointer or press **Tab** for the floating controls. Click the flower
or right-click to open the file menu. The style button opens the brightness
and density sliders. A click on the picture hides or reveals the controls.
They fade out by themselves when you move away.

| Action | Keys or gesture |
| --- | --- |
| Previous / next | ← / →, ↑ / ↓, Page Up / Page Down, wheel |
| First / last | Home / End |
| Visit a print | Click its visible paper or photograph. Each film frame is separate |
| Return through the stack | Escape, Backspace, mouse Back or the floating return button |
| Play / pause a GIF or video | K or P |
| Replay a finished video | Click the video or press K |
| Toggle video looping | Shift+L or the loop button |
| Seek in a video | Click or drag the timeline, or use J / L to jump back / forward five seconds |
| Mute / restore video sound | M or the speaker button |
| Open file / browse folder / choose collection | O / B / C |
| Mosaic / Prints / Prism | 1 / 2 / 3 |
| Shuffle the pile and recheck the collection | S |
| Toggle Lights Out | Space |
| Dim / brighten | [ / ] |
| Fewer / more prints | − / + |
| Fullscreen | F, F11 or double-click the picture |
| Retry a file | R or click the error notice |
| Quit | Q or Ctrl+Q |

Escape closes a popup first. Each detour preserves the previous file, ordered
sibling list, position, deal, lights and style. Returning also restores
the playback position and pause state. Up to 32 detours are kept. The
collection stays the same unless you explicitly pick a new one. A new choice
applies to the whole stack. Use the small × next to the collection name to
forget it. A local file or directory can also be dropped onto the window.

In the picker, type to filter, use the arrows and Enter to open a row,
Backspace to go up, Ctrl+L to enter a path, Ctrl+U to clear it and Ctrl+H
to show hidden names. Ctrl+Enter chooses the current folder. Tab and
Shift+Tab move between controls. Use Enter to activate one and the arrow
keys to adjust a focused slider.

## Settings and disk use

Locket writes settings to **$XDG_CONFIG_HOME/locket/settings**, usually
**~/.config/locket/settings**. The plain text keys are `collection`, `mode`,
`brightness` (15–100, initially 65) and `density` (0–100, initially 55).
The folder is an absolute path, with percent escapes for literal percent
signs and non-printable or non-ASCII bytes. The flower menu and sliders
write these settings automatically. `--collection`, `--no-collection`,
`--mode`, `--density` and `--brightness` are temporary launch overrides.
Each new window starts in Lights Out unless you pass `--mode prints`,
`--mode mosaic` or `--mode prism`.

The rebuildable index and small image previews live under
**$XDG_CACHE_HOME/locket/**, usually **~/.cache/locket/**. They contain local
filenames and image data. Locket creates private directories and files,
uses atomic replacement and leaves the originals untouched. You can remove its
cache with Locket closed. `--no-cache` skips the persistent cache. `--trace`
is opt-in and includes filenames, seeds, decode timings and Wayland
presentation feedback when the compositor supplies it. For videos with
sound, it also reports the audio output, hardware decoder and libmpv's
estimate of audio/video sync error in milliseconds.

## File manager integration

Running from `target/release` is sufficient. The optional Make target installs
the binary, a single-file launcher and the Locket icon under `~/.local`.
The launcher uses the absolute install path so it also works in sessions with
a limited PATH. Installation leaves existing file associations alone.

~~~sh
make install
~~~

For a source-based package build, `make install PREFIX=/usr DESTDIR="$stage"`
stages the same files. To associate the formats after a local install,
choose Locket in the file manager's **Open With** settings.

After editing `packaging/locket.svg`, run `make icons` with `rsvg-convert`
to regenerate the included PNGs. Wayland uses the 64 px version embedded in
the binary. Building and installing need no SVG renderer.

## Dependencies and boundaries

| Layer | Requirements |
| --- | --- |
| Cargo | Four in-tree RubyFile support crates. No registry or Git dependencies, build scripts or network downloads |
| Link | The system `libwebpdecoder`, normal Linux C runtime, math library and compiler unwinder |
| Display | 64-bit Linux, Wayland with xdg-shell and shared memory, and a readable system TrueType or OpenType font for labels |
| Video only | `ffprobe` for metadata, `ffmpeg` for posters, paused seeks and silent playback, and `libmpv.so.2` at runtime for synchronized sound and picture. These read local files through `/proc/self/fd/` |
| Optional | A fontconfig `fc-match` fallback when the common font paths are absent. `LOCKET_FONT` can point to a preferred font file. Make and `install` are needed only for the optional installation target |

This checkout includes the needed [RubyFile sources](../support/README.md). It
builds independently of RubyFile and TRust. If your distribution only ships
the combined `libwebp` development library, use
`cargo build --release --locked --offline --features webp-full` or add
`CARGO_FLAGS=--features=webp-full` to Make. There is no browser, UI toolkit,
X11 backend or required GPU runtime in the viewer.

### Supported media

Locket decodes JPEG, PNG, WebP and GIF in process. APNG uses the default
image and animated WebP displays its first frame. Transparency is rendered
over a subtle checker. EXIF orientation is applied to JPEG, PNG and WebP.
Images, including GIFs, have a 96 MiB encoded size limit.

The picker, folder navigation and collections also recognize MP4, M4V,
MKV, WebM, MOV, QT, AVI, WMV, FLV, MPG, MPEG, M2V, TS, MTS, M2TS, 3GP
and OGV. Codec support depends on the local FFmpeg and mpv builds.
For videos with sound, one embedded mpv player schedules frames against
the audio output clock. It runs inside Locket's window with its own
settings, independent of your mpv configuration. Muting during playback
keeps the clock running.

Playback uses hardware decoding when available and can fall back to
software. Locket limits the video surface to the pixel count of a
3840 × 2160 frame. The silent FFmpeg path runs at up to 30 fps. The
timeline appears when the duration is known. Only the foreground plays.
Prints and `--render` use the first frame of a GIF or video.

Locket displays decoded 8-bit channels without ICC conversion or HDR tone
mapping. Wide-gamut images may differ from a colour-managed editor.
Font coverage depends on the system fonts. The small text renderer does not implement full complex-script shaping.

## Verification

~~~sh
cargo test --release --workspace --locked --offline
# Run the generated playback tests with FFmpeg and libmpv installed.
cargo test --release --locked --offline video_poster -- --ignored
cargo clippy --workspace --all-targets --all-features --locked --offline -- -D warnings
cargo fmt --all -- --check

# Use the actual compositor code without a display. Choose a new output path.
./target/release/locket --mode prints --seed 731 --size 1600x900 --collection /path/to/prints \
    --render /tmp/locket-proof.png /path/to/photo.jpg
~~~

`--size` specifies the requested logical window size, or physical pixels with
`--render`. Add `--controls` to show the floating controls in the saved image.
