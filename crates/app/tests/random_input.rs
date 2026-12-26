//! Random keys, clicks, drags, wheel turns and player events against the whole player, looking
//! for panics, clashing widget ids and broken state.
//!
//! The runs are the same every time. To look further, choose other seeds and more of them:
//! `SEED=1000 RUNS=700 cargo test --release -p eleven --test random_input`.

use std::path::Path;
use std::time::Duration;

use egui::{Event, Key, Modifiers, PointerButton, Pos2, ViewportCommand, pos2, vec2};
use egui_kittest::Harness;
use eleven_app::backend::MediaCommand;
use eleven_app::backend::fake::{FakeBackend, FakeChooser, FakeMediaControls, FakeTags};
use eleven_app::{Controller, ElevenApp, Persistence};
use eleven_core::{Config, PlaybackState, PlayerEvent, TrackInfo};

/// Steps per run.
const STEPS: usize = 400;

const KEYS: &[Key] = &[
    Key::Z,
    Key::X,
    Key::C,
    Key::V,
    Key::B,
    Key::L,
    Key::J,
    Key::ArrowUp,
    Key::ArrowDown,
    Key::ArrowLeft,
    Key::ArrowRight,
    Key::S,
    Key::R,
    Key::F,
    Key::G,
    Key::E,
    Key::D,
    Key::W,
    Key::T,
    Key::P,
    Key::A,
    Key::O,
    Key::I,
    Key::Num0,
    Key::Num5,
    Key::Num7,
    Key::Num9,
    Key::Delete,
    Key::Backspace,
    Key::Enter,
    Key::Escape,
    Key::Tab,
    Key::Space,
    Key::Home,
    Key::End,
    Key::PageDown,
];

fn pick<T: Clone>(rng: &mut fastrand::Rng, items: &[T]) -> T {
    items[rng.usize(..items.len())].clone()
}

fn player_event(rng: &mut fastrand::Rng) -> PlayerEvent {
    let info = TrackInfo {
        title: rng.bool().then(|| "Station".into()),
        sample_rate: pick(rng, &[8_000, 44_100, 192_000]),
        channels: rng.u16(1..7),
        bitrate_kbps: rng.bool().then(|| rng.u32(0..5_000)),
        duration: rng.bool().then(|| Duration::from_secs(rng.u64(0..20_000))),
        seekable: rng.bool(),
        codec: "mp3".into(),
    };
    match rng.u8(0..7) {
        0 | 1 => PlayerEvent::Started(info),
        2 => PlayerEvent::FormatChanged(info),
        3 => PlayerEvent::Buffering(rng.u8(0..=100)),
        4 => PlayerEvent::StreamTitle("Song".into()),
        5 => PlayerEvent::Finished,
        _ => PlayerEvent::Error("bad".into()),
    }
}

fn button(pos: Pos2, button: PointerButton, pressed: bool, modifiers: Modifiers) -> Event {
    Event::PointerButton {
        pos,
        button,
        pressed,
        modifiers,
    }
}

/// What egui paints when two widgets share an id.
fn id_clash(shape: &egui::Shape) -> bool {
    match shape {
        egui::Shape::Text(text) => text.galley.text().contains("use of"),
        egui::Shape::Vec(shapes) => shapes.iter().any(id_clash),
        _ => false,
    }
}

