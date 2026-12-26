//! The egui user interface.
//!
//! [`ElevenApp::tick`] runs the player (engine events, media keys, timers) and
//! [`ElevenApp::show`] draws the docked main / equaliser / playlist sections, runs dialogs,
//! maps keyboard shortcuts and drag-and-drop, and keeps the native window sized to fit.
//! eframe calls `tick` even while the window is minimised or hidden and `show` only while it is
//! visible, so playback keeps advancing in the background.

pub mod actions;
pub mod builtin;
pub mod dialogs;
pub mod equalizer;
pub mod fullscreen;
pub mod layout;
pub mod look;
pub mod main_window;
pub mod playlist;
pub mod skin_look;
pub mod visualizers;
pub mod widgets;

use std::path::PathBuf;
use std::time::Duration;

use egui::{Color32, Context, Event, Key, Popup, Rect, Ui, Vec2, ViewportCommand, WindowLevel};
use eleven_core::{EntryId, PlaybackState};

use crate::backend::{FileChooser, FileRequest};

/// How often the open skin browser re-reads the skins folder, in seconds.
pub const SKINS_RESCAN_SECS: f64 = 1.0;
use crate::controller::{Controller, SEEK_STEP, VOLUME_STEP};
use actions::{Action, shortcut};
use dialogs::JumpDialog;
use fullscreen::FullScreen;
use layout::{Frame, Sections};
use look::Look;

/// Sets egui up for the app; call it once, before the first frame.
pub fn configure(ctx: &Context) {
    // The menus and dialogs match the player's dark look, also when the system theme is light or
    // changes while the app runs.
    ctx.set_theme(egui::Theme::Dark);
    // The only zoom is double size (see `sync_window`): Ctrl +/- would flash a wrong size.
    ctx.options_mut(|o| o.zoom_with_keyboard = false);
}

/// Transient UI state (not persisted).
#[derive(Debug, Default)]
pub struct UiState {
    /// Seek-bar position while dragging.
    pub seek_drag: Option<f32>,
    /// First visible playlist row.
    pub pl_scroll: usize,
    /// Fractional mouse-wheel scrolling.
    pub scroll_accum: f32,
    /// The current track last scrolled into view.
    pub followed: Option<EntryId>,
    /// Jump-to-file dialog, when open.
    pub jump: Option<JumpDialog>,
    /// Open-location dialog text, when open.
    pub location: Option<String>,
    /// Save-preset dialog text, when open.
    pub preset_name: Option<String>,
    /// Preferences window open.
    pub show_prefs: bool,
    /// Skin browser open.
    pub show_skins: bool,
    /// Skins listed in the skin browser (re-read every [`SKINS_RESCAN_SECS`] while open).
    pub skins: Option<Vec<PathBuf>>,
    /// When `skins` was read (input time).
    skins_read_at: f64,
    /// "Add .wsz files to <folder>", shown in the skin browser.
    pub skins_hint: Option<String>,
    /// Where the skin browser window opens: beside the player.
    pub skins_window_pos: Option<egui::Pos2>,
    /// Output devices listed in preferences, queried when it opens (enumerating devices can
    /// take a while, e.g. with ALSA).
    pub devices: Option<Vec<String>>,
    /// About window open.
    pub show_about: bool,
    /// File-info window for this playlist index.
    pub info: Option<EntryId>,
    /// Blink phase for the paused clock, in seconds.
    pub blink: f32,
    /// Skin chosen in the skin browser, waiting to be loaded (`Some(None)` = built-in).
    pub pending_skin: Option<Option<PathBuf>>,
    /// Last skin loading error.
    pub skin_error: Option<String>,
    /// Files are being dragged over the window.
    pub drop_hover: bool,
    /// The full-screen visualizer.
    pub full_screen: FullScreen,
    /// Set after the minimize button is used: whether the window has lost focus since (see
    /// [`ElevenApp::clear_stale_minimized`]).
    minimized_lost_focus: Option<bool>,
    /// Last window size sent, with the zoom it was sent at.
    last_size: Option<(Vec2, f32)>,
    last_on_top: Option<bool>,
    last_decorations: Option<bool>,
    /// Whether part of the window is see-through now.
    see_through: Option<bool>,
    #[cfg(target_os = "macos")]
    last_shadow: Option<bool>,
}

