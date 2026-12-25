//! eleven: an XMMS-style audio player. It goes to eleven.
//!
//! Usage: `eleven [FILE | FOLDER | PLAYLIST | URL]...` — arguments are added to the playlist and
//! the first one starts playing.

// No console window beside the player. Debug builds keep it, for the log.
#![cfg_attr(all(windows, not(debug_assertions)), windows_subsystem = "windows")]

use std::sync::{Arc, OnceLock};

use eframe::egui;
use eleven_app::backend::{EngineBackend, NativeFileChooser};
use eleven_app::paths::{AppPaths, load_config};
use eleven_app::ui::layout::{Frame, Sections};
use eleven_app::{Controller, ElevenApp, Persistence};
use eleven_audio::{MetadataScanner, Notify};
use eleven_core::Config;

fn main() -> eframe::Result {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("warn")).init();

    let paths = AppPaths::detect();
    let loaded = paths.as_ref().map(|p| load_config(&p.config_file()));
    let warning = loaded.as_ref().and_then(|l| l.warning.clone());
    let mut persistence = paths
        .as_ref()
        .map_or_else(Persistence::default, AppPaths::persistence);
    if loaded.as_ref().is_some_and(|l| !l.writable) {
        persistence.config_file = None;
    }
    let config = loaded.map_or_else(Config::default, |l| l.config);
    let skins_dir = paths.as_ref().map(AppPaths::skins_dir);
    if let Some(dir) = &skins_dir {
        let _ = std::fs::create_dir_all(dir);
    }

    // Background threads wake the UI through this once the egui context exists.
    let ctx_slot: Arc<OnceLock<egui::Context>> = Arc::new(OnceLock::new());
    let slot = Arc::clone(&ctx_slot);
    let notify: Notify = Arc::new(move || {
        if let Some(ctx) = slot.get() {
            ctx.request_repaint();
        }
    });

    let backend = EngineBackend::start(config.output_device.clone(), Arc::clone(&notify));
    let tags = MetadataScanner::new(2, &notify);
    let media_notify = Arc::clone(&notify);
    // Windows needs the window for these, so they are set once it exists.
    #[cfg(windows)]
    let media = Box::new(eleven_app::backend::NoMediaControls);
    #[cfg(not(windows))]
    let media = eleven_app::media_keys::create(move || media_notify(), None);
    let sections = Sections {
        shaded: config.shaded,
        equalizer: config.show_equalizer,
        playlist: config.show_playlist,
        rows: config.playlist_rows,
    };
    let zoom = if config.double_size { 2.0 } else { 1.0 };
    let size = Frame::compute(egui::Pos2::ZERO, sections).size() * zoom;
    let decorations = config.decorations;

    let mut controller = Controller::new(
        config,
        Box::new(backend),
        Box::new(tags),
        media,
        persistence,
    );
    if let Some(warning) = warning {
        controller.show_message(&warning);
    }
    // Not `env::args()`, which panics on a file name that is not valid UTF-8.
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    controller.open_args(&args);

    let mut viewport = egui::ViewportBuilder::default()
        .with_title("eleven")
        .with_app_id("eleven")
        .with_inner_size(size)
        .with_resizable(false)
        // The window grows to hold menus and dialogs. Only those are to be seen, not the window.
        .with_transparent(true)
        .with_decorations(decorations);
    match eframe::icon_data::from_png_bytes(include_bytes!("../../../packaging/icon-256.png")) {
        Ok(icon) => viewport = viewport.with_icon(icon),
        Err(e) => log::warn!("icon: {e}"),
    }
    let options = eframe::NativeOptions {
        viewport,
        renderer: eframe::Renderer::Glow,
        ..Default::default()
    };
    eframe::run_native(
        "eleven",
        options,
        Box::new(move |cc| {
            let _ = ctx_slot.set(cc.egui_ctx.clone());
            eleven_app::ui::configure(&cc.egui_ctx);
            #[cfg(windows)]
            controller.set_media_controls(eleven_app::media_keys::create(
                move || media_notify(),
                window_handle(cc),
            ));
            Ok(Box::new(ElevenApp::new(
                controller,
                Box::new(NativeFileChooser::new(notify)),
                skins_dir,
            )))
        }),
    )
}

/// The Win32 handle of the app's window.
#[cfg(windows)]
fn window_handle(cc: &eframe::CreationContext<'_>) -> Option<*mut std::ffi::c_void> {
    use raw_window_handle::{HasWindowHandle as _, RawWindowHandle};
    match cc.window_handle().ok()?.as_raw() {
        RawWindowHandle::Win32(handle) => Some(handle.hwnd.get() as *mut std::ffi::c_void),
        _ => None,
    }
}
