//! What the full-screen visualizers are, and the audio analysis that they move to.

use serde::{Deserialize, Serialize};

use crate::analyzer::Analyzer;

/// Number of frequency bands.
pub const BANDS: usize = 64;
/// Number of waveform samples.
pub const WAVE: usize = 1024;
/// Shortest time between two beats, in seconds. Visualizers flash on beats, and more than three
/// flashes per second can cause seizures.
pub const MIN_BEAT_GAP_SECS: f32 = 0.34;
/// How long the pulse of a beat takes to fade, in seconds.
const BEAT_FADE_SECS: f32 = 0.45;
/// The first bands above the bass (250 Hz) and above the middle (2 kHz).
const MID_BAND: usize = 18;
const TREBLE_BAND: usize = 41;

/// The full-screen visualizers. The names are used in the configuration file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FullScreenVis {
    /// Spectrum bars with peaks and a reflection.
    #[default]
    Bars,
    /// A glowing waveform.
    Oscilloscope,
    /// Spectrum bars around a circle.
    Radial,
    /// The waveform against a delayed copy of itself.
    PhasePortrait,
    /// Flying through stars.
    Starfield,
    /// The spectrum's history as lines that recede into the distance.
    Ridges,
    /// A swarm of particles in space. (Another visualizer had this place for a while.)
    #[serde(alias = "waterfall")]
    Swarm,
    /// Flames that the spectrum feeds.
    Fire,
    /// Flying through a tunnel.
    Tunnel,
    /// A waveform that leaves swirling trails.
    Warp,
}

impl FullScreenVis {
    /// All of them, in the order of the keys 1 to 9 and 0.
    pub const ALL: [Self; 10] = [
        Self::Bars,
        Self::Oscilloscope,
        Self::Radial,
        Self::PhasePortrait,
        Self::Starfield,
        Self::Ridges,
        Self::Swarm,
        Self::Fire,
        Self::Tunnel,
        Self::Warp,
    ];

    /// The name to show.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Bars => "Spectrum bars",
            Self::Oscilloscope => "Oscilloscope",
            Self::Radial => "Radial spectrum",
            Self::PhasePortrait => "Phase portrait",
            Self::Starfield => "Starfield",
            Self::Ridges => "Ridge lines",
            Self::Swarm => "Particle swarm",
            Self::Fire => "Fire",
            Self::Tunnel => "Tunnel",
            Self::Warp => "Warp",
        }
    }

    /// The one after this, or before it; the last and the first are neighbours.
    #[must_use]
    pub fn neighbour(self, forward: bool) -> Self {
        let count = Self::ALL.len();
        let step = if forward { 1 } else { count - 1 };
        let index = Self::ALL.iter().position(|&v| v == self).unwrap_or(0);
        Self::ALL[(index + step) % count]
    }
}

/// Analyses the audio in more detail than the player's small display needs.
#[derive(Debug, Clone)]
pub struct VisAnalysis {
    analyzer: Analyzer,
    wave: Vec<f32>,
    /// The bass over the last second or so, which a beat has to stand out from.
    usual_bass: f32,
    last_bass: f32,
    beat: f32,
    since_beat: f32,
}

impl Default for VisAnalysis {
    fn default() -> Self {
        Self::new(44_100)
    }
}

impl VisAnalysis {
    /// Creates an analysis for audio at `sample_rate`.
    #[must_use]
    pub fn new(sample_rate: u32) -> Self {
        // The same length of time at any rate, so that the low bands stay apart.
        let size = 4096 * Self::decimation(sample_rate);
        Self {
            analyzer: Analyzer::detailed(size, BANDS, sample_rate),
            wave: vec![0.0; WAVE],
            usual_bass: 0.0,
            last_bass: 0.0,
            beat: 0.0,
            since_beat: MIN_BEAT_GAP_SECS,
        }
    }

    fn decimation(sample_rate: u32) -> usize {
        sample_rate.div_ceil(48_000).max(1) as usize
    }

    /// How many samples [`VisAnalysis::update`] makes use of.
    #[must_use]
    pub fn samples_needed(&self) -> usize {
        self.analyzer.fft_size()
    }

