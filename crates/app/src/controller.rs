//! The application controller: everything the player does, independent of how it is drawn.
//!
//! The UI calls methods on [`Controller`] and reads its state; the controller talks to the
//! audio engine, tag scanner and OS media controls through the traits in [`crate::backend`],
//! which makes all of this testable with fakes.

use std::collections::HashSet;
use std::ffi::OsStr;
use std::ops::{Deref, DerefMut};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eleven_core::analyzer::{Analyzer, oscilloscope};
use eleven_core::eq::{BANDS, EqPreset, MAX_GAIN_DB, builtin_presets};
use eleven_core::format::{ClockDisplay, Marquee, marquee_text, single_line};
use eleven_core::playlist::{Entry, SortKey};
use eleven_core::playlist_io::{self, PlaylistItem};
use eleven_core::{
    Config, EntryId, Location, PlaybackState, PlayerEvent, Playlist, SelectMode, TrackInfo,
    VisAnalysis, VisMode, is_audio_path,
};

use crate::backend::{Backend, MediaCommand, MediaControls, TagReader};

/// How long transient messages stay in the title display, in seconds.
const MESSAGE_SECS: f32 = 3.0;
/// How long the visualiser keeps showing the last samples while no new ones come in, in seconds:
/// longer than any sound card's block, too short to look stuck when playback stalls.
const VIS_HOLD_SECS: f32 = 0.25;
/// Number of oscilloscope points (one per visualiser pixel column).
pub const SCOPE_POINTS: usize = 76;
/// Maximum directory depth when adding folders (guards against symlink loops).
const MAX_DEPTH: usize = 32;
/// Seconds moved by the seek keys.
pub const SEEK_STEP: Duration = Duration::from_secs(5);
/// Volume change per key press.
pub const VOLUME_STEP: f32 = 0.05;

/// Where the controller persists state. `None` fields disable persistence (tests).
#[derive(Debug, Clone, Default)]
pub struct Persistence {
    /// The TOML config file.
    pub config_file: Option<PathBuf>,
    /// The auto-saved playlist (M3U).
    pub playlist_file: Option<PathBuf>,
}

/// Mutable access to the controller's playlist (see [`Controller::playlist_mut`]). Dropping it
/// refreshes the title display, so no edit (clear, reverse, crop...) leaves it stale.
pub struct PlaylistEdit<'a> {
    controller: &'a mut Controller,
}

impl Deref for PlaylistEdit<'_> {
    type Target = Playlist;
    fn deref(&self) -> &Playlist {
        &self.controller.playlist
    }
}

impl DerefMut for PlaylistEdit<'_> {
    fn deref_mut(&mut self) -> &mut Playlist {
        &mut self.controller.playlist
    }
}

impl Drop for PlaylistEdit<'_> {
    fn drop(&mut self) {
        self.controller.refresh_marquee();
    }
}

/// Makes `path` absolute against the current directory. Playlist entries must not depend on
/// the directory eleven was started from: the saved playlist resolves relative paths against
/// its own folder.
fn absolute(path: &Path) -> PathBuf {
    std::path::absolute(path).unwrap_or_else(|_| path.to_owned())
}

/// What the OS media controls were last told: state, title, artist and length.
type Published = (PlaybackState, String, Option<String>, Option<Duration>);

/// Reads the entries of files, folders (recursively) and playlist files, without adding them.
/// Also returns the last failure, worded for the title display.
fn read_items(paths: &[PathBuf]) -> (Vec<PlaylistItem>, Option<String>) {
    let mut items = Vec::new();
    let mut error = None;
    for path in paths {
        if path.is_dir() {
            let mut files = Vec::new();
            collect_audio_files(path, 0, &mut HashSet::new(), &mut files);
            items.extend(
                files
                    .into_iter()
                    .map(|f| PlaylistItem::new(Location::File(f))),
            );
        } else if playlist_io::is_playlist_path(path) {
            match playlist_io::load(path) {
                Ok(listed) => items.extend(listed),
                Err(e) => error = Some(format!("Cannot load playlist: {e}")),
            }
        } else if path.is_file() && is_audio_path(path) {
            items.push(PlaylistItem::new(Location::File(path.clone())));
        }
    }
    (items, error)
}

/// The player.
pub struct Controller {
    config: Config,
    playlist: Playlist,
    backend: Box<dyn Backend>,
    tags: Box<dyn TagReader>,
    media: Box<dyn MediaControls>,
    persistence: Persistence,
    analyzer: Analyzer,
    /// The detailed analysis, while the full-screen visualizer needs it.
    full_vis: Option<VisAnalysis>,
    /// The latest visualiser samples, oldest first, and for how long none have come in.
    vis_history: Vec<f32>,
    vis_idle: f32,
    scope: Vec<f32>,
    marquee: Marquee,
    /// The entry being played, as it was when it started: it can be removed from the playlist
    /// and play on. Read it with [`Controller::playing_entry`].
    playing: Option<Entry>,
    track: Option<TrackInfo>,
    stream_title: Option<String>,
    buffering: Option<u8>,
    message: Option<(String, f32)>,
    consecutive_errors: usize,
    last_published: Option<Published>,
    /// Generation of the track requested from the backend, until it stops, ends or fails.
    /// Events for any other generation are stale. While a stream connects and buffers, this
    /// is set although the backend still reports `Stopped`.
    generation: Option<u64>,
    /// Output error last reported to the user, to notice failures of later device switches.
    output_error: Option<String>,
}

impl std::fmt::Debug for Controller {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Controller")
            .field("entries", &self.playlist.len())
            .field("state", &self.state())
            .finish_non_exhaustive()
    }
}

impl Controller {
    /// Creates the controller, restores the saved playlist and pushes the saved volume,
    /// balance and EQ to the backend.
    pub fn new(
        config: Config,
        backend: Box<dyn Backend>,
        tags: Box<dyn TagReader>,
        media: Box<dyn MediaControls>,
        persistence: Persistence,
    ) -> Self {
        let mut this = Self {
            config,
            playlist: Playlist::new(),
            backend,
            tags,
            media,
            persistence,
            analyzer: Analyzer::default(),
            full_vis: None,
            vis_history: Vec::new(),
            vis_idle: 0.0,
            scope: vec![0.0; SCOPE_POINTS],
            marquee: Marquee::new(""),
            playing: None,
            track: None,
            stream_title: None,
            buffering: None,
            message: None,
            consecutive_errors: 0,
            last_published: None,
            generation: None,
            output_error: None,
        };
        this.playlist.set_shuffle(this.config.shuffle);
        this.playlist.set_repeat(this.config.repeat);
        this.backend.set_volume(this.config.volume);
        this.backend.set_balance(this.config.balance);
        this.backend.set_eq(&this.config.equalizer);
        if let Some(path) = this.persistence.playlist_file.clone()
            && path.exists()
        {
            this.load_playlist(&path);
            if let Some(i) = this.config.current_track {
                this.playlist.set_current(i);
            }
        }
        this.check_output();
        this.refresh_marquee();
        this
    }

    /// Reports a newly failed output (at start-up or after a device switch).
    fn check_output(&mut self) {
        let error = self.backend.output_error();
        if error != self.output_error {
            if let Some(err) = &error {
                log::warn!("audio output unavailable: {err}");
                self.show_message("No audio device - playing silently");
            }
            self.output_error = error;
        }
    }

    /// Whether a track is playing, paused, or requested and still starting (a stream
    /// connecting or buffering).
    #[must_use]
    pub fn is_active(&self) -> bool {
        self.state().is_active() || self.generation.is_some()
    }

    // ----------------------------------------------------------------------------------------
    // Read-only state for the UI

    /// The configuration (window toggles, volume, EQ, ...).
    #[must_use]
    pub fn config(&self) -> &Config {
        &self.config
    }

    /// The playlist.
    #[must_use]
    pub fn playlist(&self) -> &Playlist {
        &self.playlist
    }

