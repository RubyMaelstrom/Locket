mod board;
mod cache;
mod config;
mod files;
mod geometry;
mod layout;
mod media;
mod navigation;
mod pixels;
mod surround;
mod sys;
mod trace;
mod ui;
mod video;
mod viewer;
mod wayland;
mod webp;
mod work;
use config::{Locations, Options};
use geometry::Size;
use std::{
    fs::OpenOptions, io, io::Write, os::unix::fs::OpenOptionsExt, path::Path, time::Duration,
};
use viewer::Viewer;

fn render(mut viewer: Viewer, destination: &Path, controls: bool) -> io::Result<()> {
    if viewer.needs_picker {
        return Err(io::Error::other(
            "Give --render a file, directory or collection",
        ));
    }
    loop {
        let next = viewer
            .work
            .rx
            .recv_timeout(Duration::from_secs(90))
            .map_err(io::Error::other)?;
        viewer.update(next);
        if let Some(msg) = viewer.error.take() {
            return Err(io::Error::other(msg));
        }
        if viewer.loading || viewer.shown.is_none() {
            continue;
        }
        viewer.after_frame();
        if viewer.index.complete && viewer.table.complete() && (!controls || !viewer.book().pending)
        {
            break;
        }
    }
    let mut image = pixels::Raster::new(viewer.view, 0);
    viewer.scene(&mut image.data, None);
    if controls {
        ui::Hud::new(true).draw(&viewer, &mut image.data, 1., &mut ui::Fonts::load());
    }
    viewer.trace.event(format_args!("event=rendered"));
    let png = image.png();
    // A proof must never overwrite an original, even through a link.
    let mut file = OpenOptions::new()
        .create_new(true)
        .write(true)
        .mode(0o600)
        .open(destination)
        .map_err(|e| io::Error::new(e.kind(), format!("{}: {e}", destination.display())))?;
    file.write_all(&png)
}

fn run(mut trace: trace::Trace) -> io::Result<()> {
    let Some(options) = Options::parse(std::env::args_os().skip(1)).map_err(io::Error::other)?
    else {
        return Ok(());
    };
    trace.enabled = options.trace;
    let mut dirs = Locations::xdg();
    if options.no_cache {
        dirs.cache = None;
    }
    let view = options.size.unwrap_or(Size::new(1280, 800));
    let viewer = Viewer::new(&options, &dirs, view, trace)?;
    if let Some(dest) = &options.render {
        render(viewer, dest, options.controls)
    } else {
        desktop::run(viewer, &dirs, options.fullscreen)
    }
}
mod desktop;
fn main() -> std::process::ExitCode {
    match run(trace::Trace::start()) {
        Ok(()) => std::process::ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("locket: {e}");
            std::process::ExitCode::FAILURE
        }
    }
}
