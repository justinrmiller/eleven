//! UI tests: drive the real egui UI headlessly with egui_kittest and fake backends.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, vec2};
use egui_kittest::Harness;
use egui_kittest::kittest::Queryable;
use eleven_app::backend::fake::{FakeBackend, FakeChooser, FakeMediaControls, FakeState, FakeTags};
use eleven_app::ui::actions::Action;
use eleven_app::{Controller, ElevenApp, Persistence};
use eleven_core::{Config, Location, PlaybackState, PlayerEvent, TrackInfo};

struct Rig {
    harness: Harness<'static, ElevenApp>,
    backend: Arc<Mutex<FakeState>>,
}

fn app(
    config: Config,
    tracks: usize,
    chooser: FakeChooser,
    skins: Option<PathBuf>,
) -> (ElevenApp, Arc<Mutex<FakeState>>) {
    let (backend, state) = FakeBackend::new();
    let mut controller = Controller::new(
        config,
        Box::new(backend),
        Box::new(FakeTags::default()),
        Box::new(FakeMediaControls::default()),
        Persistence::default(),
    );
    for i in 0..tracks {
        controller.add_location(&format!("/music/{i:02}.mp3"));
    }
    controller.update(0.0);
    (ElevenApp::new(controller, Box::new(chooser), skins), state)
}

fn rig_with(config: Config, tracks: usize, chooser: FakeChooser, skins: Option<PathBuf>) -> Rig {
    let (app, backend) = app(config, tracks, chooser, skins);
    let mut harness = Harness::builder()
        .with_size(vec2(275.0, 600.0))
        .with_step_dt(1.0 / 60.0)
        .build_ui_state(
            |ui, app: &mut ElevenApp| {
                // As eframe does: logic first, then the UI.
                app.tick(ui.ctx());
                // The app fills its window; kittest leaves a margin.
                let window = ui.ctx().content_rect();
                ui.scope_builder(egui::UiBuilder::new().max_rect(window), |ui| {
                    ui.set_clip_rect(window);
                    app.show(ui);
                });
            },
            app,
        );
    eleven_app::ui::configure(&harness.ctx);
    harness.run_steps(2);
    Rig { harness, backend }
}

fn rig(tracks: usize) -> Rig {
    rig_with(Config::default(), tracks, FakeChooser::default(), None)
}

fn file(i: usize) -> Location {
    Location::File(PathBuf::from(format!("/music/{i:02}.mp3")))
}

impl Rig {
    fn click(&mut self, label: &str) {
        self.harness.get_by_label(label).click();
        self.harness.run_steps(2);
    }

    fn key(&mut self, key: Key) {
        self.harness.key_press(key);
        self.harness.run_steps(2);
    }

    fn key_mod(&mut self, modifiers: Modifiers, key: Key) {
        self.harness.key_press_modifiers(modifiers, key);
        self.harness.run_steps(2);
    }

    fn press_at(&mut self, pos: Pos2) {
        for pressed in [true, false] {
            self.harness.event(Event::PointerMoved(pos));
            self.harness.event(Event::PointerButton {
                pos,
                button: PointerButton::Primary,
                pressed,
                modifiers: Modifiers::NONE,
            });
            self.harness.step();
        }
        self.harness.run_steps(1);
    }

    /// The areas of the open menus.
    fn menus(&self) -> Vec<egui::Rect> {
        self.harness.ctx.memory(|m| {
            let layers = m.areas().visible_layer_ids();
            let menus = layers.iter().filter(|l| l.order == egui::Order::Foreground);
            menus.filter_map(|l| m.area_rect(l.id)).collect()
        })
    }

    /// The centre of an entry of an open menu. Other controls can have the same name.
    fn entry(&self, label: &str) -> Pos2 {
        let menus = self.menus();
        let entries = self.harness.query_all_by_label(label);
        entries
            .map(|entry| entry.rect().center())
            .find(|center| menus.iter().any(|m| m.contains(*center)))
            .unwrap_or_else(|| panic!("no menu entry {label}"))
    }

    fn point_at_entry(&mut self, label: &str) {
        self.point(self.entry(label));
        self.harness.run_steps(4);
    }

    /// Moves the pointer.
    fn point(&mut self, pos: Pos2) {
        self.harness.event(Event::PointerMoved(pos));
        self.harness.step();
    }

    /// Presses or releases a mouse button at `pos`.
    fn button(&mut self, pos: Pos2, button: PointerButton, pressed: bool) {
        self.harness.event(Event::PointerButton {
            pos,
            button,
            pressed,
            modifiers: Modifiers::NONE,
        });
        self.harness.step();
    }

    fn right_click(&mut self, pos: Pos2) {
        self.point(pos);
        self.button(pos, PointerButton::Secondary, true);
        self.button(pos, PointerButton::Secondary, false);
        self.harness.run_steps(3);
    }

    fn wheel(&mut self, points: f32) {
        self.harness.event(Event::MouseWheel {
            unit: egui::MouseWheelUnit::Point,
            delta: vec2(0.0, points),
            modifiers: Modifiers::NONE,
            phase: egui::TouchPhase::Move,
            source: egui::MouseWheelSource::Wheel,
        });
        self.harness.run_steps(20);
    }

    /// The point `x`, `y` (0..1) of the way across the control called `label`.
    fn at(&self, label: &str, x: f32, y: f32) -> Pos2 {
        let rect = self.harness.get_by_label(label).rect();
        rect.min + rect.size() * vec2(x, y)
    }

    /// Puts the window at a height on a 1000-point screen, or nowhere known.
    fn place_window(&mut self, top: Option<f32>) {
        let size = self.harness.ctx.content_rect().size();
        let window = self
            .harness
            .input_mut()
            .viewports
            .entry(egui::ViewportId::ROOT);
        let window = window.or_default();
        window.monitor_size = Some(vec2(1500.0, 1000.0));
        window.outer_rect = top.map(|y| egui::Rect::from_min_size(Pos2::new(50.0, y), size));
    }

    /// Runs one frame and returns the commands it sent to the window.
    fn window_commands(&mut self) -> Vec<egui::ViewportCommand> {
        self.harness.step();
        self.harness
            .output()
            .viewport_output
            .get(&egui::ViewportId::ROOT)
            .map(|v| v.commands.clone())
            .unwrap_or_default()
    }

    /// Reports a playing, seekable, 100-second track.
    fn play_100_seconds(&mut self) {
        self.click("Play");
        self.backend
            .lock()
            .unwrap()
            .events
            .push(PlayerEvent::Started(TrackInfo {
                sample_rate: 44_100,
                channels: 2,
                duration: Some(Duration::from_secs(100)),
                seekable: true,
                codec: "mp3".into(),
                ..TrackInfo::default()
            }));
        self.harness.run_steps(2);
    }

    fn position(&self) -> f32 {
        self.backend.lock().unwrap().position.as_secs_f32()
    }

    fn plays(&self) -> Vec<Location> {
        self.backend.lock().unwrap().plays()
    }

    fn state(&self) -> PlaybackState {
        self.backend.lock().unwrap().state
    }

    fn app(&self) -> &ElevenApp {
        self.harness.state()
    }

    fn app_mut(&mut self) -> &mut ElevenApp {
        self.harness.state_mut()
    }

    fn exists(&self, label: &str) -> bool {
        self.harness.query_by_label(label).is_some()
    }
}

fn cmd() -> Modifiers {
    Modifiers {
        command: true,
        ctrl: true,
        ..Modifiers::NONE
    }
}

#[test]
fn transport_buttons_drive_the_backend() {
    let mut r = rig(3);
    r.click("Play");
    assert_eq!(r.plays(), [file(0)]);
    assert_eq!(r.state(), PlaybackState::Playing);
    r.click("Pause");
    assert_eq!(r.state(), PlaybackState::Paused);
    r.click("Play");
    assert_eq!(r.state(), PlaybackState::Playing, "play resumes");
    r.click("Next");
    r.click("Previous");
    assert_eq!(r.plays(), [file(0), file(1), file(0)]);
    r.click("Stop");
    assert_eq!(r.state(), PlaybackState::Stopped);
}