    /// Mutable playlist access for editing commands (selection, sorting, removal...). The
    /// title display is brought up to date when the returned guard is dropped.
    pub fn playlist_mut(&mut self) -> PlaylistEdit<'_> {
        PlaylistEdit { controller: self }
    }

    /// Transport state.
    #[must_use]
    pub fn state(&self) -> PlaybackState {
        self.backend.state()
    }

    /// Position within the current track.
    #[must_use]
    pub fn position(&self) -> Duration {
        self.backend.position()
    }

    /// The entry that is playing, paused or starting, also after it was removed from the
    /// playlist.
    #[must_use]
    pub fn playing_entry(&self) -> Option<&Entry> {
        let started = self.playing.as_ref()?;
        Some(self.listed(started.id()).unwrap_or(started))
    }

    /// The entry with this id, if it is in the playlist or playing.
    #[must_use]
    pub fn entry(&self, id: EntryId) -> Option<&Entry> {
        self.listed(id)
            .or_else(|| self.playing_entry().filter(|e| e.id() == id))
    }

    fn listed(&self, id: EntryId) -> Option<&Entry> {
        self.playlist.get(self.playlist.index_of(id)?)
    }

    /// Length of the current track, if known.
    #[must_use]
    pub fn duration(&self) -> Option<Duration> {
        self.track
            .as_ref()
            .and_then(|t| t.duration)
            .or_else(|| self.display_entry().and_then(|(_, e)| e.duration))
    }

    /// Whether the current track can be seeked.
    #[must_use]
    pub fn seekable(&self) -> bool {
        self.state().is_active()
            && self.track.as_ref().is_some_and(|t| t.seekable)
            && self.duration().is_some()
    }

    /// Technical info about the playing track.
    #[must_use]
    pub fn track_info(&self) -> Option<&TrackInfo> {
        self.track.as_ref().filter(|_| self.state().is_active())
    }

    /// The four-digit clock.
    #[must_use]
    pub fn clock(&self) -> ClockDisplay {
        ClockDisplay::new(self.position(), self.duration(), self.config.time_mode)
    }

    /// Playback progress in `0.0..=1.0`, if the length is known.
    #[must_use]
    pub fn progress(&self) -> Option<f32> {
        let d = self.duration()?.as_secs_f32();
        (d > 0.0).then(|| (self.position().as_secs_f32() / d).clamp(0.0, 1.0))
    }

    /// The visible title text, `width` characters wide.
    #[must_use]
    pub fn marquee_visible(&self, width: usize) -> String {
        self.marquee.visible(width, self.config.scroll_title)
    }

    /// The full title text (for tooltips and accessibility).
    #[must_use]
    pub fn title_text(&self) -> String {
        self.marquee.text()
    }

    /// Spectrum bar levels and peak markers.
    #[must_use]
    pub fn spectrum(&self) -> (&[f32], &[f32]) {
        (self.analyzer.levels(), self.analyzer.peaks())
    }

    /// Turns the detailed analysis for the full-screen visualizer on or off.
    pub fn set_full_vis(&mut self, on: bool) {
        if !on {
            self.full_vis = None;
        } else if self.full_vis.is_none() {
            self.full_vis = Some(VisAnalysis::new(self.backend.output_rate()));
        }
    }

    /// The detailed analysis, if it is on.
    #[must_use]
    pub fn full_vis(&self) -> Option<&VisAnalysis> {
        self.full_vis.as_ref()
    }

    /// Oscilloscope samples (`-1.0..=1.0`).
    #[must_use]
    pub fn scope(&self) -> &[f32] {
        &self.scope
    }

    /// The name of the output device.
    #[must_use]
    pub fn output_name(&self) -> String {
        self.backend.output_name()
    }

    /// Available output devices.
    #[must_use]
    pub fn output_devices(&self) -> Vec<String> {
        self.backend.output_devices()
    }

    /// All presets: built-in followed by the user's.
    #[must_use]
    pub fn presets(&self) -> Vec<EqPreset> {
        let mut all = builtin_presets();
        all.extend(self.config.eq_presets.iter().cloned());
        all
    }

    // ----------------------------------------------------------------------------------------
    // Periodic update

    /// Processes engine/tag/media events and advances animations by `dt` seconds.
    pub fn update(&mut self, dt: f32) {
        for (generation, event) in self.backend.poll_events() {
            // Events of an earlier track can still be queued after the next one started.
            if Some(generation) == self.generation {
                self.handle_event(event);
            }
        }
        let shown = self.display_entry().map(|(_, e)| e.id());
        for (id, tags) in self.tags.poll() {
            if tags.title.is_some() || tags.artist.is_some() {
                // Tags replace the title saved in the playlist file (which may be a display
                // title such as "Artist - Title") instead of being combined with it.
                self.playlist
                    .set_tags(id, tags.title, tags.artist, tags.duration);
            } else {
                self.playlist.update_metadata(id, None, None, tags.duration);
            }
            // The title display shows this entry.
            if shown == Some(id) && self.stream_title.is_none() {
                self.refresh_marquee();
            }
        }
        for cmd in self.media.poll() {
            self.handle_media(cmd);
        }
        self.check_output();
        self.update_vis(dt);
        if let Some((_, left)) = &mut self.message {
            *left -= dt;
            if *left <= 0.0 {
                self.message = None;
                self.refresh_marquee();
            }
        }
        self.marquee.tick(dt);
        self.publish_media_state();
    }

    fn update_vis(&mut self, dt: f32) {
        let had = self.vis_history.len();
        self.backend.drain_vis(&mut self.vis_history);
        if self.vis_history.len() > had {
            self.vis_idle = 0.0;
        } else {
            self.vis_idle += dt;
        }
        let full = self
            .full_vis
            .as_ref()
            .map_or(0, VisAnalysis::samples_needed);
        let keep = self.analyzer.fft_size().max(SCOPE_POINTS * 4).max(full);
        let extra = self.vis_history.len().saturating_sub(keep);
        self.vis_history.drain(..extra);
        // Sound cards take audio in blocks, often less than once per frame. In between, the
        // last samples are still what is being heard: keep showing them.
        let playing = self.state() == PlaybackState::Playing;
        if playing && self.vis_idle < VIS_HOLD_SECS && !self.vis_history.is_empty() {
            // The visualiser tap runs after resampling, at the device rate.
            self.analyzer.set_sample_rate(self.backend.output_rate());
            self.analyzer.update(&self.vis_history, dt);
            if let Some(full) = &mut self.full_vis {
                full.update(&self.vis_history, self.backend.output_rate(), dt);
            }
            let tail = self.vis_history.len().saturating_sub(SCOPE_POINTS * 4);
            self.scope = oscilloscope(&self.vis_history[tail..], SCOPE_POINTS);
        } else {
            self.vis_history.clear();
            self.analyzer.decay(dt);
            if let Some(full) = &mut self.full_vis {
                full.decay(dt);
            }
            for s in &mut self.scope {
                *s *= 0.8;
            }
        }
    }

    fn handle_event(&mut self, event: PlayerEvent) {
        match event {
            PlayerEvent::Started(info) => {
                self.name_station(&info);
                self.track = Some(info);
                self.stream_title = None;
                self.buffering = None;
                self.consecutive_errors = 0;
                self.analyzer.reset();
                self.vis_history.clear();
                // Also when the same track starts over: its position went back to the start.
                self.last_published = None;
                self.refresh_marquee();
                self.apply_auto_preset();
            }
            PlayerEvent::FormatChanged(info) => {
                self.track = Some(info);
                self.refresh_marquee();
            }
            PlayerEvent::Buffering(pct) => {
                self.buffering = (pct < 100).then_some(pct);
                self.refresh_marquee();
            }
            // Not the entry's title: that names the station, and is saved with the playlist.
            PlayerEvent::StreamTitle(title) => {
                self.stream_title = Some(title);
                self.refresh_marquee();
            }
            PlayerEvent::Finished => {
                self.end_track();
                if self.playlist.next_track().is_some() {
                    self.play_current();
                } else {
                    self.refresh_marquee();
                }
            }
            PlayerEvent::Error(msg) => {
                self.end_track();
                self.consecutive_errors += 1;
                log::warn!("playback error: {msg}");
                self.show_message(&format!("Error: {msg}"));
                // Skip unplayable entries, but give up once every entry has failed.
                if self.consecutive_errors < self.playlist.len()
                    && self.playlist.next_track().is_some()
                {
                    self.play_current();
                }
            }
        }
    }

    /// Titles a stream entry that has only its URL with the name the station gives itself.
    fn name_station(&mut self, info: &TrackInfo) {
        let Some(name) = info.title.as_deref().and_then(single_line) else {
            return;
        };
        if let Some(entry) = self.playing_entry()
            && entry.location.is_url()
            // A saved playlist gives an untitled entry its URL as the title.
            && entry.display_title() == entry.location.display_name()
        {
            let id = entry.id();
            self.playlist.update_metadata(id, Some(name), None, None);
        }
    }

    /// Forgets the track that just stopped, ended or failed: its length, stream title and
    /// buffering state must not label the next entry shown.
    fn end_track(&mut self) {
        self.playing = None;
        self.generation = None;
        self.buffering = None;
        self.track = None;
        self.stream_title = None;
    }

    fn handle_media(&mut self, cmd: MediaCommand) {
        match cmd {
            // Unlike the Play button, a media "Play" never restarts what is already playing.
            MediaCommand::Play => match self.state() {
                PlaybackState::Playing => {}
                PlaybackState::Paused => self.backend.resume(),
                PlaybackState::Stopped if self.generation.is_some() => {}
                PlaybackState::Stopped => self.play(),
            },
            MediaCommand::Pause => {
                if self.state() == PlaybackState::Playing {
                    self.pause();
                }
            }
            MediaCommand::Toggle => match self.state() {
                PlaybackState::Playing => self.pause(),
                PlaybackState::Paused => self.backend.resume(),
                // A stream that is still connecting cannot pause: stop it instead.
                PlaybackState::Stopped if self.generation.is_some() => self.stop(),
                PlaybackState::Stopped => self.play(),
            },
            MediaCommand::Stop => self.stop(),
            MediaCommand::Next => self.next(),
            MediaCommand::Previous => self.previous(),
        }
    }

    fn publish_media_state(&mut self) {
        let shown = self.display_entry().map(|(_, e)| e);
        // Without the artist, which is told separately.
        let title = match (&self.stream_title, shown.and_then(|e| e.title.as_ref())) {
            (Some(title), _) | (None, Some(title)) => title.clone(),
            (None, None) => self.current_title(),
        };
        let now: Published = (
            self.state(),
            title,
            shown.and_then(|e| e.artist.clone()),
            self.duration(),
        );
        if self.last_published.as_ref() != Some(&now) {
            let (state, title, artist, duration) = &now;
            self.media.set_metadata(title, artist.as_deref(), *duration);
            self.media.set_playback(*state, self.position());
            self.last_published = Some(now);
        }
    }

    /// Shows a transient message in the title display.
    pub fn show_message(&mut self, text: &str) {
        self.message = Some((text.to_owned(), MESSAGE_SECS));
        self.refresh_marquee();
    }

    /// The entry the title display describes, with its place in the playlist: what is playing
    /// (which may have been removed from the playlist), or else what Play would start.
    fn display_entry(&self) -> Option<(Option<usize>, &Entry)> {
        if let Some(e) = self.playing_entry() {
            return Some((self.playlist.index_of(e.id()), e));
        }
        let i = self.playlist.play_target()?;
        self.playlist.get(i).map(|e| (Some(i), e))
    }

    /// Id of the entry the title display describes.
    #[must_use]
    pub fn displayed_id(&self) -> Option<EntryId> {
        self.display_entry().map(|(_, e)| e.id())
    }

    fn current_title(&self) -> String {
        match (&self.stream_title, self.display_entry()) {
            (Some(title), _) => title.clone(),
            (None, Some((_, e))) => e.display_title(),
            (None, None) => String::new(),
        }
    }

    fn refresh_marquee(&mut self) {
        let text = if let Some((msg, _)) = &self.message {
            msg.clone()
        } else if let Some(pct) = self.buffering {
            format!("Buffering... {pct}%")
        } else if let Some((index, _)) = self.display_entry() {
            // The length is the whole stream's, if anything's: not the song's.
            let duration = self.duration().filter(|_| self.stream_title.is_none());
            marquee_text(index.map(|i| i + 1), &self.current_title(), duration)
        } else {
            "eleven - it goes to eleven".to_owned()
        };
        self.marquee.set_text(&text);
    }

    // ----------------------------------------------------------------------------------------
    // Transport

    fn play_current(&mut self) {
        let Some(entry) = self.playlist.current() else {
            return;
        };
        let location = entry.location.clone();
        self.playing = Some(entry.clone());
        self.track = None;
        self.stream_title = None;
        self.buffering = location.is_url().then_some(0);
        self.generation = Some(self.backend.play(&location));
        self.refresh_marquee();
    }

    /// XMMS "Play": resume if paused, restart the current track if playing, otherwise start the
    /// current (or first) track.
    pub fn play(&mut self) {
        match self.state() {
            PlaybackState::Paused => self.backend.resume(),
            _ => {
                if self.playlist.start().is_some() {
                    self.consecutive_errors = 0;
                    self.play_current();
                }
            }
        }
    }

    /// Plays the entry at `index` (double-click in the playlist).
    pub fn play_index(&mut self, index: usize) {
        if self.playlist.set_current(index).is_some() {
            self.consecutive_errors = 0;
            self.play_current();
        }
    }

    /// Toggles pause while a track is loaded.
    pub fn pause(&mut self) {
        match self.state() {
            PlaybackState::Playing => self.backend.pause(),
            PlaybackState::Paused => self.backend.resume(),
            PlaybackState::Stopped => {}
        }
    }

    /// Stops playback.
    pub fn stop(&mut self) {
        self.backend.stop();
        self.end_track();
        self.refresh_marquee();
    }

    /// Next track; starts it if something is playing (or starting).
    pub fn next(&mut self) {
        let active = self.is_active();
        if self.playlist.next_track().is_some() {
            if active {
                self.play_current();
            } else {
                self.refresh_marquee();
            }
        }
    }

    /// Previous track; starts it if something is playing (or starting).
    pub fn previous(&mut self) {
        let active = self.is_active();
        if self.playlist.prev_track().is_some() {
            if active {
                self.play_current();
            } else {
                self.refresh_marquee();
            }
        }
    }

    /// Seeks to a fraction (`0.0..=1.0`) of the track.
    pub fn seek_fraction(&mut self, fraction: f32) {
        if let Some(d) = self.duration().filter(|_| self.seekable()) {
            self.seek_to(d.mul_f32(fraction.clamp(0.0, 1.0)));
        }
    }

    fn seek_to(&mut self, target: Duration) {
        self.backend.seek(target);
        // OS media widgets extrapolate from the last published position: tell them.
        self.media.set_playback(self.state(), target);
    }

    /// Seeks forwards (`forward = true`) or backwards by `step`.
    pub fn seek_relative(&mut self, step: Duration, forward: bool) {
        if !self.seekable() {
            return;
        }
        let pos = self.position();
        let target = if forward {
            pos + step
        } else {
            pos.saturating_sub(step)
        };
        let target = self.duration().map_or(target, |d| target.min(d));
        self.seek_to(target);
    }

    // ----------------------------------------------------------------------------------------
    // Volume, balance, toggles

    /// Sets the volume (`0.0..=1.0`).
    pub fn set_volume(&mut self, volume: f32) {
        self.config.volume = volume.clamp(0.0, 1.0);
        self.backend.set_volume(self.config.volume);
    }

    /// Nudges the volume by `delta`.
    pub fn adjust_volume(&mut self, delta: f32) {
        self.set_volume(self.config.volume + delta);
    }

    /// Sets the balance (`-1.0..=1.0`); values near the centre snap to it, as in XMMS.
    pub fn set_balance(&mut self, balance: f32) {
        let b = balance.clamp(-1.0, 1.0);
        self.config.balance = if b.abs() < 0.08 { 0.0 } else { b };
        self.backend.set_balance(self.config.balance);
    }

    /// Toggles shuffle.
    pub fn toggle_shuffle(&mut self) {
        self.config.shuffle = !self.config.shuffle;
        self.playlist.set_shuffle(self.config.shuffle);
    }

    /// Toggles repeat.
    pub fn toggle_repeat(&mut self) {
        self.config.repeat = !self.config.repeat;
        self.playlist.set_repeat(self.config.repeat);
    }

    /// Switches between elapsed and remaining time.
    pub fn toggle_time_mode(&mut self) {
        self.config.time_mode = self.config.time_mode.toggled();
    }

    /// Cycles spectrum → oscilloscope → off.
    pub fn cycle_vis_mode(&mut self) {
        self.config.vis_mode = self.config.vis_mode.cycled();
    }

    /// Sets the visualiser mode.
    pub fn set_vis_mode(&mut self, mode: VisMode) {
        self.config.vis_mode = mode;
    }

    /// Mutable access to window/display options (EQ/PL visibility, double size, ...).
    pub fn config_mut(&mut self) -> &mut Config {
        &mut self.config
    }

    /// Switches the output device.
    pub fn set_output_device(&mut self, name: Option<String>) {
        self.config.output_device.clone_from(&name);
        self.backend.set_output_device(name);
    }

    // ----------------------------------------------------------------------------------------
    // Equaliser

    fn push_eq(&mut self) {
        self.config.equalizer = self.config.equalizer.sanitized();
        self.backend.set_eq(&self.config.equalizer);
    }

    /// Turns the equaliser on or off.
    pub fn set_eq_enabled(&mut self, on: bool) {
        self.config.equalizer.enabled = on;
        self.push_eq();
    }

    /// Sets one band's gain in dB.
    pub fn set_eq_band(&mut self, band: usize, db: f32) {
        if band < BANDS {
            self.config.equalizer.bands_db[band] = db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB);
            self.push_eq();
        }
    }

    /// Sets the preamp gain in dB.
    pub fn set_preamp(&mut self, db: f32) {
        self.config.equalizer.preamp_db = db.clamp(-MAX_GAIN_DB, MAX_GAIN_DB);
        self.push_eq();
    }

    /// Loads a preset's gains.
    pub fn apply_preset(&mut self, preset: &EqPreset) {
        self.config.equalizer.apply_preset(preset);
        self.push_eq();
        self.show_message(&format!("EQ preset: {}", preset.name));
    }

    /// Saves the current gains as a user preset.
    pub fn save_preset(&mut self, name: &str) {
        let name = name.trim();
        if !name.is_empty() {
            self.config
                .save_preset(EqPreset::from_settings(name, &self.config.equalizer));
        }
    }

    /// Deletes a user preset.
    pub fn delete_preset(&mut self, name: &str) -> bool {
        self.config.delete_preset(name)
    }

    /// Turns the EQ "AUTO" mode (per-track presets) on or off.
    pub fn set_eq_auto(&mut self, on: bool) {
        self.config.eq_auto = on;
        if on {
            self.apply_auto_preset();
        }
    }

    /// The preset name used by AUTO for the current track: its file name (or URL).
    #[must_use]
    pub fn auto_preset_name(&self) -> Option<String> {
        self.playing_entry()
            .or_else(|| self.playlist.current())
            .map(|e| e.location.display_name())
    }

    /// Saves the current gains as the AUTO preset for the current track; returns its name.
    pub fn save_auto_preset(&mut self) -> Option<String> {
        let name = self.auto_preset_name()?;
        self.save_preset(&name);
        self.show_message(&format!("Auto-preset saved: {name}"));
        Some(name)
    }

    /// With AUTO on, loads the preset saved for the current track, if there is one.
    fn apply_auto_preset(&mut self) {
        if !self.config.eq_auto {
            return;
        }
        let Some(name) = self.auto_preset_name() else {
            return;
        };
        if let Some(preset) = self
            .config
            .eq_presets
            .iter()
            .find(|p| p.name == name)
            .cloned()
        {
            self.apply_preset(&preset);
        }
    }

    /// Resets all bands and the preamp to 0 dB.
    pub fn reset_eq(&mut self) {
        self.config.equalizer.preamp_db = 0.0;
        self.config.equalizer.bands_db = [0.0; BANDS];
        self.push_eq();
    }

    // ----------------------------------------------------------------------------------------
    // Playlist contents

    /// Adds command-line arguments (files, folders, playlists, stream URLs and the `file://`
    /// URIs desktop launchers pass for `%U`) and plays the first entry added.
    pub fn open_args<S: AsRef<OsStr>>(&mut self, args: &[S]) {
        let before = self.playlist.len();
        for arg in args {
            let arg = arg.as_ref();
            // Only a file name can be anything but UTF-8.
            let url = arg.to_str().unwrap_or_default();
            let lower = url.to_ascii_lowercase();
            if lower.starts_with("http://") || lower.starts_with("https://") {
                self.add_location(url);
            } else if lower.starts_with("file://") {
                if let Location::File(path) = Location::parse(url, None) {
                    self.add_paths(&[path]);
                }
            } else {
                // Taken verbatim: a file name may start or end with spaces.
                self.add_paths(&[PathBuf::from(arg)]);
            }
        }
        if self.playlist.len() > before {
            self.play_index(before);
        }
    }

    /// Adds files, folders (recursively) and playlist files. Returns the number of entries
    /// added. Tags are requested for new local files.
    pub fn add_paths(&mut self, paths: &[PathBuf]) -> usize {
        self.add(paths).0
    }

    /// Like [`Controller::add_paths`], and says in the title display how many `things` were
    /// added, or what went wrong.
    pub fn add_paths_and_report(&mut self, paths: &[PathBuf], things: &str) {
        if let (n, true) = self.add(paths) {
            self.show_message(&format!("Added {n} {things}"));
        }
    }

    /// Returns the number of entries added and whether every path could be read. A failure is
    /// shown in the title display.
    fn add(&mut self, paths: &[PathBuf]) -> (usize, bool) {
        let paths = self.chosen(paths);
        let (items, error) = read_items(&paths);
        let added = self.append(items);
        if let Some(e) = &error {
            self.show_message(e);
        }
        (added, error.is_none())
    }

    /// Replaces the playlist with the entries of `paths`. If there are none (a playlist file
    /// that can't be read, say) the old playlist stays.
    pub fn replace_playlist(&mut self, paths: &[PathBuf]) {
        let paths = self.chosen(paths);
        let (items, error) = read_items(&paths);
        if items.is_empty() {
            self.show_message(error.as_deref().unwrap_or("Nothing to load in there"));
            return;
        }
        self.playlist.clear();
        self.append(items);
        if let Some(e) = &error {
            self.show_message(e);
        }
    }

    /// Makes chosen paths absolute and remembers their folder for the next file dialog.
    fn chosen(&mut self, paths: &[PathBuf]) -> Vec<PathBuf> {
        let paths: Vec<PathBuf> = paths.iter().map(|p| absolute(p)).collect();
        let folder = paths.first().and_then(|p| {
            if p.is_dir() {
                Some(p.as_path())
            } else {
                p.parent()
            }
        });
        if let Some(folder) = folder {
            self.config.last_directory = Some(folder.to_owned());
        }
        paths
    }

    /// Appends entries, requesting tags for local files; returns how many.
    fn append(&mut self, items: Vec<PlaylistItem>) -> usize {
        let n = items.len();
        for item in items {
            let id = self
                .playlist
                .push_with(item.location.clone(), item.title, item.duration);
            if let Location::File(p) = &item.location {
                self.tags.request(id, p);
            }
        }
        self.refresh_marquee();
        n
    }

    /// Adds a stream URL (or a path typed by hand).
    pub fn add_location(&mut self, text: &str) -> bool {
        let text = text.trim();
        if text.is_empty() {
            return false;
        }
        let location = match Location::parse(text, None) {
            Location::File(path) => Location::File(absolute(&path)),
            url @ Location::Url(_) => url,
        };
        let id = self.playlist.push(location.clone());
        if let Location::File(p) = &location {
            self.tags.request(id, p);
        }
        self.refresh_marquee();
        true
    }

    /// Appends a playlist file's entries; returns how many were added.
    pub fn load_playlist(&mut self, path: &Path) -> usize {
        match playlist_io::load(path) {
            Ok(items) => self.append(items),
            Err(e) => {
                self.show_message(&format!("Cannot load playlist: {e}"));
                0
            }
        }
    }

    fn playlist_items(&self) -> Vec<PlaylistItem> {
        self.playlist
            .entries()
            .iter()
            .map(|e: &Entry| PlaylistItem {
                location: e.location.clone(),
                title: Some(e.display_title()),
                duration: e.duration,
            })
            .collect()
    }

    /// Writes the playlist to `path` (format chosen by extension).
    ///
    /// # Errors
    /// Returns a description of the failure.
    pub fn save_playlist(&mut self, path: &Path) -> Result<(), String> {
        playlist_io::save(path, &self.playlist_items()).map_err(|e| e.to_string())
    }

    /// Saves the playlist where the user chose to, and says in the title display how it went.
    ///
    /// A name without a playlist extension gets `.m3u`: loading goes by the extension.
    pub fn save_playlist_as(&mut self, path: &Path) {
        let mut path = path.to_owned();
        if !playlist_io::is_playlist_path(&path) {
            path.as_mut_os_string().push(".m3u");
            // The dialog asked about replacing the name as typed, not this one.
            if path.exists() {
                let name = path.file_name().unwrap_or_default().to_string_lossy();
                self.show_message(&format!("Not saved: {name} already exists"));
                return;
            }
        }
        let msg = match self.save_playlist(&path) {
            Ok(()) => "Playlist saved".to_owned(),
            Err(e) => format!("Cannot save playlist: {e}"),
        };
        self.show_message(&msg);
    }

    /// Sorts the playlist.
    pub fn sort(&mut self, key: SortKey) {
        self.playlist.sort_by(key);
        self.refresh_marquee();
    }

    /// Plays the first search result (jump-to-file).
    pub fn jump_to(&mut self, index: usize) {
        self.playlist.select(index, SelectMode::Single);
        self.play_index(index);
    }

    /// Removes the selected entries.
    pub fn remove_selected(&mut self) {
        self.playlist.remove_selected();
        self.refresh_marquee();
    }

    // ----------------------------------------------------------------------------------------
    // Persistence

    /// Saves the config and the playlist (if persistence is configured).
    ///
    /// # Errors
    /// Returns a description of the first failure.
    pub fn save_state(&mut self) -> Result<(), String> {
        self.config.current_track = self.playlist.current_index();
        if let Some(path) = self.persistence.playlist_file.clone() {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
            }
            self.save_playlist(&path)?;
        }
        if let Some(path) = &self.persistence.config_file {
            self.config.save(path).map_err(|e| e.to_string())?;
        }
        Ok(())
    }
}