#[allow(clippy::too_many_lines)] // one arm per kind of input
fn run(seed: u64, dir: &Path) {
    let mut rng = fastrand::Rng::with_seed(seed);
    let rng = &mut rng;
    let skin = dir.join("skins/a.wsz");
    let config = Config {
        shaded: rng.bool(),
        show_equalizer: rng.bool(),
        show_playlist: rng.bool(),
        double_size: rng.bool(),
        shuffle: rng.bool(),
        repeat: rng.bool(),
        playlist_rows: rng.usize(3..=12),
        skin: rng.bool().then(|| skin.clone()),
        ..Config::default()
    };
    let (backend, player) = FakeBackend::new();
    let media = FakeMediaControls::default();
    let mut controller = Controller::new(
        config,
        Box::new(backend),
        Box::new(FakeTags::default()),
        Box::new(media.clone()),
        Persistence::default(),
    );
    for i in 0..rng.usize(0..30) {
        controller.add_location(&if rng.u8(0..5) == 0 {
            format!("http://radio.example/{i}")
        } else {
            format!("/music/{i:03}.mp3")
        });
    }
    let chooser = FakeChooser {
        files: rng
            .bool()
            .then(|| vec![dir.join("a.mp3"), dir.join("l.m3u")]),
        folder: rng.bool().then(|| dir.to_owned()),
        save: rng.bool().then(|| dir.join("out.pls")),
        skin: rng.bool().then_some(skin),
        ..FakeChooser::default()
    };
    let app = ElevenApp::new(controller, Box::new(chooser), Some(dir.join("skins")));
    let mut size = vec2(275.0, 300.0);
    let mut harness = Harness::builder()
        .with_size(size)
        .with_step_dt(1.0 / 60.0)
        .build_ui_state(
            |ui, app: &mut ElevenApp| {
                app.tick(ui.ctx());
                app.show(ui);
            },
            app,
        );
    eleven_app::ui::configure(&harness.ctx);

    let cmd = Modifiers {
        command: true,
        ctrl: true,
        ..Modifiers::NONE
    };
    let modifiers = [
        Modifiers::NONE,
        Modifiers::NONE,
        Modifiers::NONE,
        Modifiers::ALT,
        Modifiers::SHIFT,
        cmd,
        cmd | Modifiers::SHIFT,
    ];
    let mut held = false;
    let mut log = Vec::new();
    for step in 0..STEPS {
        let pos = pos2(rng.f32() * size.x, rng.f32() * size.y);
        let mods = pick(rng, &modifiers);
        let primary = PointerButton::Primary;
        log.push(match rng.u8(0..20) {
            0..=4 => {
                let key = pick(rng, KEYS);
                harness.key_press_modifiers(mods, key);
                format!("key {mods:?} {key:?}")
            }
            5..=9 if !held => {
                let which = pick(rng, &[primary, primary, primary, PointerButton::Secondary]);
                let times = rng.usize(1..=2);
                harness.event(Event::PointerMoved(pos));
                for _ in 0..times {
                    harness.event(button(pos, which, true, mods));
                    harness.event(button(pos, which, false, mods));
                }
                format!("click {which:?} x{times} at {pos:?} {mods:?}")
            }
            // Press here, and let go somewhere else later.
            10 | 11 => {
                held = !held;
                harness.event(Event::PointerMoved(pos));
                harness.event(button(pos, primary, held, mods));
                format!("held {held} at {pos:?}")
            }
            12 => {
                harness.event(Event::PointerGone);
                "pointer gone".into()
            }
            13 => {
                let delta = vec2(0.0, rng.f32() * 400.0 - 200.0);
                harness.event(Event::MouseWheel {
                    unit: egui::MouseWheelUnit::Point,
                    delta,
                    modifiers: Modifiers::NONE,
                    phase: egui::TouchPhase::Move,
                    source: egui::MouseWheelSource::Wheel,
                });
                format!("wheel {delta:?}")
            }
            14 => {
                let texts = ["0", "a", "http://x/y", "é", "\u{202e}", " ", "99999999999"];
                let text = pick(rng, &texts);
                harness.event(Event::Text(text.into()));
                format!("text {text:?}")
            }
            15 | 16 => {
                let event = player_event(rng);
                let line = format!("{event:?}");
                let mut player = player.lock().unwrap();
                if matches!(event, PlayerEvent::Finished | PlayerEvent::Error(_)) {
                    player.state = PlaybackState::Stopped;
                }
                player.position = Duration::from_millis(rng.u64(0..30_000_000));
                player.vis = (0..rng.usize(0..3_000)).map(|_| rng.f32() - 0.5).collect();
                player.events.push(event);
                line
            }
            17 => {
                let commands = [
                    MediaCommand::Play,
                    MediaCommand::Pause,
                    MediaCommand::Toggle,
                    MediaCommand::Stop,
                    MediaCommand::Next,
                    MediaCommand::Previous,
                ];
                let command = pick(rng, &commands);
                let line = format!("media {command:?}");
                media.state.lock().unwrap().incoming.push(command);
                line
            }
            18 => {
                harness.run_steps(rng.usize(1..30));
                "wait".into()
            }
            _ => {
                harness.event(Event::PointerMoved(pos));
                format!("move to {pos:?}")
            }
        });
        for _ in 0..rng.usize(1..4) {
            harness.step();
            let viewports = harness.output().viewport_output.values();
            for command in viewports.flat_map(|v| &v.commands) {
                if let ViewportCommand::InnerSize(wanted) = command {
                    size = *wanted;
                }
            }
            harness.set_size(size);
        }

        let shapes = &harness.output().shapes;
        let app = harness.state();
        let config = app.controller.config();
        let list = app.controller.playlist();
        let started = player.lock().unwrap().plays().last().cloned();
        let problem = if shapes.iter().any(|s| id_clash(&s.shape)) {
            "two widgets share an id"
        } else if !(0.0..=1.0).contains(&config.volume)
            || !(-1.0..=1.0).contains(&config.balance)
            || !(3..=40).contains(&config.playlist_rows)
        {
            "a setting is out of range"
        } else if list.shuffle_order().len() != list.len() {
            "the shuffle order does not match the list"
        } else if config.show_playlist && app.state.pl_scroll > list.len() {
            "scrolled past the end"
        } else if app.controller.is_active()
            && app.controller.playing_entry().map(|e| &e.location) != started.as_ref()
        {
            "not what is playing is on display"
        } else {
            continue;
        };
        let recent = &log[log.len().saturating_sub(12)..];
        panic!("seed {seed}, step {step}: {problem}\n{config:?}\n{recent:#?}");
    }
}

#[test]
fn random_input_breaks_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let file = |name: &str, data: &[u8]| std::fs::write(dir.path().join(name), data).unwrap();
    std::fs::create_dir(dir.path().join("skins")).unwrap();
    file("a.mp3", b"");
    file("l.m3u", b"#EXTINF:3,x\nb.mp3\nhttp://r/s\n");
    let skin = eleven_skin::synthetic::SyntheticSkin::default().build();
    file("skins/a.wsz", &skin);
    file("skins/broken.wsz", b"nope");
    let number = |name: &str, default: u64| {
        std::env::var(name).map_or(default, |v| v.parse().expect("a whole number"))
    };
    let first = number("SEED", 0);
    for seed in first..first + number("RUNS", 4) {
        run(seed, dir.path());
    }
}