    /// Feeds the latest audio, oldest sample first, and advances by `dt` seconds.
    pub fn update(&mut self, mono: &[f32], sample_rate: u32, dt: f32) {
        if self.analyzer.sample_rate() != sample_rate.max(1_000) {
            *self = Self::new(sample_rate);
        }
        self.analyzer.update(mono, dt);
        self.update_wave(mono, Self::decimation(sample_rate));
        self.detect_beat(dt);
    }

    /// Lets everything fall silent, without new audio.
    pub fn decay(&mut self, dt: f32) {
        self.analyzer.decay(dt);
        let keep = (-12.0 * dt.max(0.0)).exp();
        for s in &mut self.wave {
            *s *= keep;
        }
        self.detect_beat(dt);
    }

    /// Takes the latest part of the audio that starts where the wave rises through zero. The
    /// picture of a steady tone stands still that way.
    fn update_wave(&mut self, mono: &[f32], step: usize) {
        let newest = mono.len().saturating_sub(WAVE * step);
        let search = newest.saturating_sub(WAVE * step);
        let start = (search + 1..newest)
            .rev()
            .find(|&i| mono[i - 1] <= 0.0 && mono[i] > 0.0)
            .unwrap_or(newest);
        let mut samples = mono[start..].iter().step_by(step);
        for slot in &mut self.wave {
            *slot = samples.next().map_or(0.0, |s| s.clamp(-1.0, 1.0));
        }
    }

    fn detect_beat(&mut self, dt: f32) {
        let dt = dt.max(0.0);
        let bass = self.bass();
        self.since_beat += dt;
        self.beat = (self.beat - dt / BEAT_FADE_SECS).max(0.0);
        let rising = bass > self.last_bass + 0.02;
        if rising && bass > self.usual_bass + 0.06 && self.since_beat >= MIN_BEAT_GAP_SECS {
            self.beat = 1.0;
            self.since_beat = 0.0;
        }
        self.usual_bass += (bass - self.usual_bass) * (dt / 0.6).min(1.0);
        self.last_bass = bass;
    }

    /// The bands from low to high, `0.0..=1.0`.
    #[must_use]
    pub fn levels(&self) -> &[f32] {
        self.analyzer.levels()
    }

    /// The peak markers of the bands, `0.0..=1.0`.
    #[must_use]
    pub fn peaks(&self) -> &[f32] {
        self.analyzer.peaks()
    }

    /// [`WAVE`] samples of the waveform, `-1.0..=1.0`.
    #[must_use]
    pub fn wave(&self) -> &[f32] {
        &self.wave
    }

    /// The level at `at` (`0.0..=1.0`, low to high), in between bands too.
    #[must_use]
    pub fn level_at(&self, at: f32) -> f32 {
        let levels = self.levels();
        let last = levels.len() - 1;
        let place = at.clamp(0.0, 1.0) * last as f32;
        let low = (place as usize).min(last);
        let high = (low + 1).min(last);
        levels[low] + (levels[high] - levels[low]) * place.fract()
    }

    fn mean(levels: &[f32]) -> f32 {
        levels.iter().sum::<f32>() / levels.len() as f32
    }

    /// Average level of the bass.
    #[must_use]
    pub fn bass(&self) -> f32 {
        Self::mean(&self.levels()[..MID_BAND])
    }

    /// Average level of the middle.
    #[must_use]
    pub fn mid(&self) -> f32 {
        Self::mean(&self.levels()[MID_BAND..TREBLE_BAND])
    }

    /// Average level of the treble.
    #[must_use]
    pub fn treble(&self) -> f32 {
        Self::mean(&self.levels()[TREBLE_BAND..])
    }

    /// The pulse of the last beat: 1 on the beat, then falling to 0.
    #[must_use]
    pub fn beat(&self) -> f32 {
        self.beat
    }