#[test]
fn xmms_keyboard_shortcuts() {
    let mut r = rig(3);
    r.key(Key::X);
    r.key(Key::B);
    r.key(Key::C);
    assert_eq!(r.state(), PlaybackState::Paused);
    r.key(Key::V);
    assert_eq!(r.state(), PlaybackState::Stopped);
    r.key(Key::Z);
    assert_eq!(r.plays(), [file(0), file(1)]);
    r.key(Key::S);
    r.key(Key::R);
    assert!(r.app().controller.config().shuffle && r.app().controller.config().repeat);
    let before = r.app().controller.config().volume;
    r.key(Key::ArrowUp);
    assert!(r.app().controller.config().volume > before);
    r.key(Key::ArrowDown);
    r.key(Key::ArrowDown);
    assert!(r.app().controller.config().volume < before);
}

#[test]
fn seek_keys_and_seek_bar() {
    let mut r = rig(1);
    r.play_100_seconds();
    r.key(Key::ArrowRight);
    assert_eq!(r.backend.lock().unwrap().position, Duration::from_secs(5));
    r.key(Key::ArrowLeft);
    assert_eq!(r.backend.lock().unwrap().position, Duration::ZERO);
    // Clicking the middle of the seek bar seeks to ~50 %.
    r.click("Seek");
    let pos = r.backend.lock().unwrap().position.as_secs_f32();
    assert!((pos - 50.0).abs() < 2.0, "{pos}");
}

#[test]
fn toggles_show_and_hide_sections() {
    let mut r = rig(2);
    assert!(r.exists("Equalizer on"));
    assert!(r.exists("1. Fake Artist - Title of 00"));
    r.click("Equalizer");
    assert!(!r.exists("Equalizer on"));
    r.click("Playlist");
    assert!(!r.exists("1. Fake Artist - Title of 00"));
    r.key_mod(Modifiers::ALT, Key::G);
    r.key_mod(Modifiers::ALT, Key::E);
    assert!(r.exists("Equalizer on") && r.exists("2. Fake Artist - Title of 01"));
    r.click("Shuffle");
    r.click("Repeat");
    let cfg = r.app().controller.config().clone();
    assert!(cfg.shuffle && cfg.repeat);
}

#[test]
fn shade_and_double_size() {
    let mut r = rig(1);
    r.key_mod(cmd(), Key::W);
    assert!(r.app().controller.config().shaded);
    assert!(!r.exists("Seek"), "the full main window is hidden");
    r.click("Play");
    assert_eq!(
        r.state(),
        PlaybackState::Playing,
        "mini transport works when shaded"
    );
    r.click("Shade");
    assert!(!r.app().controller.config().shaded);
    r.key_mod(cmd(), Key::D);
    assert!((r.harness.ctx.zoom_factor() - 2.0).abs() < f32::EPSILON);
    r.key_mod(cmd(), Key::D);
    assert!((r.harness.ctx.zoom_factor() - 1.0).abs() < f32::EPSILON);
    r.key_mod(cmd(), Key::T);
    assert!(r.app().controller.config().always_on_top);
}

#[test]
fn clock_and_visualizer_clicks() {
    let mut r = rig(1);
    r.click("Time display");
    assert_eq!(
        r.app().controller.config().time_mode,
        eleven_core::TimeMode::Remaining
    );
    r.click("Visualizer");
    assert_eq!(
        r.app().controller.config().vis_mode,
        eleven_core::VisMode::Oscilloscope
    );
    r.click("Play");
    r.backend.lock().unwrap().vis = (0..2048).map(|i| ((i as f32) * 0.3).sin()).collect();
    r.harness.run_steps(3);
    r.click("Visualizer");
    r.backend.lock().unwrap().vis = (0..2048).map(|i| ((i as f32) * 0.3).sin()).collect();
    r.harness.run_steps(3);
    assert_eq!(
        r.app().controller.config().vis_mode,
        eleven_core::VisMode::Off
    );
}

#[test]
fn volume_and_balance_sliders() {
    let mut r = rig(0);
    r.click("Volume");
    let v = r.app().controller.config().volume;
    assert!((v - 0.5).abs() < 0.05, "{v}");
    let rect = r.harness.get_by_label("Balance").rect();
    r.press_at(rect.right_center() - vec2(1.0, 0.0));
    assert!(r.app().controller.config().balance > 0.9);
}

#[test]
fn playlist_selection_and_double_click() {
    let mut r = rig(4);
    r.click("2. Fake Artist - Title of 01");
    assert_eq!(r.app().controller.playlist().selected_indices(), [1]);
    r.harness
        .get_by_label("4. Fake Artist - Title of 03")
        .click_modifiers(Modifiers::SHIFT);
    r.harness.run_steps(2);
    assert_eq!(r.app().controller.playlist().selected_indices(), [1, 2, 3]);
    // Double-click plays (wait out the double-click window after the previous clicks).
    r.harness.run_steps(20);
    let row = r.harness.get_by_label("3. Fake Artist - Title of 02");
    row.click();
    r.harness.step();
    r.harness
        .get_by_label("3. Fake Artist - Title of 02")
        .click();
    r.harness.run_steps(2);
    assert_eq!(r.plays(), [file(2)]);
    // Delete removes the selection; Enter plays the selection.
    r.harness.run_steps(20);
    r.click("1. Fake Artist - Title of 00");
    r.key(Key::Delete);
    assert_eq!(r.app().controller.playlist().len(), 3);
    r.harness.run_steps(20);
    r.click("1. Fake Artist - Title of 01");
    r.key(Key::Enter);
    assert_eq!(r.plays(), [file(2), file(1)]);
    r.key_mod(cmd(), Key::A);
    assert_eq!(r.app().controller.playlist().selected_indices().len(), 3);
}

#[test]
fn playlist_menus() {
    let mut r = rig(3);
    r.click("Select");
    r.click("Select all");
    assert_eq!(r.app().controller.playlist().selected_indices().len(), 3);
    r.click("Select");
    r.click("Invert selection");
    assert!(r.app().controller.playlist().selected_indices().is_empty());
    r.click("Misc");
    r.click("Reverse");
    assert_eq!(
        r.app().controller.playlist().get(0).unwrap().location,
        file(2)
    );
    r.click("Misc");
    r.click("Sort by path");
    assert_eq!(
        r.app().controller.playlist().get(0).unwrap().location,
        file(0)
    );
    r.click("Remove");
    r.click("Clear playlist");
    assert!(r.app().controller.playlist().is_empty());
}

#[test]
fn jump_to_file_dialog() {
    let mut r = rig(5);
    r.key(Key::J);
    assert!(r.exists("Jump to file"));
    // Type into the (auto-focused) search field.
    r.harness.event(Event::Text("of 03".into()));
    r.harness.run_steps(2);
    assert!(r.exists("1 of 5 match"));
    r.key(Key::Enter);
    assert_eq!(r.plays(), [file(3)]);
    assert!(!r.exists("Jump to file"));
}

#[test]
fn open_location_dialog_plays_a_url() {
    let mut r = rig(0);
    r.key_mod(cmd(), Key::L);
    assert!(r.exists("Open location"));
    r.harness
        .event(Event::Text("http://radio.example/live".into()));
    r.harness.run_steps(2);
    r.click("Play location");
    assert_eq!(
        r.plays(),
        [Location::Url("http://radio.example/live".into())]
    );
}

#[test]
fn enter_submits_the_location_and_preset_dialogs() {
    let mut r = rig(0);
    r.key_mod(cmd(), Key::L);
    r.harness
        .event(Event::Text("http://radio.example/live".into()));
    r.harness.run_steps(2);
    r.key(Key::Enter);
    assert_eq!(
        r.plays(),
        [Location::Url("http://radio.example/live".into())]
    );
    assert!(!r.exists("Open location"));

    r.click("Presets");
    r.click("Save preset...");
    r.harness.event(Event::Text("Late night".into()));
    r.harness.run_steps(2);
    r.key(Key::Enter);
    assert!(!r.exists("Save preset"));
    assert!(
        r.app()
            .controller
            .config()
            .eq_presets
            .iter()
            .any(|p| p.name == "Late night")
    );
}

