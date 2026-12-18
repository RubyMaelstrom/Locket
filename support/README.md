These Rust sources come from RubyFile at
`f4825e4fec9dae870f52cbd20960e060834c0f00`. No network, installed RubyFile
executable or sibling checkout is required to build Locket.

* **rf-jpeg** supplies scaled DCT decoding and orientation. Locket exposes
  the TIFF orientation reader for PNG and WebP, reads embedded JPEG previews,
  adds a preview from progressive coefficients and checks for cancellation
  between scans.
* **rf-image** is trimmed to PNG, GIF, zlib, RGBA and resampling. Locket adds
  fixed-tap fast paths for opaque photos and comparison tests against the
  original resampler. The GIF decoder visits composited frames one at a
  time so a long animation need not be decoded into memory all at once.
* **rf-font** renders system fonts directly.
* **rf-xkb** translates the compositor's keymap. Locket omits the separate
  Compose file loader. The generated keysym data has an accompanying
  [notice](rf-xkb/NOTICE).

The FFmpeg poster and silent playback paths follow RubyFile's inline
video preview. For playback with sound, `src/video/mpv.rs` loads the
system mpv library at runtime and uses its audio clock to pace frames.

The trimmed Wayland client in `src/wayland` and Linux bindings in `src/sys.rs`
also derive from that revision. Locket adds fullscreen, presentation feedback,
cursor hiding, limits, and its own event loop. See the [Locket guide](../docs/guide.md)
for the runtime requirements.