    /// Whether everything has fallen silent.
    #[must_use]
    pub fn is_silent(&self) -> bool {
        self.peaks().iter().all(|&p| p <= 0.0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(freq: f32, amp: f32, rate: u32, from: usize, n: usize) -> Vec<f32> {
        let step = std::f32::consts::TAU * freq / rate as f32;
        (from..from + n)
            .map(|i| amp * (i as f32 * step).sin())
            .collect()
    }

    #[test]
    fn neighbours_go_round() {
        let mut vis = FullScreenVis::Bars;
        for expected in FullScreenVis::ALL {
            assert_eq!(vis, expected);
            assert_eq!(vis.neighbour(true).neighbour(false), vis);
            assert!(!vis.label().is_empty());
            vis = vis.neighbour(true);
        }
        assert_eq!(vis, FullScreenVis::Bars);
        assert_eq!(vis.neighbour(false), FullScreenVis::Warp);
    }

    #[test]
    fn low_bands_differ_from_each_other() {
        for rate in [44_100, 48_000, 96_000, 192_000] {
            let mut a = VisAnalysis::new(rate);
            a.update(&tone(80.0, 0.1, rate, 0, a.samples_needed()), rate, 0.0);
            let low = &a.levels()[..12];
            let top = (0..12).max_by(|&x, &y| low[x].total_cmp(&low[y])).unwrap();
            // 80 Hz is band 5: 50 Hz * 320^(5/64) = 78 Hz.
            assert!((4..=6).contains(&top), "{rate}: {low:?}");
            assert!(low.windows(2).all(|w| w[0] != w[1]), "{rate}: {low:?}");
        }
    }

    #[test]
    fn a_change_of_rate_starts_over() {
        let mut a = VisAnalysis::default();
        a.update(&tone(1_000.0, 0.5, 96_000, 0, 8_192), 96_000, 0.0);
        assert_eq!(a.samples_needed(), 8_192);
        assert!(a.mid() > a.bass() && a.mid() > a.treble());
    }

    #[test]
    fn the_wave_of_a_steady_tone_stands_still() {
        let mut a = VisAnalysis::default();
        let mut waves = Vec::new();
        for from in [0, 137, 1_000] {
            a.update(&tone(441.0, 0.5, 44_100, from, 4_096), 44_100, 0.01);
            waves.push(a.wave().to_vec());
        }
        assert_eq!(waves[0].len(), WAVE);
        for wave in &waves[1..] {
            let off = wave.iter().zip(&waves[0]).map(|(a, b)| (a - b).abs());
            assert!(off.fold(0.0, f32::max) < 0.05);
        }
    }

    #[test]
    fn beats_are_found_but_not_too_many() {
        let rate = 44_100;
        // Hits of a 60 Hz drum, `per_second` of them for eight seconds.
        let count = |per_second: f32| {
            let audio: Vec<f32> = (0..rate as usize * 8)
                .map(|i| {
                    let t = i as f32 / rate as f32;
                    let since = (t % (1.0 / per_second)) * per_second.max(2.0);
                    (std::f32::consts::TAU * 60.0 * t).sin() * (-12.0 * since).exp() * 0.8
                })
                .collect();
            let mut a = VisAnalysis::new(rate);
            let (mut beats, mut last) = (0, 0.0);
            for frame in 1..480 {
                let end = frame * rate as usize / 60;
                let start = end.saturating_sub(a.samples_needed());
                a.update(&audio[start..end], rate, 1.0 / 60.0);
                beats += u32::from(a.beat() > last);
                last = a.beat();
            }
            beats
        };
        let slow = count(2.0);
        assert!((14..=17).contains(&slow), "{slow} beats");
        let fast = count(8.0);
        assert!(fast <= 24, "{fast} beats in 8 s");
    }

    #[test]
    fn silence_and_odd_input() {
        let mut a = VisAnalysis::default();
        assert!(a.is_silent());
        a.update(&[], 44_100, 0.1);
        a.update(&[0.5; 3], 44_100, -1.0);
        a.update(&tone(100.0, 1.0, 44_100, 0, 4_096), 44_100, 0.016);
        assert!(!a.is_silent());
        assert!(a.level_at(-1.0) == a.levels()[0] && a.level_at(2.0) == a.levels()[BANDS - 1]);
        for _ in 0..300 {
            a.decay(1.0 / 60.0);
        }
        assert!(a.is_silent() && a.beat() == 0.0);
        assert!(a.wave().iter().all(|s| s.abs() < 1e-3));
    }
}