#[test]
fn playback_advances_while_the_window_is_hidden() {
    // eframe calls only `App::logic` for a minimised or hidden window, never `App::ui`.
    let (mut app, backend) = app(Config::default(), 3, FakeChooser::default(), None);
    let ctx = egui::Context::default();
    app.controller.play();
    backend.lock().unwrap().events.push(PlayerEvent::Finished);
    eframe::App::logic(&mut app, &ctx, &mut eframe::Frame::_new_kittest());
    assert_eq!(backend.lock().unwrap().plays(), [file(0), file(1)]);
}

#[test]
fn restoring_a_minimized_window_brings_the_ui_back() {
    use egui::{ViewportCommand, ViewportId, ViewportInfo};
    // Mimics eframe on macOS: after `Minimized(true)` its viewport info keeps saying
    // "minimized" even once the window is restored, and while it does eframe only calls
    // `App::logic` (via `Context::run_logic`), never the UI.
    let (mut app, _backend) = app(Config::default(), 1, FakeChooser::default(), None);
    let ctx = egui::Context::default();
    let frame = |focused: bool| {
        let info = ViewportInfo {
            minimized: Some(true),
            occluded: Some(false),
            focused: Some(focused),
            ..ViewportInfo::default()
        };
        egui::RawInput {
            viewports: std::iter::once((ViewportId::ROOT, info)).collect(),
            focused,
            ..egui::RawInput::default()
        }
    };
    let commands = |app: &mut ElevenApp, focused: bool| {
        ctx.run_logic(&frame(focused), |ctx| app.tick(ctx))
            .viewport_commands
            .remove(&ViewportId::ROOT)
            .unwrap_or_default()
    };
    let restore = ViewportCommand::Minimized(false);

    // Without our minimize nothing is touched.
    assert!(!commands(&mut app, true).contains(&restore));
    let minimize = ctx.run_logic(&frame(true), |ctx| app.apply(ctx, Action::Minimize));
    assert!(
        minimize.viewport_commands[&ViewportId::ROOT].contains(&ViewportCommand::Minimized(true))
    );
    // Still focused right after the click: the window has not gone yet.
    assert!(!commands(&mut app, true).contains(&restore));
    // Minimized: focus is gone.
    assert!(!commands(&mut app, false).contains(&restore));
    assert!(!commands(&mut app, false).contains(&restore));
    // Restored from the Dock: focused again, so the stale mark is cleared once.
    assert!(commands(&mut app, true).contains(&restore));
    assert!(!commands(&mut app, true).contains(&restore));
}

#[test]
fn preferences_query_devices_once_per_opening() {
    let mut r = rig(0);
    r.key_mod(cmd(), Key::P);
    r.harness.run_steps(10);
    r.harness
        .get_by_role(egui::accesskit::Role::ComboBox)
        .click();
    r.harness.run_steps(10);
    assert!(r.exists("Other output"), "the device list is shown");
    assert_eq!(r.backend.lock().unwrap().device_queries, 1);
    r.key(Key::Escape);
    r.app_mut().state.show_prefs = false;
    r.harness.run_steps(2);
    r.key_mod(cmd(), Key::P);
    r.harness.run_steps(2);
    assert_eq!(
        r.backend.lock().unwrap().device_queries,
        2,
        "refreshed on reopening"
    );
}

#[test]
fn equalizer_controls_and_presets() {
    let mut r = rig(0);
    r.click("Equalizer on");
    assert!(r.app().controller.config().equalizer.enabled);
    // Press near the top of the 1 kHz slider: a big boost.
    let rect = r.harness.get_by_label("1K Hz").rect();
    r.press_at(rect.center_top() + vec2(0.0, 3.0));
    assert!(r.app().controller.config().equalizer.bands_db[4] > 10.0);
    let rect = r.harness.get_by_label("Preamp").rect();
    r.press_at(rect.center_bottom() - vec2(0.0, 3.0));
    assert!(r.app().controller.config().equalizer.preamp_db < -10.0);
    r.click("Presets");
    r.click("Rock");
    let rock = eleven_core::eq::builtin_presets()
        .into_iter()
        .find(|p| p.name == "Rock")
        .unwrap();
    assert_eq!(
        r.app().controller.config().equalizer.bands_db,
        rock.bands_db
    );
    // Save a user preset through the dialog.
    r.click("Presets");
    r.click("Save preset...");
    r.harness.event(Event::Text("Mine".into()));
    r.harness.run_steps(2);
    r.click("Save");
    assert!(
        r.app()
            .controller
            .config()
            .eq_presets
            .iter()
            .any(|p| p.name == "Mine")
    );
    r.click("Presets");
    r.click("Reset to flat");
    assert_eq!(r.app().controller.config().equalizer.bands_db, [0.0; 10]);
}

#[test]
fn windows_open_from_shortcuts_and_menus() {
    let mut r = rig(2);
    r.click("Menu");
    r.click("About eleven");
    assert!(r.app().state.show_about, "about requested");
    r.harness.run_steps(2);
    assert!(r.exists("These go to eleven."));
    r.key_mod(cmd(), Key::P);
    assert!(r.app().state.show_prefs);
    r.harness.run_steps(2);
    assert!(r.exists("Scroll long titles"));
    // Not by its title: the shortcut list in the about window says "File info" too.
    assert_eq!(r.app().state.info, None);
    r.key_mod(cmd(), Key::I);
    assert_eq!(
        r.app().state.info,
        r.app().controller.displayed_id(),
        "nothing is selected: the track in the title display"
    );
    assert!(r.exists("/music/00.mp3"));
}

#[test]
fn file_dialogs_add_and_save() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("song.mp3");
    std::fs::write(&song, b"").unwrap();
    let chooser = FakeChooser {
        files: Some(vec![song.clone()]),
        folder: Some(dir.path().to_owned()),
        save: Some(dir.path().join("out.m3u")),
        ..FakeChooser::default()
    };
    let mut r = rig_with(Config::default(), 0, chooser, None);
    r.click("Open");
    assert_eq!(
        r.plays(),
        [Location::File(song.clone())],
        "adding to an empty list starts playing"
    );
    r.key_mod(
        Modifiers {
            shift: true,
            ..cmd()
        },
        Key::L,
    );
    assert_eq!(r.app().controller.playlist().len(), 2);
    r.key_mod(cmd(), Key::S);
    let saved = std::fs::read_to_string(dir.path().join("out.m3u")).unwrap();
    assert!(saved.contains("song.mp3"));
    r.key_mod(cmd(), Key::O);
    assert_eq!(
        r.app().controller.playlist().len(),
        1,
        "loading replaces the list"
    );
}

fn write_skin(dir: &Path, name: &str) -> PathBuf {
    let path = dir.join(name);
    std::fs::write(
        &path,
        eleven_skin::synthetic::SyntheticSkin::default().build(),
    )
    .unwrap();
    path
}

#[test]
fn skins_load_from_config_browser_and_file_dialog() {
    let dir = tempfile::tempdir().unwrap();
    let skins = dir.path().join("skins");
    std::fs::create_dir_all(&skins).unwrap();
    let a = write_skin(&skins, "Alpha.wsz");
    write_skin(&skins, "Beta.wsz");
    let other = write_skin(dir.path(), "Gamma.wsz");
    let bad = dir.path().join("Broken.wsz");
    std::fs::write(&bad, b"nope").unwrap();

    // Configured skin loads on the first frame.
    let config = Config {
        skin: Some(a.clone()),
        ..Config::default()
    };
    let chooser = FakeChooser {
        skin: Some(other.clone()),
        ..FakeChooser::default()
    };
    let mut r = rig_with(config, 2, chooser, Some(skins.clone()));
    assert_eq!(r.app().look_name(), "Alpha");
    assert_eq!(r.app().available_skins().len(), 2);
    r.click("Play");
    r.harness.run_steps(3);

    // The skin browser (menu -> Skins...) lists the skins directory and stays open.
    r.click("Menu");
    r.click("Skins...");
    r.harness.run_steps(5); // the window fades in
    assert!(r.app().state.show_skins);
    assert!(
        r.harness
            .query_by_label_contains("Add .wsz files to")
            .is_some()
    );
    r.click("Beta");
    assert_eq!(r.app().look_name(), "Beta");
    r.click("Built-in");
    assert_eq!(r.app().look_name(), "Built-in");
    assert_eq!(r.app().controller.config().skin, None);
    assert!(r.app().state.show_skins);

    // "Load skin file..." uses the chooser.
    r.click("Load skin file...");
    assert_eq!(r.app().look_name(), "Gamma");
    assert_eq!(
        r.app().controller.config().skin.as_deref(),
        Some(other.as_path())
    );

    // A broken skin keeps the current look and reports the error.
    let ctx = r.harness.ctx.clone();
    r.harness.state_mut().set_skin(&ctx, Some(bad));
    r.harness.run_steps(2);
    assert_eq!(r.app().look_name(), "Gamma");
    assert!(
        r.app()
            .state
            .skin_error
            .as_deref()
            .is_some_and(|e| e.contains("Broken"))
    );
}