/// The whole application UI.
pub struct ElevenApp {
    /// The player.
    pub controller: Controller,
    /// Transient UI state.
    pub state: UiState,
    chooser: Box<dyn FileChooser>,
    look: Box<dyn Look>,
    skins_dir: Option<PathBuf>,
    last_time: Option<f64>,
    /// Set when the user asked to quit (tests read it; the window is closed via a command).
    pub quit_requested: bool,
}

impl std::fmt::Debug for ElevenApp {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ElevenApp")
            .field("look", &self.look.name())
            .finish_non_exhaustive()
    }
}

impl ElevenApp {
    /// Creates the UI around a controller. The configured skin is loaded on the first frame.
    #[must_use]
    pub fn new(
        controller: Controller,
        chooser: Box<dyn FileChooser>,
        skins_dir: Option<PathBuf>,
    ) -> Self {
        let pending = controller.config().skin.clone().map(Some);
        Self {
            controller,
            state: UiState {
                pending_skin: pending,
                ..UiState::default()
            },
            chooser,
            look: Box::new(builtin::Builtin),
            skins_dir,
            last_time: None,
            quit_requested: false,
        }
    }

    /// Name of the active look.
    #[must_use]
    pub fn look_name(&self) -> String {
        self.look.name()
    }

    /// The `.wsz` files available in the skins directory.
    #[must_use]
    pub fn available_skins(&self) -> Vec<PathBuf> {
        let Some(dir) = &self.skins_dir else {
            return Vec::new();
        };
        let mut skins: Vec<PathBuf> = std::fs::read_dir(dir)
            .map(|rd| {
                rd.filter_map(Result::ok)
                    .map(|e| e.path())
                    .filter(|p| {
                        p.extension().is_some_and(|e| {
                            e.eq_ignore_ascii_case("wsz") || e.eq_ignore_ascii_case("zip")
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        skins.sort();
        skins
    }

    /// Keeps the skin browser's list current while it is open, so skins copied into the folder
    /// show up without reopening it.
    fn refresh_skin_list(&mut self, ctx: &Context) {
        if !self.state.show_skins {
            self.state.skins = None;
            return;
        }
        let now = ctx.input(|i| i.time);
        if self.state.skins.is_none() || now - self.state.skins_read_at >= SKINS_RESCAN_SECS {
            self.state.skins = Some(self.available_skins());
            self.state.skins_read_at = now;
        }
        if self.state.skins_hint.is_none()
            && let Some(dir) = &self.skins_dir
        {
            let home = directories::BaseDirs::new().map(|b| b.home_dir().to_owned());
            self.state.skins_hint = Some(format!(
                "Add .wsz files to {}",
                dialogs::home_relative(dir, home.as_deref())
            ));
        }
    }

    /// Switches to a `.wsz` skin, or back to the built-in look with `None`.
    pub fn set_skin(&mut self, ctx: &Context, path: Option<PathBuf>) {
        match path {
            None => {
                self.look = Box::new(builtin::Builtin);
                self.controller.config_mut().skin = None;
                self.state.skin_error = None;
            }
            Some(path) => match skin_look::SkinLook::load(ctx, &path) {
                Ok(look) => {
                    self.controller
                        .show_message(&format!("Skin: {}", look.name()));
                    self.look = Box::new(look);
                    self.controller.config_mut().skin = Some(path);
                    self.state.skin_error = None;
                }
                Err(e) => {
                    let msg = format!("Cannot load skin {}: {e}", path.display());
                    log::warn!("{msg}");
                    self.controller.show_message("Skin failed to load");
                    self.state.skin_error = Some(msg);
                }
            },
        }
    }

    fn sections(&self) -> Sections {
        let c = self.controller.config();
        Sections {
            shaded: c.shaded,
            equalizer: c.show_equalizer,
            playlist: c.show_playlist,
            rows: c.playlist_rows,
        }
    }

    /// Runs the player: engine events (advancing to the next track), tag results, media keys
    /// and timers. Call it once per frame before [`ElevenApp::show`], and also while the window
    /// is hidden (eframe's `App::logic`).
    pub fn tick(&mut self, ctx: &Context) {
        self.clear_stale_minimized(ctx);
        // While the window is hidden, the input time stays at the last shown frame, so dt is
        // zero: timers pause, but events are still handled.
        let now = ctx.input(|i| i.time);
        #[allow(clippy::cast_possible_truncation)]
        let dt = self
            .last_time
            .map_or(0.0, |t| (now - t).clamp(0.0, 0.25) as f32);
        self.last_time = Some(now);
        self.controller
            .set_full_vis(self.state.full_screen.is_active());
        self.controller.update(dt);
        if let Some((request, paths)) = self.chooser.poll() {
            self.files_chosen(ctx, request, paths);
        }
        self.state.blink = (self.state.blink + dt) % 1.0;
        let visible = ctx.input(|i| i.viewport().visible()).unwrap_or(true);
        let interval = match self.controller.state() {
            // Hidden: engine and media-key events wake the app; this is only a backstop.
            _ if !visible => Duration::from_millis(500),
            PlaybackState::Playing => Duration::from_millis(16),
            _ if self.state.full_screen.is_moving() => Duration::from_millis(16),
            _ => Duration::from_millis(100),
        };
        ctx.request_repaint_after(interval);
    }

    /// Works around eframe on macOS: `ViewportCommand::Minimized(true)` marks the window as
    /// minimized, but on macOS eframe never reads the real state back, so the mark outlives
    /// the user restoring the window from the Dock. eframe neither paints nor handles input
    /// while the mark is set, which leaves a frozen window that ignores clicks.
    ///
    /// After minimizing, wait for the window to lose focus (it was minimized) and then get it
    /// back (it was restored), and clear the mark. Elsewhere eframe refreshes the mark itself,
    /// which ends the watch.
    ///
    /// Remove once eframe fixes this: see "Workarounds to remove" in `AGENTS.md`.
    fn clear_stale_minimized(&mut self, ctx: &Context) {
        let Some(lost_focus) = self.state.minimized_lost_focus else {
            return;
        };
        let (minimized, focused) = ctx.input(|i| (i.viewport().minimized, i.viewport().focused));
        if minimized != Some(true) {
            self.state.minimized_lost_focus = None;
            return;
        }
        match focused {
            Some(false) => self.state.minimized_lost_focus = Some(true),
            Some(true) if lost_focus => {
                // Only clears the mark: the window is already restored, so this is a no-op
                // for the window itself.
                ctx.send_viewport_cmd(ViewportCommand::Minimized(false));
                ctx.request_repaint();
                self.state.minimized_lost_focus = None;
            }
            _ => {}
        }
    }

    /// Draws one frame and handles input. [`ElevenApp::tick`] runs the player itself.
    pub fn show(&mut self, ui: &mut Ui) {
        let ctx = ui.ctx().clone();
        // Before drawing: a text field gives up the keyboard as it takes Enter.
        let typing = ctx.text_edit_focused();
        if let Some(skin) = self.state.pending_skin.take() {
            self.set_skin(&ctx, skin);
        }
        self.sync_window(&ctx);

        if ctx.input(|i| i.events.contains(&Event::WindowFocused(false))) {
            // As menus do elsewhere. Also, a click on a see-through part of the window can go to
            // the window behind it.
            Popup::close_all(&ctx);
        }

        if self.state.full_screen.is_active() {
            self.show_full_screen(&ctx, ui);
            return;
        }

        let origin = ui.max_rect().min;
        let frame = Frame::compute(origin, self.sections());
        let player = Rect::from_min_size(origin, frame.size());
        if self.controller.config().decorations {
            // Nothing is see-through inside a system window frame.
            let fill = ui.visuals().panel_fill;
            ui.painter().rect_filled(ui.max_rect(), 0.0, fill);
        }
        ui.painter().rect_filled(player, 0.0, Color32::BLACK);

        let look: &dyn Look = self.look.as_ref();
        let mut actions = main_window::show(
            ui,
            &mut self.controller,
            &mut self.state,
            look,
            frame.main.min,
        );
        if let Some(eq) = frame.equalizer {
            actions.extend(equalizer::show(
                ui,
                &mut self.controller,
                &mut self.state,
                look,
                eq.min,
            ));
        }
        if let Some(pl) = frame.playlist {
            actions.extend(playlist::show(
                ui,
                &mut self.controller,
                &mut self.state,
                look,
                pl,
            ));
        }
        if dialogs::modal_open(&self.state) {
            ui.painter()
                .rect_filled(player, 0.0, Color32::from_black_alpha(100));
        }
        if !self.state.show_prefs {
            self.state.devices = None;
        }
        self.refresh_skin_list(&ctx);
        actions.extend(dialogs::show(&ctx, &mut self.controller, &mut self.state));
        if !typing {
            actions.extend(self.keyboard(&ctx));
        }
        self.drag_and_drop(&ctx, ui, player);
        for action in actions {
            self.apply(&ctx, action);
        }

        if ctx.input(|i| i.viewport().close_requested()) {
            self.persist();
        }
    }

    /// Draws the visualizer in place of the player. Dialogs that are open come back with the
    /// player.
    fn show_full_screen(&mut self, ctx: &Context, ui: &Ui) {
        let full_screen = &mut self.state.full_screen;
        let mut actions = full_screen.show(ui, &self.controller, self.look.as_ref());
        actions.extend(key_actions(ctx, |key, modifiers| {
            fullscreen::shortcut(key, modifiers)
                .or_else(|| shortcut(key, modifiers).filter(|&action| fullscreen::allows(action)))
        }));
        self.drag_and_drop(ctx, ui, ui.max_rect());
        for action in actions {
            self.apply(ctx, action);
        }
        if ctx.input(|i| i.viewport().close_requested()) {
            self.persist();
        }
    }

    fn keyboard(&mut self, ctx: &Context) -> Vec<Action> {
        // Text fields and modal dialogs own the keyboard. Other widgets don't: Tab can focus
        // any button, and nothing shows that, so shortcuts would seem dead.
        if ctx.text_edit_focused()
            || dialogs::modal_open(&self.state)
            || ctx.memory(|m| m.top_modal_layer().is_some())
        {
            return Vec::new();
        }
        // Except Enter, which presses the focused widget.
        let focused = ctx.memory(|m| m.focused().is_some());
        let list_shown = self.controller.config().show_playlist;
        key_actions(ctx, |key, modifiers| {
            if key == Key::Enter && focused {
                return None;
            }
            // Nobody can see which rows `RemoveSelected` would remove from a hidden list.
            shortcut(key, modifiers)
                .filter(|&action| action != Action::RemoveSelected || list_shown)
        })
    }

    fn drag_and_drop(&mut self, ctx: &Context, ui: &Ui, player: Rect) {
        self.state.drop_hover = ctx.input(|i| !i.raw.hovered_files.is_empty());
        let dropped: Vec<PathBuf> = ctx.input(|i| {
            i.raw
                .dropped_files
                .iter()
                .map(|f| f.path().to_path_buf())
                .filter(|p| !p.as_os_str().is_empty())
                .collect()
        });
        if !dropped.is_empty() {
            self.controller.add_paths_and_report(&dropped, "item(s)");
        }
        if self.state.drop_hover {
            ui.painter().rect_stroke(
                player.shrink(1.0),
                0.0,
                egui::Stroke::new(2.0, Color32::from_rgb(0x3c, 0xf0, 0x60)),
                egui::StrokeKind::Inside,
            );
        }
    }

    /// Keeps the native window in step with the configuration.
    fn sync_window(&mut self, ctx: &Context) {
        let cfg = self.controller.config();
        let zoom = if cfg.double_size { 2.0 } else { 1.0 };
        if (ctx.zoom_factor() - zoom).abs() > f32::EPSILON {
            // A zoom change only takes effect at the end of the pass, and window sizes are
            // converted with the zoom in force then: resize on the next pass instead.
            ctx.set_zoom_factor(zoom);
            return;
        }
        // Menus and dialogs are drawn inside the window, so it grows while one is open that a
        // small player has no room for (it can be 116 points high, or 14 when shaded). What it
        // grows by is see-through, except inside a system window frame.
        let mut size = Frame::compute(egui::Pos2::ZERO, self.sections()).size();
        if self.state.full_screen.is_active() {
            if self.state.see_through != Some(false) {
                ctx.send_viewport_cmd(ViewportCommand::Transparent(false));
                self.state.see_through = Some(false);
            }
            if self.state.full_screen.follow(ctx, size) {
                return;
            }
            self.state.last_size = None;
        }
        let player = size.y;
        let menu = main_window::menu_bottom(ctx, player, cfg.decorations);
        size.y = player.max(menu).max(dialogs::height(&self.state));
        // Until the window has shrunk again. The rest of the time it is an ordinary, opaque one.
        let grown = size.y > player || ctx.content_rect().height() > player + 1.0;
        let see_through = grown && !cfg.decorations;
        if self.state.see_through != Some(see_through) {
            ctx.send_viewport_cmd(ViewportCommand::Transparent(see_through));
            self.state.see_through = Some(see_through);
        }
        if self.state.last_size != Some((size, zoom)) {
            ctx.send_viewport_cmd(ViewportCommand::InnerSize(size));
            ctx.send_viewport_cmd(ViewportCommand::MinInnerSize(size));
            ctx.send_viewport_cmd(ViewportCommand::MaxInnerSize(size));
            self.state.last_size = Some((size, zoom));
        }
        let cfg = self.controller.config();
        if self.state.last_on_top != Some(cfg.always_on_top) {
            let level = if cfg.always_on_top {
                WindowLevel::AlwaysOnTop
            } else {
                WindowLevel::Normal
            };
            ctx.send_viewport_cmd(ViewportCommand::WindowLevel(level));
            self.state.last_on_top = Some(cfg.always_on_top);
        }
        if self.state.last_decorations != Some(cfg.decorations) {
            ctx.send_viewport_cmd(ViewportCommand::Decorations(cfg.decorations));
            self.state.last_decorations = Some(cfg.decorations);
        }
    }

    /// Turns the window's shadow off while part of the window is see-through. macOS makes the
    /// shadow from the window's contents, but doesn't keep it up to date: the outline of a menu
    /// would stay after the menu has closed.
    #[cfg(target_os = "macos")]
    fn sync_shadow(&mut self, frame: &eframe::Frame) {
        use winit::platform::macos::WindowExtMacOS as _;
        let shadow = self.state.see_through == Some(false);
        if self.state.last_shadow != Some(shadow)
            && let Some(window) = frame.winit_window()
        {
            window.set_has_shadow(shadow);
            self.state.last_shadow = Some(shadow);
        }
    }

    /// Opens a file dialog; [`ElevenApp::files_chosen`] is called with the answer.
    fn ask_for_files(&mut self, request: FileRequest) {
        let start = match request {
            FileRequest::LoadSkin => self.skins_dir.clone(),
            _ => self.controller.config().last_directory.clone(),
        };
        if !self.chooser.open(request, start.as_deref()) {
            self.controller
                .show_message("Another file dialog is still open");
        }
    }

    /// Acts on the answer to a file dialog (no paths if it was cancelled).
    fn files_chosen(&mut self, ctx: &Context, request: FileRequest, paths: Vec<PathBuf>) {
        let c = &mut self.controller;
        let Some(first) = paths.first() else {
            return;
        };
        match request {
            FileRequest::AddFiles => {
                let was_empty = c.playlist().is_empty();
                c.add_paths(&paths);
                if was_empty && !c.is_active() {
                    c.play();
                }
            }
            FileRequest::AddFolder => c.add_paths_and_report(&paths, "file(s)"),
            FileRequest::LoadPlaylist => c.replace_playlist(&paths),
            FileRequest::SavePlaylist => c.save_playlist_as(first),
            FileRequest::LoadSkin => self.set_skin(ctx, paths.into_iter().next()),
        }
    }

    fn first_selected(&self) -> Option<usize> {
        self.controller
            .playlist()
            .selected_indices()
            .first()
            .copied()
    }

    /// Performs an action.
    pub fn apply(&mut self, ctx: &Context, action: Action) {
        let c = &mut self.controller;
        match action {
            Action::Previous => c.previous(),
            Action::Play => c.play(),
            Action::Pause => c.pause(),
            Action::Stop => c.stop(),
            Action::Next => c.next(),
            Action::SeekBack => c.seek_relative(SEEK_STEP, false),
            Action::SeekForward => c.seek_relative(SEEK_STEP, true),
            Action::VolumeUp => c.adjust_volume(VOLUME_STEP),
            Action::VolumeDown => c.adjust_volume(-VOLUME_STEP),
            Action::ToggleShuffle => c.toggle_shuffle(),
            Action::ToggleRepeat => c.toggle_repeat(),
            Action::ToggleTimeMode => c.toggle_time_mode(),
            Action::CycleVis => c.cycle_vis_mode(),
            Action::ShowVisualizer(which) => c.config_mut().full_screen_vis = which,
            Action::NextVisualizer | Action::PreviousVisualizer => {
                let config = c.config_mut();
                let forward = action == Action::NextVisualizer;
                config.full_screen_vis = config.full_screen_vis.neighbour(forward);
            }
            Action::ToggleFullScreen => {
                Popup::close_all(ctx);
                // The slider won't be there to see the button go up.
                self.state.seek_drag = None;
                let player = Frame::compute(egui::Pos2::ZERO, self.sections()).size();
                self.state.full_screen.toggle(ctx, player);
            }
            Action::ToggleDoubleSize => c.config_mut().double_size ^= true,
            Action::ToggleEqualizer => c.config_mut().show_equalizer ^= true,
            Action::TogglePlaylist => c.config_mut().show_playlist ^= true,
            Action::ToggleShade => c.config_mut().shaded ^= true,
            Action::ToggleAlwaysOnTop => c.config_mut().always_on_top ^= true,
            Action::SelectAll => c.playlist_mut().select_all(),
            Action::RemoveSelected => c.remove_selected(),
            Action::PlaySelected => {
                if let Some(i) = self.first_selected() {
                    self.controller.play_index(i);
                }
            }
            Action::JumpToFile => self.state.jump = Some(JumpDialog::default()),
            Action::OpenLocation => self.state.location = Some(String::new()),
            Action::Preferences => self.state.show_prefs = true,
            Action::Skins => {
                if !self.state.show_skins {
                    // Open beside the player (ignored where windows can't be placed, e.g. Wayland).
                    self.state.skins_window_pos = ctx
                        .input(|i| i.viewport().outer_rect)
                        .map(|r| r.right_top() + Vec2::new(8.0, 0.0));
                }
                self.state.show_skins = true;
                // It may be open already: minimized, or behind other windows.
                for command in [ViewportCommand::Minimized(false), ViewportCommand::Focus] {
                    ctx.send_viewport_cmd_to(dialogs::skins_viewport(), command);
                }
            }
            Action::About => self.state.show_about = true,
            Action::FileInfo => {
                // By id: the window keeps showing this entry when the list is reordered.
                self.state.info = self
                    .first_selected()
                    .and_then(|i| self.controller.playlist().get(i))
                    .map(eleven_core::Entry::id)
                    .or_else(|| self.controller.displayed_id());
            }
            Action::AddFiles => self.ask_for_files(FileRequest::AddFiles),
            Action::AddFolder => self.ask_for_files(FileRequest::AddFolder),
            Action::LoadPlaylist => self.ask_for_files(FileRequest::LoadPlaylist),
            Action::SavePlaylist => self.ask_for_files(FileRequest::SavePlaylist),
            Action::LoadSkin => self.ask_for_files(FileRequest::LoadSkin),
            Action::Minimize => {
                ctx.send_viewport_cmd(ViewportCommand::Minimized(true));
                self.state.minimized_lost_focus = Some(false);
            }
            Action::Quit => {
                self.persist();
                self.quit_requested = true;
                ctx.send_viewport_cmd(ViewportCommand::Close);
            }
        }
    }

    /// Saves config and playlist, logging failures.
    pub fn persist(&mut self) {
        if let Err(e) = self.controller.save_state() {
            log::warn!("could not save state: {e}");
        }
    }
}

/// The actions of the keys pressed in this frame, as mapped by `action_of`. Holding a key down
/// repeats only the ones that go in steps.
fn key_actions(
    ctx: &Context,
    action_of: impl Fn(Key, egui::Modifiers) -> Option<Action>,
) -> Vec<Action> {
    ctx.input(|i| {
        i.events
            .iter()
            .filter_map(|e| match e {
                Event::Key {
                    key,
                    pressed: true,
                    repeat,
                    modifiers,
                    ..
                } => {
                    let action = action_of(*key, *modifiers)?;
                    let repeatable = matches!(
                        action,
                        Action::SeekBack
                            | Action::SeekForward
                            | Action::VolumeUp
                            | Action::VolumeDown
                    );
                    (!*repeat || repeatable).then_some(action)
                }
                _ => None,
            })
            .collect()
    })
}

impl eframe::App for ElevenApp {
    fn logic(&mut self, ctx: &Context, _frame: &mut eframe::Frame) {
        self.tick(ctx);
    }

    #[cfg_attr(not(target_os = "macos"), expect(unused_variables))]
    fn ui(&mut self, ui: &mut Ui, frame: &mut eframe::Frame) {
        self.show(ui);
        #[cfg(target_os = "macos")]
        self.sync_shadow(frame);
    }

    fn clear_color(&self, _visuals: &egui::Visuals) -> [f32; 4] {
        // See-through, except inside a system window frame.
        let alpha = f32::from(u8::from(self.controller.config().decorations));
        [0.0, 0.0, 0.0, alpha]
    }

    fn on_exit(&mut self, _gl: Option<&eframe::glow::Context>) {
        self.persist();
    }
}