/// Recursively collects audio files under `dir`, sorted by name, skipping hidden entries.
///
/// Symlinked folders are followed, but each real folder is scanned once, so links back to an
/// ancestor (`all -> .`) neither duplicate tracks nor recurse forever.
fn collect_audio_files(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    out: &mut Vec<PathBuf>,
) {
    if depth > MAX_DEPTH {
        return;
    }
    let real = std::fs::canonicalize(dir).unwrap_or_else(|_| dir.to_owned());
    if !visited.insert(real) {
        return;
    }
    let Ok(read) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = read
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| {
            !p.file_name()
                .is_some_and(|n| n.to_string_lossy().starts_with('.'))
        })
        .collect();
    entries.sort_by_key(|p| p.file_name().map(|n| n.to_string_lossy().to_lowercase()));
    for path in entries {
        if path.is_dir() {
            collect_audio_files(&path, depth + 1, visited, out);
        } else if is_audio_path(&path) {
            out.push(path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::backend::fake::{
        Call, FakeBackend, FakeMediaControls, FakeMediaState, FakeState, FakeTags,
    };
    use eleven_core::TimeMode;
    use std::sync::{Arc, Mutex};

    struct Rig {
        c: Controller,
        backend: Arc<Mutex<FakeState>>,
        media: Arc<Mutex<FakeMediaState>>,
    }

    fn rig_with(config: Config, persistence: Persistence) -> Rig {
        let (backend, state) = FakeBackend::new();
        let media = FakeMediaControls::default();
        let media_state = Arc::clone(&media.state);
        let c = Controller::new(
            config,
            Box::new(backend),
            Box::new(FakeTags::default()),
            Box::new(media),
            persistence,
        );
        Rig {
            c,
            backend: state,
            media: media_state,
        }
    }

    fn rig() -> Rig {
        rig_with(Config::default(), Persistence::default())
    }

    fn with_tracks(n: usize) -> Rig {
        let mut r = rig();
        for i in 0..n {
            r.c.add_location(&format!("/music/{i:02}.mp3"));
        }
        r.c.update(0.0);
        r
    }

    fn file(i: usize) -> Location {
        Location::File(PathBuf::from(format!("/music/{i:02}.mp3")))
    }

    fn push_event(r: &Rig, e: PlayerEvent) {
        r.backend.lock().unwrap().events.push(e);
    }

    fn info(seekable: bool, secs: Option<u64>) -> TrackInfo {
        TrackInfo {
            title: None,
            sample_rate: 44_100,
            channels: 2,
            bitrate_kbps: Some(128),
            duration: secs.map(Duration::from_secs),
            seekable,
            codec: "mp3".into(),
        }
    }

    #[test]
    fn startup_pushes_settings_to_backend() {
        let config = Config {
            volume: 0.3,
            balance: 0.5,
            shuffle: true,
            repeat: true,
            ..Config::default()
        };
        let r = rig_with(config, Persistence::default());
        let calls = r.backend.lock().unwrap().calls.clone();
        assert!(calls.contains(&Call::Volume(0.3)));
        assert!(calls.contains(&Call::Balance(0.5)));
        assert!(calls.iter().any(|c| matches!(c, Call::Eq(_))));
        assert!(r.c.playlist().shuffle() && r.c.playlist().repeat());
        assert_eq!(r.c.title_text(), "eleven - it goes to eleven");
        assert!(format!("{:?}", r.c).contains("Controller"));
    }

    #[test]
    fn play_starts_first_track_and_tags_fill_titles() {
        let mut r = with_tracks(3);
        assert_eq!(
            r.c.playlist().get(0).unwrap().display_title(),
            "Fake Artist - Title of 00"
        );
        r.c.play();
        assert_eq!(r.backend.lock().unwrap().plays(), [file(0)]);
        assert_eq!(r.c.state(), PlaybackState::Playing);
        assert!(
            r.c.title_text()
                .starts_with("1. Fake Artist - Title of 00 (1:00)")
        );
    }

    #[test]
    fn play_on_empty_playlist_does_nothing() {
        let mut r = rig();
        r.c.play();
        r.c.next();
        r.c.previous();
        assert!(r.backend.lock().unwrap().plays().is_empty());
    }

    #[test]
    fn xmms_play_pause_semantics() {
        let mut r = with_tracks(2);
        r.c.play();
        r.c.pause();
        assert_eq!(r.c.state(), PlaybackState::Paused);
        r.c.play(); // resumes
        assert_eq!(r.c.state(), PlaybackState::Playing);
        r.c.pause();
        r.c.pause(); // toggles back
        assert_eq!(r.c.state(), PlaybackState::Playing);
        r.c.play(); // restarts the current track
        assert_eq!(r.backend.lock().unwrap().plays(), [file(0), file(0)]);
        r.c.stop();
        assert_eq!(r.c.state(), PlaybackState::Stopped);
        r.c.pause();
        assert_eq!(
            r.c.state(),
            PlaybackState::Stopped,
            "pause does nothing when stopped"
        );
    }

    #[test]
    fn finished_advances_and_stops_at_end() {
        let mut r = with_tracks(2);
        r.c.play();
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.016);
        assert_eq!(r.backend.lock().unwrap().plays(), [file(0), file(1)]);
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.016);
        assert_eq!(
            r.backend.lock().unwrap().plays().len(),
            2,
            "no repeat: stop at the end"
        );
        assert!(!r.c.is_active());
        // A duplicate (stale) Finished for the ended track does nothing.
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.016);
        assert_eq!(r.backend.lock().unwrap().plays().len(), 2);
        r.c.toggle_repeat();
        r.c.play_index(1);
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.016);
        assert_eq!(r.backend.lock().unwrap().plays().last(), Some(&file(0)));
    }

    #[test]
    fn errors_skip_tracks_but_give_up_eventually() {
        let mut r = with_tracks(3);
        r.c.toggle_repeat();
        r.c.play();
        let error = |r: &mut Rig| {
            push_event(r, PlayerEvent::Error("bad".into()));
            r.c.update(0.016);
        };
        error(&mut r);
        error(&mut r);
        assert_eq!(
            r.backend.lock().unwrap().plays(),
            [file(0), file(1), file(2)]
        );
        // A successful start resets the counter...
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        r.c.update(0.016);
        for _ in 0..10 {
            error(&mut r);
        }
        // ...then three failures in a row (one per entry) make it stop trying.
        assert_eq!(r.backend.lock().unwrap().plays().len(), 5);
        assert!(r.c.title_text().contains("Error: bad"));
        // The engine is stopped after an error; nothing is pending any more.
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        assert!(!r.c.is_active());
    }

    #[test]
    fn events_of_a_previous_track_are_ignored() {
        let mut r = with_tracks(3);
        r.c.add_location("http://radio.example/live");
        r.c.play_index(3);
        let radio = r.backend.lock().unwrap().generation;
        push_event(&r, PlayerEvent::Started(info(false, None)));
        r.c.update(0.016);
        r.c.play_index(0);
        // The radio announced a new song (and ended) just before the switch was processed.
        r.backend.lock().unwrap().tagged_events = vec![
            (radio, PlayerEvent::StreamTitle("Some Song".into())),
            (radio, PlayerEvent::Buffering(30)),
            (radio, PlayerEvent::Finished),
            (radio, PlayerEvent::Error("connection reset".into())),
        ];
        r.c.update(0.016);
        assert_eq!(
            r.backend.lock().unwrap().plays(),
            [Location::Url("http://radio.example/live".into()), file(0)]
        );
        assert_eq!(r.c.playlist().current_index(), Some(0));
        assert_eq!(
            r.c.playlist().get(0).unwrap().title.as_deref(),
            Some("Title of 00"),
            "the new track is not renamed after the radio song"
        );
        assert!(!r.c.title_text().contains("Some Song"));
        assert!(!r.c.title_text().contains("Buffering"));
        assert!(!r.c.title_text().contains("Error"));
    }

    #[test]
    fn next_while_a_stream_is_still_buffering_plays_the_next_entry() {
        let mut r = rig();
        r.c.add_location("http://radio.example/a");
        r.c.add_location("http://radio.example/b");
        r.c.play();
        // The engine reports Stopped while it connects and buffers.
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        assert!(r.c.is_active());
        r.c.next();
        assert_eq!(
            r.backend.lock().unwrap().plays(),
            [
                Location::Url("http://radio.example/a".into()),
                Location::Url("http://radio.example/b".into())
            ]
        );
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        r.c.previous();
        assert_eq!(r.backend.lock().unwrap().plays().len(), 3);
        r.c.stop();
        assert!(!r.c.is_active());
        r.c.next();
        assert_eq!(
            r.backend.lock().unwrap().plays().len(),
            3,
            "stopped: select only"
        );
    }

    #[test]
    fn a_failed_stream_does_not_stay_buffering() {
        let mut r = rig();
        r.c.add_location("http://radio.example/down");
        r.c.play();
        assert_eq!(r.c.title_text(), "Buffering... 0%");
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        push_event(&r, PlayerEvent::Error("network error".into()));
        r.c.update(0.016);
        assert!(r.c.title_text().contains("Error"));
        r.c.update(MESSAGE_SECS + 0.1);
        assert!(
            !r.c.title_text().contains("Buffering"),
            "{}",
            r.c.title_text()
        );
    }

    #[test]
    fn format_changes_update_the_track_info() {
        let mut r = with_tracks(1);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(false, None)));
        r.c.update(0.0);
        let mut changed = info(false, None);
        changed.sample_rate = 22_050;
        changed.channels = 1;
        push_event(&r, PlayerEvent::FormatChanged(changed));
        r.c.update(0.0);
        let track = r.c.track_info().unwrap();
        assert_eq!((track.sample_rate, track.channels), (22_050, 1));
    }

    #[test]
    fn a_failed_device_switch_is_reported() {
        let mut r = with_tracks(1);
        r.c.update(MESSAGE_SECS + 0.1);
        r.c.set_output_device(Some("hw:CARD=PCH,DEV=0".into()));
        r.c.update(0.016);
        assert!(!r.c.title_text().contains("No audio device"));
        // The engine switches asynchronously; the failure shows up a little later.
        r.backend.lock().unwrap().output_error = Some("device busy".into());
        r.c.update(0.016);
        assert!(
            r.c.title_text().contains("No audio device"),
            "{}",
            r.c.title_text()
        );
        // Reported once, not every frame.
        r.c.update(MESSAGE_SECS + 0.1);
        r.c.update(0.016);
        assert!(!r.c.title_text().contains("No audio device"));
    }

    #[test]
    fn next_and_previous_respect_transport_state() {
        let mut r = with_tracks(3);
        r.c.next(); // stopped: select only
        assert_eq!(r.c.playlist().current_index(), Some(0));
        assert!(r.backend.lock().unwrap().plays().is_empty());
        r.c.next();
        r.c.play();
        r.c.next();
        r.c.previous();
        assert_eq!(
            r.backend.lock().unwrap().plays(),
            [file(1), file(2), file(1)]
        );
        r.c.play_index(0);
        assert_eq!(r.backend.lock().unwrap().plays().last(), Some(&file(0)));
        r.c.play_index(99);
        assert_eq!(r.backend.lock().unwrap().plays().len(), 4);
        r.c.stop();
        r.c.previous();
        assert_eq!(
            r.c.playlist().current_index(),
            Some(0),
            "already at the start"
        );
    }

    #[test]
    fn seeking_requires_a_seekable_track() {
        let mut r = with_tracks(1);
        r.c.seek_fraction(0.5);
        assert!(
            !r.backend
                .lock()
                .unwrap()
                .calls
                .iter()
                .any(|c| matches!(c, Call::Seek(_)))
        );
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(100))));
        r.c.update(0.0);
        assert!(r.c.seekable());
        r.c.seek_fraction(0.5);
        r.c.seek_relative(SEEK_STEP, true);
        r.c.seek_relative(Duration::from_secs(500), true);
        r.c.seek_relative(Duration::from_secs(500), false);
        let seeks: Vec<Call> = r
            .backend
            .lock()
            .unwrap()
            .calls
            .iter()
            .filter(|c| matches!(c, Call::Seek(_)))
            .cloned()
            .collect();
        assert_eq!(
            seeks,
            [
                Call::Seek(Duration::from_secs(50)),
                Call::Seek(Duration::from_secs(55)),
                Call::Seek(Duration::from_secs(100)),
                Call::Seek(Duration::ZERO),
            ]
        );
        assert!((r.c.progress().unwrap() - 0.0).abs() < f32::EPSILON);
        // Streams are not seekable.
        push_event(&r, PlayerEvent::Started(info(false, None)));
        r.c.update(0.0);
        assert!(!r.c.seekable());
    }

    #[test]
    fn clock_and_progress() {
        let mut r = with_tracks(1);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(200))));
        r.c.update(0.0);
        r.backend.lock().unwrap().position = Duration::from_secs(83);
        assert_eq!(r.c.clock().digits, [0, 1, 2, 3]);
        r.c.toggle_time_mode();
        assert_eq!(r.c.config().time_mode, TimeMode::Remaining);
        assert_eq!(r.c.clock().digits, [0, 1, 5, 7]);
        assert!(r.c.clock().negative);
        assert!((r.c.progress().unwrap() - 0.415).abs() < 0.001);
        assert_eq!(r.c.track_info().unwrap().bitrate_kbps, Some(128));
    }

    #[test]
    fn volume_balance_and_toggles() {
        let mut r = rig();
        r.c.set_volume(2.0);
        assert!((r.c.config().volume - 1.0).abs() < f32::EPSILON);
        r.c.adjust_volume(-0.25);
        assert!((r.c.config().volume - 0.75).abs() < f32::EPSILON);
        r.c.set_balance(0.05);
        assert!(r.c.config().balance.abs() < f32::EPSILON, "snaps to centre");
        r.c.set_balance(-0.6);
        assert!((r.c.config().balance + 0.6).abs() < f32::EPSILON);
        let calls = r.backend.lock().unwrap().calls.clone();
        assert!(calls.contains(&Call::Volume(0.75)));
        assert!(calls.contains(&Call::Balance(-0.6)));
        r.c.toggle_shuffle();
        assert!(r.c.config().shuffle && r.c.playlist().shuffle());
        r.c.cycle_vis_mode();
        assert_eq!(r.c.config().vis_mode, VisMode::Oscilloscope);
        r.c.set_vis_mode(VisMode::Off);
        assert_eq!(r.c.config().vis_mode, VisMode::Off);
        r.c.config_mut().double_size = true;
        assert!(r.c.config().double_size);
        r.c.set_output_device(Some("Other output".into()));
        assert_eq!(r.c.config().output_device.as_deref(), Some("Other output"));
        assert_eq!(r.c.output_name(), "Fake output");
        assert_eq!(r.c.output_devices().len(), 2);
    }

    #[test]
    fn equalizer_changes_reach_the_backend() {
        let mut r = rig();
        r.c.set_eq_enabled(true);
        r.c.set_eq_band(3, 20.0);
        r.c.set_eq_band(99, 1.0);
        r.c.set_preamp(-30.0);
        let eq = &r.c.config().equalizer;
        assert!(eq.enabled);
        assert!((eq.bands_db[3] - 12.0).abs() < f32::EPSILON);
        assert!((eq.preamp_db + 12.0).abs() < f32::EPSILON);
        let last_eq = r
            .backend
            .lock()
            .unwrap()
            .calls
            .iter()
            .rev()
            .find_map(|c| match c {
                Call::Eq(e) => Some(e.clone()),
                _ => None,
            });
        assert_eq!(last_eq.as_ref(), Some(&r.c.config().equalizer));
        let rock =
            r.c.presets()
                .into_iter()
                .find(|p| p.name == "Rock")
                .unwrap();
        r.c.apply_preset(&rock);
        assert_eq!(r.c.config().equalizer.bands_db, rock.bands_db);
        assert!(r.c.title_text().contains("EQ preset: Rock"));
        r.c.save_preset("  Mine ");
        r.c.save_preset("   ");
        assert!(r.c.presets().iter().any(|p| p.name == "Mine"));
        assert!(r.c.delete_preset("Mine"));
        r.c.reset_eq();
        assert_eq!(r.c.config().equalizer.bands_db, [0.0; BANDS]);
    }

    #[test]
    fn auto_presets_follow_the_track() {
        let mut r = with_tracks(2);
        assert_eq!(r.c.save_auto_preset(), None, "no current track yet");
        r.c.play(); // track 00
        r.c.set_eq_band(0, 9.0);
        assert_eq!(r.c.save_auto_preset().as_deref(), Some("00"));
        assert!(r.c.title_text().contains("Auto-preset saved: 00"));
        r.c.reset_eq();
        // AUTO off: starting the track again leaves the EQ alone.
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        r.c.update(0.0);
        assert!(r.c.config().equalizer.bands_db[0].abs() < f32::EPSILON);
        // Turning AUTO on applies the current track's preset immediately...
        r.c.set_eq_auto(true);
        assert!((r.c.config().equalizer.bands_db[0] - 9.0).abs() < f32::EPSILON);
        // ...and again whenever that track starts; tracks without a preset keep the EQ.
        r.c.reset_eq();
        r.c.next(); // track 01 has no preset
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        r.c.update(0.0);
        assert!(r.c.config().equalizer.bands_db[0].abs() < f32::EPSILON);
        r.c.previous();
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        r.c.update(0.0);
        assert!((r.c.config().equalizer.bands_db[0] - 9.0).abs() < f32::EPSILON);
        assert_eq!(r.c.auto_preset_name().as_deref(), Some("00"));
    }

    #[test]
    fn messages_expire() {
        let mut r = with_tracks(1);
        r.c.show_message("Hello");
        assert_eq!(r.c.title_text(), "Hello");
        r.c.update(MESSAGE_SECS + 0.1);
        assert!(r.c.title_text().contains("Title of 00"));
    }

    #[test]
    fn stream_events_update_title_and_buffering() {
        let mut r = rig();
        r.c.add_location("http://radio.example/live");
        r.c.play();
        assert_eq!(r.c.title_text(), "Buffering... 0%");
        push_event(&r, PlayerEvent::Buffering(40));
        r.c.update(0.0);
        assert_eq!(r.c.title_text(), "Buffering... 40%");
        push_event(&r, PlayerEvent::Buffering(100));
        push_event(&r, PlayerEvent::Started(info(false, None)));
        push_event(
            &r,
            PlayerEvent::StreamTitle("Spinal Tap - Gimme Some Money".into()),
        );
        r.c.update(0.0);
        assert_eq!(r.c.title_text(), "1. Spinal Tap - Gimme Some Money");
        assert_eq!(
            r.c.playlist().get(0).unwrap().title,
            None,
            "a song is not the station's name"
        );
        assert!(!r.c.add_location("  "));
    }

    #[test]
    fn stopping_forgets_the_old_track_details() {
        let mut r = rig();
        r.c.add_location("/music/00.mp3");
        r.c.add_location("/music/01.mp3");
        r.c.update(0.0);
        r.c.play();
        // A 3-minute track (the fake tags say 1 minute, as the next entry has).
        push_event(&r, PlayerEvent::Started(info(true, Some(180))));
        r.c.update(0.0);
        assert!(r.c.title_text().contains("(3:00)"));
        r.c.stop();
        r.c.next(); // stopped: only moves the cursor
        assert!(
            r.c.title_text()
                .contains("2. Fake Artist - Title of 01 (1:00)"),
            "{}",
            r.c.title_text()
        );
        assert_eq!(r.c.duration(), Some(Duration::from_secs(60)));
    }

    #[test]
    fn a_stream_title_does_not_outlive_the_stream() {
        let mut r = rig();
        r.c.add_location("http://radio.example/live");
        r.c.add_location("/music/01.mp3");
        r.c.update(0.0);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(false, None)));
        push_event(&r, PlayerEvent::StreamTitle("Some Song".into()));
        r.c.update(0.0);
        r.c.stop();
        r.c.next();
        assert!(
            !r.c.title_text().contains("Some Song"),
            "{}",
            r.c.title_text()
        );
    }

    #[test]
    fn seeking_republishes_the_position_to_media_controls() {
        let mut r = with_tracks(1);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(300))));
        r.c.update(0.0);
        r.c.seek_fraction(0.8);
        let published = r.media.lock().unwrap().position.unwrap();
        assert!(published.abs_diff(Duration::from_secs(240)) < Duration::from_millis(1));
        r.c.seek_relative(SEEK_STEP, false);
        assert!(r.media.lock().unwrap().position.is_some());
    }

    #[test]
    fn playlist_edits_refresh_the_title_display() {
        let mut r = with_tracks(3);
        r.c.next();
        r.c.next(); // current: entry 2 ("2. ..." is shown as "2.")
        assert!(r.c.title_text().starts_with("2. "), "{}", r.c.title_text());
        r.c.playlist_mut().reverse();
        assert!(r.c.title_text().starts_with("2. "), "{}", r.c.title_text());
        r.c.playlist_mut().select(0, SelectMode::Single);
        r.c.playlist_mut().crop();
        assert!(r.c.title_text().starts_with("1. "), "{}", r.c.title_text());
        r.c.playlist_mut().clear();
        assert_eq!(r.c.title_text(), "eleven - it goes to eleven");
    }

    #[test]
    fn tags_for_the_first_entry_update_the_display_when_nothing_is_current() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("list.m3u");
        std::fs::write(&list, "#EXTM3U\n#EXTINF:5,Saved title\n/music/song.mp3\n").unwrap();
        let mut r = rig();
        r.c.load_playlist(&list);
        assert!(r.c.title_text().contains("Saved title"));
        r.c.update(0.0); // the tag reader answers
        assert!(
            r.c.title_text().contains("Fake Artist - Title of song"),
            "{}",
            r.c.title_text()
        );
    }

    #[test]
    fn relative_paths_are_stored_absolute() {
        let mut r = rig();
        r.c.add_location("music/relative.mp3");
        let cwd = std::env::current_dir().unwrap();
        assert_eq!(
            r.c.playlist().get(0).unwrap().location,
            Location::File(cwd.join("music/relative.mp3"))
        );
        // A folder given relative to the current directory.
        let dir = tempfile::tempdir_in(".").unwrap();
        std::fs::write(dir.path().join("a.mp3"), b"").unwrap();
        let rel = dir
            .path()
            .strip_prefix(&cwd)
            .unwrap_or(dir.path())
            .to_owned();
        assert!(r.c.add_paths(&[rel]) == 1);
        match &r.c.playlist().get(1).unwrap().location {
            Location::File(p) => assert!(p.is_absolute(), "{p:?}"),
            other => panic!("{other:?}"),
        }
    }

    #[test]
    fn media_play_never_restarts_a_playing_track() {
        let mut r = with_tracks(2);
        r.media.lock().unwrap().incoming = vec![MediaCommand::Play, MediaCommand::Play];
        r.c.update(0.0);
        assert_eq!(r.backend.lock().unwrap().plays(), [file(0)]);
        r.c.pause();
        r.media.lock().unwrap().incoming = vec![MediaCommand::Play];
        r.c.update(0.0);
        assert_eq!(r.c.state(), PlaybackState::Playing);
        assert_eq!(r.backend.lock().unwrap().plays().len(), 1, "resumed");
        // While a track is still starting, Play leaves it alone and Toggle cancels it.
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        r.media.lock().unwrap().incoming = vec![MediaCommand::Play];
        r.c.update(0.0);
        assert_eq!(r.backend.lock().unwrap().plays().len(), 1);
        r.media.lock().unwrap().incoming = vec![MediaCommand::Toggle];
        r.c.update(0.0);
        assert!(!r.c.is_active());
        assert_eq!(r.backend.lock().unwrap().calls.last(), Some(&Call::Stop));
    }

    #[test]
    fn media_keys_drive_the_transport() {
        let mut r = with_tracks(3);
        r.media.lock().unwrap().incoming =
            vec![MediaCommand::Play, MediaCommand::Next, MediaCommand::Toggle];
        r.c.update(0.0);
        assert_eq!(r.c.state(), PlaybackState::Paused);
        assert_eq!(r.backend.lock().unwrap().plays(), [file(0), file(1)]);
        r.media.lock().unwrap().incoming = vec![
            MediaCommand::Toggle,
            MediaCommand::Pause,
            MediaCommand::Pause,
            MediaCommand::Previous,
            MediaCommand::Stop,
        ];
        r.c.update(0.0);
        assert_eq!(r.c.state(), PlaybackState::Stopped);
        // The current state and title were published.
        let m = r.media.lock().unwrap();
        assert_eq!(m.state, Some(PlaybackState::Stopped));
        assert!(m.title.as_deref().is_some_and(|t| t.contains("Title of")));
    }

    #[test]
    fn visualiser_updates_while_playing_and_decays_when_stopped() {
        let mut r = with_tracks(1);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        #[allow(clippy::cast_precision_loss)]
        let tone: Vec<f32> = (0..2048)
            .map(|i| (i as f32 * 2.0 * std::f32::consts::PI * 1000.0 / 44_100.0).sin())
            .collect();
        r.backend.lock().unwrap().vis.clone_from(&tone);
        r.c.update(0.016);
        assert!(r.c.spectrum().0.iter().any(|&l| l > 0.5));
        assert!(r.c.scope().iter().any(|&s| s.abs() > 0.1));
        assert_eq!(r.c.scope().len(), SCOPE_POINTS);
        r.c.stop();
        for _ in 0..50 {
            r.c.update(0.05);
        }
        assert!(r.c.spectrum().0.iter().all(|&l| l == 0.0));
        assert!(r.c.scope().iter().all(|&s| s.abs() < 1e-3));
    }

    #[test]
    fn the_visualiser_is_steady_between_sound_card_blocks() {
        // A sound card that asks for 4096 samples every 93 ms, and a steady tone.
        const BLOCK: usize = 4096;
        let mut r = with_tracks(1);
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(10))));
        let (mut heard, mut levels, mut waves) = (0usize, Vec::new(), Vec::new());
        for frame in 1..=120usize {
            while heard + BLOCK <= frame * 44_100 / 60 {
                #[allow(clippy::cast_precision_loss)]
                let tone = (heard..heard + BLOCK).map(|i| (i as f32 * 0.0625).sin() * 0.5);
                r.backend.lock().unwrap().vis.extend(tone);
                heard += BLOCK;
            }
            r.c.update(1.0 / 60.0);
            if frame > 30 {
                let top = |v: &[f32]| v.iter().copied().fold(0.0, f32::max);
                levels.push(top(r.c.spectrum().0));
                waves.push(top(r.c.scope()));
            }
        }
        for (what, tops) in [("bars", levels), ("waveform", waves)] {
            let low = tops.iter().copied().fold(f32::MAX, f32::min);
            let high = tops.iter().copied().fold(0.0, f32::max);
            assert!(low > 0.95 * high, "{what} flicker: {low}..{high}");
        }
        // But it does not stay up when playback stalls.
        for _ in 0..120 {
            r.c.update(1.0 / 60.0);
        }
        assert!(r.c.spectrum().0.iter().all(|&l| l == 0.0));
    }

    #[test]
    fn a_removed_track_plays_on_and_keeps_its_place() {
        let mut r = with_tracks(4);
        r.c.play_index(1);
        push_event(&r, PlayerEvent::Started(info(true, Some(180))));
        r.c.update(0.0);
        let id = r.c.playlist().current_id().unwrap();
        r.c.playlist_mut().remove_indices(&[1]);
        r.c.update(0.0);
        // It is still what the player shows, now without a number...
        assert_eq!(r.c.title_text(), "Fake Artist - Title of 01 (3:00)");
        assert_eq!(r.c.displayed_id(), Some(id));
        assert_eq!(r.c.entry(id).unwrap().location, file(1));
        assert_eq!(r.c.auto_preset_name().as_deref(), Some("01"));
        assert_eq!(
            r.media.lock().unwrap().title.as_deref(),
            Some("Title of 01")
        );
        // ...and the track that followed it comes next.
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.0);
        assert_eq!(r.backend.lock().unwrap().plays(), [file(1), file(2)]);
        assert_eq!(r.c.entry(id), None);

        // Stopped, the display shows what Play starts: here too the track that followed.
        r.c.stop();
        r.c.playlist_mut().remove_indices(&[1]);
        assert!(r.c.title_text().starts_with("2. "), "{}", r.c.title_text());
        r.c.play();
        assert_eq!(r.backend.lock().unwrap().plays().last(), Some(&file(3)));

        // With nothing after it, playback ends. Play then starts from the top.
        r.c.playlist_mut().remove_indices(&[1]);
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.0);
        assert_eq!(r.backend.lock().unwrap().plays().len(), 3);
        assert!(!r.c.is_active());
        r.c.play();
        assert_eq!(r.backend.lock().unwrap().plays().last(), Some(&file(0)));
    }

    #[test]
    fn shuffled_play_starts_the_track_on_display() {
        for _ in 0..20 {
            let mut r = rig_with(
                Config {
                    shuffle: true,
                    ..Config::default()
                },
                Persistence::default(),
            );
            for i in 0..8 {
                r.c.add_location(&format!("/music/{i:02}.mp3"));
            }
            r.c.update(0.0);
            let shown = r.c.displayed_id();
            r.c.play();
            assert_eq!(r.c.playlist().current_id(), shown);
        }
    }

    #[test]
    fn play_after_the_last_shuffled_track_was_removed_starts_all_over() {
        let mut r = with_tracks(4);
        r.c.toggle_shuffle();
        r.c.play();
        for _ in 0..3 {
            r.c.next();
        }
        let last = r.c.playlist().current_index().unwrap();
        r.c.playlist_mut().remove_indices(&[last]);
        r.backend.lock().unwrap().state = PlaybackState::Stopped;
        push_event(&r, PlayerEvent::Finished);
        r.c.update(0.0);
        assert!(!r.c.is_active(), "that was the last one");
        r.backend.lock().unwrap().calls.clear();
        r.c.play();
        for _ in 0..3 {
            push_event(&r, PlayerEvent::Finished);
            r.c.update(0.0);
        }
        assert_eq!(r.backend.lock().unwrap().plays().len(), 3);
    }

    #[test]
    fn stations_keep_their_names() {
        let dir = tempfile::tempdir().unwrap();
        let list = dir.path().join("radio.m3u");
        std::fs::write(
            &list,
            "#EXTM3U\n#EXTINF:-1,My jazz\nhttp://a.example/\nhttp://b.example/\n",
        )
        .unwrap();
        let persistence = Persistence {
            playlist_file: Some(list.clone()),
            ..Persistence::default()
        };
        let mut r = rig_with(Config::default(), persistence);
        let station = |name: &str| {
            PlayerEvent::Started(TrackInfo {
                title: Some(name.into()),
                ..info(false, None)
            })
        };
        for (i, name) in ["Jazz 24/7", "Radio\tB"].into_iter().enumerate() {
            r.c.play_index(i);
            push_event(&r, station(name));
            push_event(&r, PlayerEvent::StreamTitle("Artist - Song".into()));
            r.c.update(0.0);
            assert_eq!(r.c.title_text(), format!("{}. Artist - Song", i + 1));
            assert_eq!(
                r.media.lock().unwrap().title.as_deref(),
                Some("Artist - Song")
            );
        }
        r.c.save_state().unwrap();
        let saved = std::fs::read_to_string(&list).unwrap();
        assert!(
            saved.contains("My jazz") && saved.contains("Radio B"),
            "{saved}"
        );
        assert!(!saved.contains("Song"), "{saved}");
    }

    #[test]
    fn media_controls_follow_restarts_and_late_tags() {
        let mut r = rig();
        r.c.add_location("/music/00.mp3");
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, None)));
        r.c.update(0.0);
        let published = |r: &Rig| {
            let media = r.media.lock().unwrap();
            (media.title.clone(), media.artist.clone(), media.duration)
        };
        let secs = |s| Some(Duration::from_secs(s));
        assert_eq!(
            published(&r),
            (
                Some("Title of 00".into()),
                Some("Fake Artist".into()),
                secs(60)
            )
        );
        let id = r.c.displayed_id().unwrap();
        let title = Some("Title of 00".to_owned());
        r.c.playlist
            .set_tags(id, title.clone(), Some("Other Artist".into()), None);
        r.c.update(0.0);
        assert_eq!(
            published(&r),
            (title.clone(), Some("Other Artist".into()), secs(60))
        );
        push_event(&r, PlayerEvent::FormatChanged(info(true, Some(90))));
        r.c.update(0.0);
        assert_eq!(published(&r).2, secs(90));
        // Starting the same track over puts the position back to its start.
        r.c.seek_fraction(0.5);
        assert_ne!(r.media.lock().unwrap().position, Some(Duration::ZERO));
        r.c.play();
        push_event(&r, PlayerEvent::Started(info(true, Some(90))));
        r.c.update(0.0);
        assert_eq!(r.media.lock().unwrap().position, Some(Duration::ZERO));
    }

    #[test]
    fn a_playlist_that_cannot_be_read_does_not_cost_the_old_one() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = with_tracks(3);
        r.c.replace_playlist(&[dir.path().join("gone.m3u")]);
        assert_eq!(r.c.playlist().len(), 3);
        assert!(r.c.title_text().contains("Cannot load playlist"));
        let empty = dir.path().join("empty.m3u");
        std::fs::write(&empty, "#EXTM3U\n").unwrap();
        r.c.replace_playlist(&[empty]);
        assert_eq!(r.c.playlist().len(), 3);
        assert!(r.c.title_text().contains("Nothing to load"));
        let good = dir.path().join("good.m3u");
        std::fs::write(&good, "new.mp3\n").unwrap();
        r.c.replace_playlist(&[good, dir.path().join("gone.pls")]);
        assert_eq!(r.c.playlist().len(), 1);
        assert!(r.c.title_text().contains("Cannot load playlist"));

        // Adding says what went wrong too, instead of "Added 0 item(s)".
        r.c.add_paths_and_report(&[dir.path().join("gone.m3u")], "item(s)");
        assert!(r.c.title_text().contains("Cannot load playlist"));
        r.c.add_paths_and_report(&[dir.path().join("empty.m3u")], "item(s)");
        assert!(r.c.title_text().contains("Added 0 item(s)"));
    }

    #[test]
    fn a_playlist_saved_without_an_extension_can_be_loaded_again() {
        let dir = tempfile::tempdir().unwrap();
        let mut r = with_tracks(2);
        r.c.save_playlist_as(&dir.path().join("mix v1.0"));
        assert!(r.c.title_text().contains("Playlist saved"));
        let saved = dir.path().join("mix v1.0.m3u");
        r.c.replace_playlist(std::slice::from_ref(&saved));
        assert_eq!(r.c.playlist().len(), 2);
        // The dialog did not ask about replacing that file: don't.
        std::fs::write(&saved, "precious").unwrap();
        r.c.save_playlist_as(&dir.path().join("mix v1.0"));
        assert!(r.c.title_text().contains("already exists"));
        assert_eq!(std::fs::read_to_string(&saved).unwrap(), "precious");
        // It did if the name was typed in full.
        r.c.save_playlist_as(&saved);
        assert!(r.c.title_text().contains("Playlist saved"));
        r.c.save_playlist_as(&dir.path().join("gone").join("x.pls"));
        assert!(r.c.title_text().contains("Cannot save playlist"));
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn command_line_arguments_need_not_be_utf8() {
        use std::os::unix::ffi::OsStrExt;
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join(OsStr::from_bytes(b"caf\xe9.mp3"));
        std::fs::write(&song, b"").unwrap();
        let mut r = rig();
        r.c.open_args(&[song.as_os_str()]);
        assert_eq!(r.backend.lock().unwrap().plays(), [Location::File(song)]);
    }

    #[test]
    fn command_line_arguments_take_paths_and_uris() {
        let dir = tempfile::tempdir().unwrap();
        let song = dir.path().join("My Song.mp3");
        std::fs::write(&song, b"").unwrap();
        let uri = format!("file://{}", dir.path().join("My%20Song.mp3").display());
        let mut r = rig();
        r.c.open_args(&[
            uri,
            song.to_string_lossy().into_owned(),
            "http://radio.example/live".to_owned(),
            dir.path()
                .join("missing.mp3")
                .to_string_lossy()
                .into_owned(),
        ]);
        let locations: Vec<Location> =
            r.c.playlist()
                .entries()
                .iter()
                .map(|e| e.location.clone())
                .collect();
        assert_eq!(
            locations,
            [
                Location::File(song.clone()),
                Location::File(song.clone()),
                Location::Url("http://radio.example/live".into()),
            ]
        );
        assert_eq!(r.backend.lock().unwrap().plays(), [Location::File(song)]);
    }

    #[test]
    fn adding_folders_and_playlists() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("b_album")).unwrap();
        std::fs::create_dir_all(root.join(".hidden")).unwrap();
        for f in [
            "a.mp3",
            "b_album/2.flac",
            "b_album/1.ogg",
            "cover.jpg",
            ".hidden/x.mp3",
        ] {
            std::fs::write(root.join(f), b"").unwrap();
        }
        std::fs::write(
            root.join("list.m3u"),
            "#EXTM3U\n#EXTINF:5,Five\nhttp://s/1\n",
        )
        .unwrap();
        let mut r = rig();
        let n = r.c.add_paths(&[root.to_owned()]);
        assert_eq!(n, 3);
        let names: Vec<String> =
            r.c.playlist()
                .entries()
                .iter()
                .map(|e| e.location.display_name())
                .collect();
        assert_eq!(names, ["a", "1", "2"]);
        assert_eq!(r.c.config().last_directory.as_deref(), Some(root));
        let n = r.c.add_paths(&[
            root.join("list.m3u"),
            root.join("cover.jpg"),
            root.join("a.mp3"),
        ]);
        assert_eq!(n, 2);
        assert_eq!(
            r.c.playlist().get(3).unwrap().title.as_deref(),
            Some("Five")
        );
        assert_eq!(r.c.load_playlist(&root.join("missing.m3u")), 0);
        assert!(r.c.title_text().contains("Cannot load playlist"));
    }

    #[test]
    fn editing_helpers() {
        let mut r = with_tracks(3);
        r.c.playlist_mut().select(1, SelectMode::Single);
        r.c.remove_selected();
        assert_eq!(r.c.playlist().len(), 2);
        r.c.sort(SortKey::Path);
        r.c.jump_to(1);
        assert_eq!(r.backend.lock().unwrap().plays(), [file(2)]);
        assert_eq!(r.c.playlist().selected_indices(), [1]);
    }

    #[cfg(unix)]
    #[test]
    fn symlink_loops_in_folders_are_scanned_once() {
        use std::os::unix::fs::symlink;
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        std::fs::create_dir_all(root.join("album")).unwrap();
        std::fs::write(root.join("album/song.mp3"), b"").unwrap();
        // Two links back to the root would mean ~2^32 directory scans without loop detection.
        symlink(root, root.join("album/all")).unwrap();
        symlink(root, root.join("album/again")).unwrap();
        // A link to a sibling folder outside the added tree is still followed.
        let other = tempfile::tempdir().unwrap();
        std::fs::write(other.path().join("linked.mp3"), b"").unwrap();
        symlink(other.path(), root.join("elsewhere")).unwrap();
        let mut r = rig();
        let n = r.c.add_paths(&[root.to_owned()]);
        let names: Vec<String> =
            r.c.playlist()
                .entries()
                .iter()
                .map(|e| e.location.display_name())
                .collect();
        assert_eq!(names, ["song", "linked"]);
        assert_eq!(n, 2);
    }

    #[test]
    fn titles_saved_in_the_playlist_do_not_compound_with_tags() {
        let dir = tempfile::tempdir().unwrap();
        let persistence = Persistence {
            config_file: None,
            playlist_file: Some(dir.path().join("playlist.m3u")),
        };
        let session = |first: bool| {
            let (backend, _) = FakeBackend::new();
            let mut tags = FakeTags::default();
            tags.artist_only = true;
            let mut c = Controller::new(
                Config::default(),
                Box::new(backend),
                Box::new(tags),
                Box::new(crate::backend::NoMediaControls),
                persistence.clone(),
            );
            if first {
                c.add_location("/music/song.mp3");
            }
            c.update(0.0);
            let title = c.playlist().get(0).unwrap().display_title();
            c.save_state().unwrap();
            title
        };
        let titles: Vec<String> = [true, false, false, false]
            .into_iter()
            .map(session)
            .collect();
        assert!(
            titles.iter().all(|t| *t == titles[0]),
            "the title changed between sessions: {titles:?}"
        );
    }

    #[test]
    fn state_is_persisted_and_restored() {
        let dir = tempfile::tempdir().unwrap();
        let persistence = Persistence {
            config_file: Some(dir.path().join("config.toml")),
            playlist_file: Some(dir.path().join("sub/playlist.m3u")),
        };
        {
            let mut r = rig_with(Config::default(), persistence.clone());
            r.c.add_location("/music/a.mp3");
            r.c.add_location("http://radio.example/s");
            r.c.update(0.0);
            r.c.next();
            r.c.next();
            r.c.set_volume(0.42);
            r.c.save_state().unwrap();
        }
        let config = Config::load(persistence.config_file.as_ref().unwrap()).unwrap();
        assert!((config.volume - 0.42).abs() < 1e-6);
        assert_eq!(config.current_track, Some(1));
        let r = rig_with(config, persistence);
        assert_eq!(r.c.playlist().len(), 2);
        assert_eq!(r.c.playlist().current_index(), Some(1));
        assert!(r.c.playlist().get(1).unwrap().location.is_url());
        let out = tempfile::tempdir().unwrap();
        let mut r = r;
        assert!(r.c.save_playlist(&out.path().join("x.pls")).is_ok());
        assert!(r.c.save_playlist(&out.path().join("x.txt")).is_err());
    }

    #[test]
    fn output_fallback_is_announced() {
        let (backend, state) = FakeBackend::new();
        state.lock().unwrap().output_error = Some("no device".into());
        let c = Controller::new(
            Config::default(),
            Box::new(backend),
            Box::new(FakeTags::default()),
            Box::new(crate::backend::NoMediaControls),
            Persistence::default(),
        );
        assert!(c.title_text().contains("No audio device"));
    }
}