#[test]
fn skins_open_in_their_own_window_under_preferences() {
    let dir = tempfile::tempdir().unwrap();
    write_skin(dir.path(), "Alpha.wsz");
    let mut r = rig_with(
        Config::default(),
        2,
        FakeChooser::default(),
        Some(dir.path().to_owned()),
    );
    // The menu lists "Skins..." directly below "Preferences...".
    r.click("Menu");
    let prefs = r.harness.get_by_label("Preferences...").rect();
    let skins = r.harness.get_by_label("Skins...").rect();
    let about = r.harness.get_by_label("About eleven").rect();
    assert!(
        skins.top() >= prefs.bottom() - 1.0 && skins.top() - prefs.bottom() < 8.0,
        "{prefs:?} then {skins:?}"
    );
    assert!(about.top() >= skins.bottom() - 1.0);
    r.click("Skins...");
    r.harness.run_steps(5); // the window fades in
    // (Headless, the window is embedded in the player; natively it is its own window.)
    assert!(r.exists("Skins"));
    assert!(r.exists("Built-in"));
    assert!(r.exists("Alpha"));

    // Not modal: the player keeps working while the browser is open.
    r.key(Key::X);
    assert_eq!(r.plays(), [file(0)]);
    assert!(r.app().state.show_skins);

    // Skins copied into the folder show up while it stays open.
    write_skin(dir.path(), "Beta.wsz");
    r.harness.run_steps(70); // a little over a second of frames
    assert!(r.exists("Beta"));

    // (The title bar has a "Close" button too: click the browser's.)
    r.harness
        .get_by_role(egui::accesskit::Role::Window)
        .get_by_label("Close")
        .click();
    r.harness.run_steps(2);
    assert!(!r.app().state.show_skins);
    assert!(!r.exists("Built-in"));

    // Alt+S opens it too, and Escape closes it.
    r.key_mod(Modifiers::ALT, Key::S);
    assert!(r.app().state.show_skins);
    r.key(Key::Escape);
    assert!(!r.app().state.show_skins);

    // Preferences no longer has a skin section.
    r.key_mod(cmd(), Key::P);
    r.harness.run_steps(2);
    assert!(r.exists("Scroll long titles"));
    assert!(!r.exists("Built-in"));
    assert!(!r.exists("Load skin file..."));
}

#[test]
fn shaded_skin_and_all_sections_render() {
    let dir = tempfile::tempdir().unwrap();
    let skin = write_skin(dir.path(), "Shady.wsz");
    let config = Config {
        skin: Some(skin),
        shaded: true,
        ..Config::default()
    };
    let mut r = rig_with(config, 30, FakeChooser::default(), None);
    r.click("Play");
    r.harness.run_steps(3);
    assert_eq!(r.app().look_name(), "Shady");
    // Scrolling the playlist moves the first visible row.
    r.click("Playlist scroll");
    assert!(r.app().state.pl_scroll > 0);
}

#[test]
fn quit_persists_and_closes() {
    let mut r = rig(1);
    r.key_mod(cmd(), Key::Q);
    assert!(r.app().quit_requested);
}

#[derive(Debug)]
struct Dropped(PathBuf);

impl egui::DroppedFile for Dropped {
    fn path(&self) -> &Path {
        &self.0
    }
    fn bytes(&self) -> Result<Vec<u8>, String> {
        Ok(Vec::new())
    }
}

#[test]
fn dropping_files_adds_them() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("dropped.flac");
    std::fs::write(&song, b"").unwrap();
    let mut r = rig(0);
    r.harness
        .input_mut()
        .dropped_files
        .push(Arc::new(Dropped(song)));
    r.harness.run_steps(2);
    assert_eq!(r.app().controller.playlist().len(), 1);
    assert!(r.app().controller.title_text().contains("Added 1"));
}

#[test]
fn clutterbar_buttons() {
    let mut r = rig(2);
    r.click("Options (O)");
    r.click("About eleven");
    assert!(r.app().state.show_about);
    r.harness.state_mut().state.show_about = false;
    r.harness.run_steps(2);
    r.click("Always on top (A)");
    assert!(r.app().controller.config().always_on_top);
    r.click("Visualization (V)");
    assert_eq!(
        r.app().controller.config().vis_mode,
        eleven_core::VisMode::Oscilloscope
    );
    r.click("Double size (D)");
    assert!(r.app().controller.config().double_size);
    r.click("Double size (D)");
    r.click("1. Fake Artist - Title of 00");
    r.click("File info (I)");
    let first = r
        .app()
        .controller
        .playlist()
        .get(0)
        .map(eleven_core::Entry::id);
    assert_eq!(r.app().state.info, first);
}

#[test]
fn file_info_follows_its_entry_when_the_list_changes() {
    let mut r = rig(3);
    r.click("2. Fake Artist - Title of 01");
    r.key_mod(cmd(), Key::I);
    assert!(r.exists("Title of 01"));
    // Reverse the list: the window keeps showing the same track, now at row 2 of 3.
    r.app_mut().controller.playlist_mut().reverse();
    r.harness.run_steps(2);
    assert!(r.exists("Title of 01"));
    assert!(!r.exists("Title of 02"));
    // Removing the entry closes the window.
    r.app_mut().controller.playlist_mut().clear();
    r.harness.run_steps(2);
    assert_eq!(r.app().state.info, None);
}

#[test]
fn jump_highlight_stays_within_the_listed_results() {
    let mut r = rig(0);
    for i in 0..230 {
        r.app_mut()
            .controller
            .add_location(&format!("/music/song{i:03}.mp3"));
    }
    r.key(Key::J);
    // 230 matches, 200 listed: holding Down stops at the last listed one.
    for _ in 0..240 {
        r.harness.key_press(Key::ArrowDown);
    }
    r.harness.run_steps(2);
    assert_eq!(r.app().state.jump.as_ref().map(|j| j.selected), Some(199));
}

#[test]
fn equalizer_auto_presets() {
    let mut r = rig(2);
    r.click("Play");
    r.click("Presets");
    r.click("Save auto-preset for \"00\"");
    assert!(
        r.app()
            .controller
            .config()
            .eq_presets
            .iter()
            .any(|p| p.name == "00")
    );
    r.click("Equalizer auto");
    assert!(r.app().controller.config().eq_auto);
    r.click("Equalizer auto");
    assert!(!r.app().controller.config().eq_auto);
}

#[test]
fn the_wheel_scrolls_the_playlist() {
    let mut r = rig(40);
    // The rows cover the list, so this is where the pointer usually is.
    let row = r.at("3. Fake Artist - Title of 02", 0.5, 0.5);
    r.point(row);
    r.wheel(-100.0);
    assert_eq!(r.app().state.pl_scroll, 7, "100 points of 13-point rows");
    r.wheel(100.0);
    assert_eq!(r.app().state.pl_scroll, 0);
    let bar = r.at("Playlist scroll", 0.5, 0.5);
    r.point(bar);
    r.wheel(-100.0);
    assert_eq!(r.app().state.pl_scroll, 7);
    // Elsewhere, and under a dialog, the list stays put.
    let volume = r.at("Volume", 0.5, 0.5);
    r.point(volume);
    r.wheel(-100.0);
    r.key(Key::J);
    r.point(bar);
    r.wheel(-100.0);
    assert_eq!(r.app().state.pl_scroll, 7);
}

#[test]
fn only_the_left_button_moves_sliders() {
    for button in [PointerButton::Secondary, PointerButton::Middle] {
        let mut r = rig(1);
        r.play_100_seconds();
        let volume = r.app().controller.config().volume;
        for label in ["Volume", "Seek"] {
            let pos = r.at(label, 0.2, 0.5);
            r.point(pos);
            r.button(pos, button, true);
            assert_eq!(r.app().state.seek_drag, None);
            r.button(pos, button, false);
            r.key(Key::Escape);
        }
        assert!((r.app().controller.config().volume - volume).abs() < f32::EPSILON);
        assert_eq!(r.app().state.seek_drag, None, "the seek bar is not stuck");
        assert!(r.position() < 1.0);
    }
}

#[test]
fn hovering_works_after_moving_the_window() {
    use egui::ViewportCommand::StartDrag;
    let mut r = rig(1);
    let title = r.at("Menu", 0.5, 0.5) + vec2(100.0, 0.0);
    // A drag with the right button would leave the window stuck to the pointer.
    r.point(title);
    r.button(title, PointerButton::Secondary, true);
    r.harness
        .event(Event::PointerMoved(title + vec2(10.0, 0.0)));
    assert!(!r.window_commands().contains(&StartDrag));
    r.button(title, PointerButton::Secondary, false);

    r.point(title);
    r.button(title, PointerButton::Primary, true);
    r.harness
        .event(Event::PointerMoved(title + vec2(10.0, 0.0)));
    assert!(r.window_commands().contains(&StartDrag));
    // The window system moves the window and keeps the button release. Hovering still works,
    let balance = r.at("Balance", 0.5, 0.5);
    r.point(balance);
    r.harness.run_steps(60);
    assert!(r.exists("Balance: center"), "the tooltip shows");
    // and so does the first drag.
    let volume = r.at("Volume", 0.6, 0.5);
    r.point(volume);
    r.button(volume, PointerButton::Primary, true);
    for x in [10.0, 20.0, 30.0, 40.0] {
        r.point(volume - vec2(x, 0.0));
    }
    assert!(r.app().controller.config().volume < 0.01);
}

#[test]
fn the_volume_slider_has_no_tooltip() {
    let tooltips = |r: &Rig| {
        r.harness.ctx.memory(|m| {
            let layers = m.areas().visible_layer_ids();
            let tooltips = layers.iter().filter(|l| l.order == egui::Order::Tooltip);
            tooltips.count()
        })
    };
    // The balance slider shows that the test would see one.
    for (label, count) in [("Volume", 0), ("Balance", 1)] {
        let mut r = rig(0);
        let pos = r.at(label, 0.4, 0.5);
        r.point(pos);
        r.harness.run_steps(60);
        assert_eq!(tooltips(&r), count, "{label}, hovered");
        r.button(pos, PointerButton::Primary, true);
        r.point(pos + vec2(5.0, 0.0));
        r.harness.run_steps(2);
        assert_eq!(tooltips(&r), count, "{label}, dragged");
    }
}

#[test]
fn tab_does_not_disable_the_shortcuts() {
    let mut r = rig(2);
    r.click("2. Fake Artist - Title of 01");
    r.key(Key::Tab);
    r.key(Key::S);
    assert!(r.app().controller.config().shuffle);
    // Enter presses the focused control instead of playing the selection.
    r.key(Key::Enter);
    assert!(r.plays().is_empty());
    r.key(Key::Escape);
    r.key(Key::Enter);
    assert_eq!(r.plays(), [file(1)]);
}

#[test]
fn grabbing_a_knob_does_not_move_it() {
    let mut r = rig(1);
    let grab = r.at("1K Hz", 0.5, 0.5) + vec2(0.0, 5.0);
    r.press_at(grab);
    let gain = |r: &Rig| r.app().controller.config().equalizer.bands_db[4];
    assert!(gain(&r).abs() < f32::EPSILON, "{}", gain(&r));
    // Dragging moves the knob by as much as the pointer: 13 of 52 points is a quarter of 24 dB.
    r.harness.run_steps(30);
    r.point(grab);
    r.button(grab, PointerButton::Primary, true);
    r.point(grab - vec2(0.0, 13.0));
    r.button(grab - vec2(0.0, 13.0), PointerButton::Primary, false);
    assert!((gain(&r) - 6.0).abs() < 0.01, "{}", gain(&r));
}

#[test]
fn dragging_the_seek_bar_shows_the_time() {
    let mut r = rig(1);
    r.play_100_seconds();
    let (from, to) = (r.at("Seek", 0.2, 0.5), r.at("Seek", 0.5, 0.5));
    r.point(from);
    r.button(from, PointerButton::Primary, true);
    r.point(to);
    r.harness.run_steps(2);
    assert!(r.exists("Seek to 0:50"));
    assert!(r.position() < 1.0, "seeks on release");
    r.button(to, PointerButton::Primary, false);
    assert!((r.position() - 50.0).abs() < 1.0, "{}", r.position());
    r.harness.run_steps(2);
    assert!(!r.exists("Seek to 0:50"));
    // Escape gives up the drag.
    r.harness.run_steps(30);
    r.point(from);
    r.button(from, PointerButton::Primary, true);
    r.point(from + vec2(20.0, 0.0));
    r.key(Key::Escape);
    assert_eq!(r.app().state.seek_drag, None);
    r.button(from + vec2(20.0, 0.0), PointerButton::Primary, false);
    assert!((r.position() - 50.0).abs() < 1.0, "{}", r.position());
}

#[test]
fn file_info_is_about_the_clicked_track() {
    let mut r = rig(5);
    let info_row = |r: &Rig| {
        let id = r.app().state.info?;
        r.app().controller.playlist().index_of(id)
    };
    // The menu of a row in a selection of several.
    r.key_mod(cmd(), Key::A);
    let row = r.at("4. Fake Artist - Title of 03", 0.3, 0.5);
    r.right_click(row);
    r.click("File info");
    assert_eq!(info_row(&r), Some(3));
    // The title display shows the playing track, whichever is selected.
    r.app_mut().state.info = None;
    r.app_mut().controller.play_index(2);
    r.harness.run_steps(30);
    r.click("1. Fake Artist - Title of 00");
    r.harness.run_steps(30);
    let title = r.at("Volume", 0.5, 0.0) - vec2(0.0, 27.0);
    r.press_at(title);
    r.press_at(title);
    assert_eq!(info_row(&r), Some(2));
}

#[test]
fn right_click_opens_the_menu_over_any_control() {
    let mut r = rig(1);
    for label in [
        "Time display",
        "Visualizer",
        "Volume",
        "Seek",
        "Play",
        "Menu",
    ] {
        assert!(!r.exists("About eleven"));
        let pos = r.at(label, 0.5, 0.5);
        r.right_click(pos);
        assert!(r.exists("About eleven"), "over {label}");
        r.key(Key::Escape);
        r.harness.run_steps(20);
    }
    // The menu covers the controls under it.
    let pos = r.at("Volume", 0.5, 0.5);
    r.right_click(pos);
    r.click("About eleven");
    assert!(r.app().state.show_about);
    r.app_mut().state.show_about = false;
    r.key_mod(cmd(), Key::W);
    let pos = r.at("Play", 0.5, 0.5);
    r.right_click(pos);
    assert!(r.exists("About eleven"), "shaded");
}

/// A player with only the given sections.
fn small_player(shaded: bool, equalizer: bool, playlist: bool) -> Config {
    Config {
        shaded,
        show_equalizer: equalizer,
        show_playlist: playlist,
        ..Config::default()
    }
}

#[test]
fn the_window_grows_while_a_menu_or_dialog_is_open() {
    use egui::ViewportCommand::InnerSize;
    let height = |r: &mut Rig| {
        let mut height = None;
        for _ in 0..4 {
            for command in r.window_commands() {
                if let InnerSize(size) = command {
                    height = Some(size.y);
                }
            }
        }
        height
    };
    let mut r = rig_with(
        small_player(true, false, false),
        1,
        FakeChooser::default(),
        None,
    );
    // Shaded, there is only the title bar's button.
    r.harness.get_by_label("Menu").click();
    assert_eq!(height(&mut r), Some(303.0));
    r.harness.key_press(Key::Escape);
    assert_eq!(height(&mut r), Some(14.0));
    r.harness.key_press(Key::J);
    assert_eq!(height(&mut r), Some(320.0));
    r.harness.key_press(Key::Escape);
    assert_eq!(height(&mut r), Some(14.0));

    // Not where the player has room for the menu.
    let config = small_player(false, false, true);
    let mut r = rig_with(config, 1, FakeChooser::default(), None);
    r.harness.get_by_label("Menu").click();
    assert_eq!(height(&mut r), None);
    assert_eq!(r.menus().len(), 1);
    r.harness.key_press(Key::Escape);
    height(&mut r);
    // From the click down if that is see-through, and on the screen.
    for (framed, y, top, grown) in [
        (false, 10.0, Some(0.0), None),
        (false, 100.0, Some(0.0), Some(370.0)),
        (false, 100.0, Some(700.0), None),
        (false, 100.0, None, None),
        (true, 100.0, Some(0.0), None),
    ] {
        r.app_mut().controller.config_mut().decorations = framed;
        r.place_window(top);
        r.point(Pos2::new(100.0, y));
        for pressed in [true, false] {
            r.button(Pos2::new(100.0, y), PointerButton::Secondary, pressed);
        }
        assert_eq!(height(&mut r), grown, "{framed} {y} {top:?}");
        assert!(!r.menus().is_empty());
        r.harness.key_press(Key::Escape);
        height(&mut r);
    }
}

/// Whether something other than a shadow is drawn at `pos`.
fn is_painted(r: &Rig, pos: Pos2) -> bool {
    fn paints(shape: &egui::Shape, pos: Pos2) -> bool {
        match shape {
            egui::Shape::Vec(shapes) => shapes.iter().any(|s| paints(s, pos)),
            egui::Shape::Rect(rect) => {
                let filled = rect.fill != egui::Color32::TRANSPARENT && rect.blur_width == 0.0;
                filled && rect.rect.contains(pos)
            }
            _ => false,
        }
    }
    let shapes = &r.harness.output().shapes;
    shapes
        .iter()
        .any(|s| s.clip_rect.contains(pos) && paints(&s.shape, pos))
}

#[test]
fn the_window_is_see_through_around_menus_and_dialogs() {
    use eframe::App as _;
    let visuals = egui::Visuals::dark();
    let mut r = rig_with(
        small_player(true, false, false),
        1,
        FakeChooser::default(),
        None,
    );
    r.harness.set_size(vec2(275.0, 284.0));
    let (player, below) = (Pos2::new(3.0, 12.0), Pos2::new(20.0, 200.0));
    r.right_click(Pos2::new(200.0, 7.0));
    r.harness.run_steps(2);
    let menu = r.menus()[0].center();
    assert!(is_painted(&r, player) && is_painted(&r, menu));
    assert!(!is_painted(&r, below));
    assert_eq!(r.app().clear_color(&visuals), [0.0; 4]);
    r.key(Key::Escape);
    // Modal dialogs darken the player, and nothing else.
    r.key(Key::J);
    r.harness.run_steps(4);
    assert!(is_painted(&r, player));
    assert!(!is_painted(&r, Pos2::new(3.0, 280.0)));
    let dialog = r.harness.get_by_label("Jump to file").rect();
    assert!((14.0..50.0).contains(&dialog.top()), "{dialog:?}");
    r.key(Key::Escape);

    // A system window frame has a background.
    r.app_mut().controller.config_mut().decorations = true;
    r.right_click(Pos2::new(200.0, 7.0));
    r.harness.run_steps(2);
    assert!(is_painted(&r, below));
    assert_eq!(r.app().clear_color(&visuals), [0.0, 0.0, 0.0, 1.0]);
}

#[test]
fn the_window_is_opaque_unless_it_has_grown() {
    use egui::ViewportCommand::{InnerSize, Transparent};
    // What the window is told, in order: its height, and whether it is see-through.
    let told = |r: &mut Rig| -> Vec<String> {
        let commands: Vec<_> = (0..4).flat_map(|_| r.window_commands()).collect();
        let told = commands.iter().filter_map(|c| match c {
            InnerSize(size) => Some(size.y.to_string()),
            Transparent(on) => Some(on.to_string()),
            _ => None,
        });
        told.collect()
    };
    let config = small_player(true, false, false);
    let mut r = rig_with(config, 1, FakeChooser::default(), None);
    told(&mut r);
    r.harness.key_press(Key::J);
    assert_eq!(told(&mut r), ["true", "320"]);
    r.harness.key_press(Key::Escape);
    assert_eq!(told(&mut r), ["14", "false"]);
    // Never inside a system window frame.
    r.app_mut().controller.config_mut().decorations = true;
    r.harness.key_press(Key::J);
    assert_eq!(told(&mut r), ["320"]);
}

#[test]
fn menus_close_when_the_window_loses_focus() {
    let mut r = rig(0);
    r.right_click(Pos2::new(100.0, 60.0));
    r.point_at_entry("Playback");
    assert_eq!(r.menus().len(), 2);
    r.harness.event(Event::WindowFocused(false));
    r.harness.run_steps(3);
    assert!(r.menus().is_empty());
}

#[test]
fn dialogs_and_menus_fit_the_window() {
    let long = "A very long name that goes on and on, much wider than the player's window";
    let mut config = Config {
        output_device: Some(long.to_owned()),
        ..Config::default()
    };
    config.eq_presets = (0..30)
        .map(|i| eleven_core::eq::EqPreset {
            name: format!("{i} {long}"),
            preamp_db: 0.0,
            bands_db: [0.0; 10],
        })
        .collect();
    let mut r = rig_with(config, 0, FakeChooser::default(), None);
    let path = format!("/music/{long}/{long}.mp3");
    r.app_mut().controller.add_location(&path);
    let fits = |r: &mut Rig, label: &str| {
        r.harness.run_steps(4);
        let rect = r.harness.get_by_label(label).rect();
        let window = r.harness.ctx.content_rect();
        assert!(window.contains_rect(rect), "{label}: {rect:?}");
    };
    r.app_mut().state.show_about = true;
    fits(&mut r, "Previous / Play / Pause / Stop / Next");
    r.app_mut().state.show_about = false;
    r.harness.run_steps(2);
    r.click("File info (I)");
    fits(&mut r, &path);
    r.app_mut().state.info = None;
    r.app_mut().state.show_prefs = true;
    r.app_mut().state.devices = Some(vec![long.to_owned()]);
    r.harness.run_steps(4);
    r.harness
        .get_by_role(egui::accesskit::Role::ComboBox)
        .click();
    fits(&mut r, "System default");
    fits(&mut r, long);
    r.key(Key::Escape);
    r.app_mut().state.show_prefs = false;
    r.harness.run_steps(2);
    r.click("Presets");
    fits(&mut r, "Save preset...");
    fits(&mut r, "Reset to flat");
}

/// Opens each submenu of the open main menu and checks that nothing is covered or cut off.
fn check_submenus(r: &mut Rig, open: impl Fn(&mut Rig)) {
    for name in ["Playback", "Options", "Visualization"] {
        open(r);
        r.harness.run_steps(2);
        let menu = r.menus();
        r.point_at_entry(name);
        let menus = r.menus();
        let window = r.harness.ctx.content_rect();
        assert_eq!(menus.len(), 2, "{name}: {menu:?}");
        assert!(!menus[0].intersects(menus[1]), "{name}: {menus:?}");
        for m in &menus {
            assert!(window.contains_rect(*m), "{name}: {menus:?}");
        }
        r.key(Key::Escape);
        r.harness.run_steps(20);
    }
}

#[test]
fn submenus_open_beside_the_main_menu() {
    for (shaded, equalizer, playlist, player) in [
        (false, true, true, 398.0_f32),
        (false, false, true, 282.0),
        (false, true, false, 232.0),
        (false, false, false, 116.0),
        (true, false, false, 14.0),
    ] {
        let config = small_player(shaded, equalizer, playlist);
        let mut r = rig_with(config, 0, FakeChooser::default(), None);
        // As the window grows.
        let height = |y: f32| vec2(275.0, player.max(y + 270.0));
        let ys: &[u8] = if shaded { &[7] } else { &[7, 60, 113] };
        for x in (4_u8..=255).step_by(15) {
            for y in ys {
                let click = Pos2::new(x.into(), (*y).into());
                r.harness.set_size(height(click.y));
                check_submenus(&mut r, |r| {
                    r.right_click(click);
                    // It hangs from the click, give or take the space between the two places
                    // where submenus fit.
                    let menu = r.menus()[0];
                    assert!(menu.distance_to_pos(click) < 10.0, "{click:?}: {menu:?}");
                    assert!((menu.top() - click.y).abs() < 1.0, "{click:?}: {menu:?}");
                });
            }
        }
        let grown = if player < 270.0 { 303.0 } else { player };
        r.harness.set_size(vec2(275.0, grown));
        check_submenus(&mut r, |r| r.click("Menu"));
        if !shaded {
            check_submenus(&mut r, |r| r.click("Options (O)"));
        }
    }
}

#[test]
fn submenus_can_be_reached_on_both_sides() {
    let mut r = rig(0);
    for x in [60.0, 200.0] {
        let before = r.app().controller.config().repeat;
        r.right_click(Pos2::new(x, 60.0));
        r.point_at_entry("Options");
        let from = r.harness.ctx.pointer_hover_pos().expect("a pointer");
        let to = r.entry("Repeat");
        // Diagonally, across the other entries of the menu.
        for step in 1_u8..=10 {
            r.point(from + (to - from) * (f32::from(step) / 10.0));
        }
        r.press_at(to);
        assert_ne!(r.app().controller.config().repeat, before, "from {x}");
        assert!(r.menus().is_empty());
        r.harness.run_steps(20);
    }
}

#[test]
fn presets_are_deleted_from_the_presets_menu() {
    let preset = |name: &str| eleven_core::eq::EqPreset {
        name: name.to_owned(),
        preamp_db: 0.0,
        bands_db: [0.0; 10],
    };
    let config = Config {
        eq_presets: vec![preset("Mine"), preset("Yours")],
        ..Config::default()
    };
    let mut r = rig_with(config, 0, FakeChooser::default(), None);
    r.click("Presets");
    r.click("Delete preset...");
    // The same menu, not another one on top of it.
    assert_eq!(r.menus().len(), 1);
    assert!(r.exists("Yours"));
    assert!(!r.exists("Rock"), "built-in presets can't be deleted");
    r.click("Back");
    r.harness.run_steps(2);
    assert!(r.exists("Rock"));
    // Both open at their final size.
    let menu = r.menus();
    r.harness.run_steps(10);
    assert_eq!(r.menus(), menu);
    r.click("Delete preset...");
    r.click("Mine");
    let names = |r: &Rig| -> Vec<String> {
        let presets = &r.app().controller.config().eq_presets;
        presets.iter().map(|p| p.name.clone()).collect()
    };
    assert_eq!(names(&r), ["Yours"]);
    r.harness.run_steps(2);
    assert!(r.menus().is_empty());
    // It opens with the presets to load again.
    r.click("Presets");
    assert!(r.exists("Rock"));
    r.click("Yours");
    assert_eq!(names(&r), ["Yours"]);
    r.harness.run_steps(2);
    assert!(r.menus().is_empty());
    // A click on the button closes the menu too.
    r.click("Presets");
    r.click("Presets");
    r.harness.run_steps(2);
    assert!(r.menus().is_empty());
}

#[test]
fn egui_is_configured_for_the_player() {
    // A bare context: the test harness picks a theme itself, and the app undoes other zooms.
    let ctx = egui::Context::default();
    eleven_app::ui::configure(&ctx);
    let input = egui::RawInput {
        system_theme: Some(egui::Theme::Light),
        events: vec![
            Event::ModifiersChanged(cmd()),
            Event::Key {
                key: Key::Plus,
                physical_key: None,
                pressed: true,
                repeat: false,
                modifiers: cmd(),
            },
        ],
        ..egui::RawInput::default()
    };
    for input in [input, egui::RawInput::default()] {
        let mut output = ctx.run_ui(input, |ui| {
            assert!(
                ui.visuals().dark_mode,
                "menus and dialogs ignore a light system theme"
            );
        });
        output.textures_delta.clear();
    }
    // Double size is the only zoom.
    assert!((ctx.zoom_factor() - 1.0).abs() < f32::EPSILON);
}

#[test]
fn the_wheel_scrolls_the_jump_list() {
    let mut r = rig(100);
    r.key(Key::J);
    let top = |r: &Rig| {
        // The playlist behind the dialog has a row with this name too.
        let rows = r.harness.query_all_by_label("1. Fake Artist - Title of 00");
        rows.last().unwrap().rect().top()
    };
    let start = top(&r);
    r.point(r.harness.ctx.content_rect().center());
    r.wheel(-300.0);
    let scrolled = top(&r);
    assert!(scrolled < start - 200.0, "{start} -> {scrolled}");
    r.harness.run_steps(30);
    assert!((top(&r) - scrolled).abs() < 1.0, "it stays there");
    // Moving the highlight brings it back into view.
    r.key(Key::ArrowDown);
    r.harness.run_steps(60);
    assert!(top(&r) > scrolled + 200.0);
}

#[test]
fn enter_right_after_the_last_letter_jumps_to_the_new_result() {
    let mut r = rig(6);
    r.key(Key::J);
    // Both in one frame, as when a fast typist meets a slow frame.
    let events = &mut r.harness.input_mut().events;
    events.push(Event::Text("of 03".into()));
    events.push(Event::Key {
        key: Key::Enter,
        physical_key: None,
        pressed: true,
        repeat: false,
        modifiers: Modifiers::NONE,
    });
    r.harness.run_steps(2);
    assert_eq!(r.plays(), [file(3)]);
}

#[test]
fn enter_in_preferences_only_ends_the_edit() {
    let mut r = rig(6);
    r.click("3. Fake Artist - Title of 02");
    r.key_mod(cmd(), Key::P);
    let rows = r.harness.get_by_role(egui::accesskit::Role::SpinButton);
    let pos = rows.rect().center();
    r.press_at(pos);
    r.harness.event(Event::Text("12".into()));
    r.harness.run_steps(2);
    r.key(Key::Enter);
    assert_eq!(r.app().controller.config().playlist_rows, 12);
    assert_eq!(r.plays(), [], "the selected track does not start");
    r.key(Key::Enter);
    assert_eq!(r.plays(), [file(2)], "the next Enter is a shortcut again");
}

#[test]
fn delete_leaves_a_hidden_playlist_alone() {
    let mut r = rig(3);
    r.click("2. Fake Artist - Title of 01");
    r.click("Playlist");
    r.key(Key::Delete);
    r.key(Key::Backspace);
    assert_eq!(r.app().controller.playlist().len(), 3);
    r.click("Playlist");
    r.key(Key::Backspace);
    assert_eq!(r.app().controller.playlist().len(), 2);
}

#[test]
fn the_player_goes_on_while_a_file_dialog_is_open() {
    let dir = tempfile::tempdir().unwrap();
    let song = dir.path().join("song.mp3");
    std::fs::write(&song, b"").unwrap();
    let chooser = FakeChooser {
        files: Some(vec![song.clone()]),
        thinking: Arc::new(AtomicBool::new(true)),
        ..FakeChooser::default()
    };
    let thinking = Arc::clone(&chooser.thinking);
    let mut r = rig_with(Config::default(), 2, chooser, None);
    r.click("Play");
    r.click("Open");
    // The track ends while the user looks for files.
    r.backend.lock().unwrap().state = PlaybackState::Stopped;
    r.backend.lock().unwrap().events.push(PlayerEvent::Finished);
    r.harness.run_steps(2);
    assert_eq!(r.plays(), [file(0), file(1)]);
    r.key_mod(cmd(), Key::S);
    assert!(r.app().controller.title_text().contains("still open"));
    thinking.store(false, Ordering::Relaxed);
    r.harness.run_steps(2);
    let list = r.app().controller.playlist();
    assert_eq!(list.len(), 3);
    assert_eq!(list.get(2).unwrap().location, Location::File(song));
    // Cancelling changes nothing, and the next dialog can open.
    r.key_mod(cmd(), Key::S);
    r.key_mod(cmd(), Key::O);
    assert_eq!(r.app().controller.playlist().len(), 1);
}

#[test]
fn file_info_stays_with_a_playing_track_that_was_removed() {
    let mut r = rig(3);
    r.play_100_seconds();
    r.app_mut().controller.playlist_mut().remove_indices(&[0]);
    r.click("File info (I)");
    r.harness.run_steps(20); // the window fades in
    assert!(r.exists("Title of 00") && r.exists("44100 Hz"));
    r.key(Key::V); // stop (the window covers the button)
    r.harness.run_steps(20); // and out
    assert!(!r.exists("File info"));
}

#[test]
fn tooltips_go_when_a_dialog_opens_over_them() {
    for (label, tooltip) in [
        ("600 Hz", "600 Hz: +0.0 dB (double-click to reset)"),
        ("Open", "Add files (L)"),
    ] {
        let mut r = rig(3);
        r.point(r.at(label, 0.5, 0.5));
        r.harness.run_steps(60);
        assert!(r.exists(tooltip), "{label}");
        // The pointer stays where it is: over the dialog now.
        r.key(Key::J);
        r.harness.run_steps(2);
        assert!(!r.exists(tooltip), "{label}");
        r.key(Key::Escape);
        r.harness.run_steps(60);
        assert!(r.exists(tooltip), "{label}");
    }
}

const FULL_SCREEN: &str = "Full-screen visualizer";

impl Rig {
    /// What the window system reports, and the size it gives the window.
    fn window_is(&mut self, full_screen: bool, size: egui::Vec2) {
        let viewports = &mut self.harness.input_mut().viewports;
        let window = viewports.entry(egui::ViewportId::ROOT).or_default();
        window.fullscreen = Some(full_screen);
        self.harness.set_size(size);
    }

    /// Presses a key and returns the commands that this sent to the window. (`key_press` also
    /// releases it, in a frame of its own, and only the last frame's commands are kept.)
    fn commands_of_key(&mut self, key: Key) -> Vec<egui::ViewportCommand> {
        self.harness.event(Event::Key {
            key,
            physical_key: None,
            pressed: true,
            repeat: false,
            modifiers: Modifiers::NONE,
        });
        self.window_commands()
    }

    /// Runs until the window's size has settled after leaving full screen.
    fn settle(&mut self) -> Vec<egui::ViewportCommand> {
        (0..70).flat_map(|_| self.window_commands()).collect()
    }
}

#[test]
fn full_screen_and_back() {
    use egui::ViewportCommand::{Fullscreen, InnerSize, MaxInnerSize, Resizable};
    let mut r = rig(2);
    let player = vec2(275.0, 398.0);
    let screen = vec2(1920.0, 1080.0);
    r.window_is(false, player);
    r.harness.run_steps(2);
    r.play_100_seconds();

    let sent = r.commands_of_key(Key::F);
    let at = |c: &egui::ViewportCommand| sent.iter().position(|s| s == c).unwrap();
    // A window that can't be resized may not go full screen.
    assert!(at(&Resizable(true)) < at(&Fullscreen(true)), "{sent:?}");
    assert!(at(&MaxInnerSize(egui::Vec2::INFINITY)) < at(&Fullscreen(true)));
    // Before the window system has done anything, "not full screen" does not mean "left".
    assert!(r.settle().is_empty());
    assert!(r.exists(FULL_SCREEN) && !r.exists("Play"));

    r.window_is(true, screen);
    assert!(r.settle().is_empty(), "nothing resizes the window now");
    assert_eq!(r.harness.get_by_label(FULL_SCREEN).rect().size(), screen);

    // Playback keys work; keys that need the player don't.
    r.key(Key::C);
    assert_eq!(r.state(), PlaybackState::Paused);
    r.key(Key::J);
    r.key_mod(cmd(), Key::D);
    assert!(r.app().state.jump.is_none() && !r.app().controller.config().double_size);

    // The window is still large when macOS says that full screen is over.
    assert!(r.commands_of_key(Key::Escape).contains(&Fullscreen(false)));
    r.window_is(false, screen);
    for _ in 0..30 {
        assert!(r.window_commands().is_empty());
    }
    r.window_is(false, player);
    let sent = r.settle();
    let at = |c: &egui::ViewportCommand| sent.iter().position(|s| s == c).unwrap();
    assert!(at(&Resizable(false)) < at(&InnerSize(player)), "{sent:?}");
    assert!(r.exists("Play") && !r.exists(FULL_SCREEN));
}

#[test]
fn leaving_full_screen_by_other_means() {
    use egui::ViewportCommand::{Fullscreen, InnerSize};
    let player = vec2(275.0, 398.0);
    let mut r = rig(1);
    // The window manager ends it, and leaves the window at some other size.
    r.key(Key::F);
    r.window_is(true, vec2(1920.0, 1080.0));
    r.harness.run_steps(2);
    r.window_is(false, vec2(800.0, 600.0));
    let sent = r.settle();
    assert!(sent.contains(&InnerSize(player)), "{sent:?}");
    assert!(r.exists("Play"));

    // A double-click.
    r.key(Key::F);
    r.window_is(true, vec2(1920.0, 1080.0));
    r.harness.run_steps(60);
    let middle = Pos2::new(900.0, 500.0);
    r.point(middle);
    for pressed in [true, false, true] {
        r.button(middle, PointerButton::Primary, pressed);
    }
    assert!(r.exists(FULL_SCREEN), "a single click does nothing");
    r.harness.event(Event::PointerButton {
        pos: middle,
        button: PointerButton::Primary,
        pressed: false,
        modifiers: Modifiers::NONE,
    });
    assert!(r.window_commands().contains(&Fullscreen(false)));

    // `F` again before the window is back: full screen after all.
    assert!(r.commands_of_key(Key::F).contains(&Fullscreen(true)));
    r.settle();
    assert!(r.exists(FULL_SCREEN));
}

#[test]
fn full_screen_from_the_menu_hides_the_idle_pointer() {
    let mut r = rig(1);
    r.right_click(Pos2::new(60.0, 60.0));
    r.point_at_entry("Visualization");
    let entry = r.entry("Full screen");
    r.press_at(entry);
    assert!(r.exists(FULL_SCREEN));
    assert!(r.menus().is_empty());

    let cursor = |r: &Rig| r.harness.output().platform_output.cursor_icon;
    r.window_is(true, vec2(1920.0, 1080.0));
    r.point(Pos2::new(500.0, 500.0));
    assert_ne!(cursor(&r), egui::CursorIcon::None);
    r.harness.run_steps(200);
    assert_eq!(cursor(&r), egui::CursorIcon::None);
    r.point(Pos2::new(510.0, 500.0));
    assert_ne!(cursor(&r), egui::CursorIcon::None);
}

#[test]
fn choosing_a_full_screen_visualizer() {
    use eleven_core::FullScreenVis;
    let mut r = rig(1);
    let chosen = |r: &Rig| r.app().controller.config().full_screen_vis;
    // In the player these keys do nothing.
    r.key(Key::Num3);
    assert_eq!(chosen(&r), FullScreenVis::Bars);
    assert!(r.app().controller.full_vis().is_none());
    r.play_100_seconds();
    r.key(Key::F);
    r.window_is(true, vec2(1920.0, 1080.0));
    for expected in FullScreenVis::ALL {
        assert_eq!(chosen(&r), expected);
        r.backend.lock().unwrap().vis =
            (0..4_096_u16).map(|i| (f32::from(i) * 0.1).sin()).collect();
        r.harness.run_steps(3);
        assert!(!r.app().controller.full_vis().unwrap().is_silent());
        r.key(Key::Space);
    }
    assert_eq!(chosen(&r), FullScreenVis::Bars);
    r.key_mod(Modifiers::SHIFT, Key::Space);
    assert_eq!(chosen(&r), FullScreenVis::Warp);
    r.key(Key::Num8);
    assert_eq!(chosen(&r), FullScreenVis::Fire);

    // Some time after the sound has gone, the picture stands still.
    r.key(Key::V);
    r.harness.run_steps(60);
    assert!(r.app().state.full_screen.is_moving());
    r.harness.run_steps(400);
    assert!(!r.app().state.full_screen.is_moving());

    r.key(Key::Escape);
    r.window_is(false, vec2(275.0, 398.0));
    r.settle();
    assert!(
        r.app().controller.full_vis().is_none(),
        "no work in the player"
    );
}
