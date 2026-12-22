//! Decoding the committed fixtures and generated WAVs.

mod common;

use std::io::{Cursor, Read, Seek, SeekFrom};
use std::time::Duration;

use common::{fixture, frame_index, write_index_wav, write_wav};
use eleven_audio::AudioError;
use eleven_audio::decoder::Decoder;
use symphonia::core::io::{MediaSource, ReadOnlySource};

fn decode_all(d: &mut Decoder) -> Vec<f32> {
    let mut out = Vec::new();
    while d.decode_next(&mut out).unwrap() {}
    out
}

fn upward_crossings(stereo: &[f32]) -> usize {
    let left: Vec<f32> = stereo.iter().step_by(2).copied().collect();
    left.windows(2)
        .filter(|w| w[0] < 0.0 && w[1] >= 0.0)
        .count()
}

#[test]
fn every_fixture_decodes_with_expected_properties() {
    // (file, sample rate, channels, codec, lossless)
    let cases = [
        ("tone.wav", 22_050, 1, "pcm_s16le", true),
        ("tone.flac", 44_100, 2, "flac", true),
        ("tone.mp3", 44_100, 2, "mp3", false),
        ("tone.ogg", 44_100, 2, "vorbis", false),
        ("tone.m4a", 44_100, 2, "aac", false),
        ("tone.webm", 44_100, 2, "vorbis", false),
    ];
    for (name, rate, channels, codec, lossless) in cases {
        let mut d = Decoder::open_file(&fixture(name)).unwrap_or_else(|e| panic!("{name}: {e}"));
        let info = d.info().clone();
        assert_eq!(info.sample_rate, rate, "{name}");
        assert_eq!(d.sample_rate(), rate, "{name}");
        assert_eq!(info.channels, channels, "{name}");
        assert!(info.codec.contains(codec), "{name}: codec {}", info.codec);
        assert!(info.seekable, "{name}");
        assert_eq!(info.is_stereo(), channels == 2);
        let duration = info
            .duration
            .unwrap_or_else(|| panic!("{name}: no duration"));
        assert!(
            (duration.as_secs_f64() - 1.0).abs() < 0.08,
            "{name}: {duration:?}"
        );
        assert!(
            info.bitrate_kbps.is_some_and(|k| k > 10),
            "{name}: {:?}",
            info.bitrate_kbps
        );

        let samples = decode_all(&mut d);
        assert_eq!(samples.len() % 2, 0, "always stereo");
        let frames = samples.len() / 2;
        #[allow(clippy::cast_precision_loss)]
        let secs = frames as f64 / f64::from(rate);
        assert!((secs - 1.0).abs() < 0.08, "{name}: decoded {secs} s");
        // ffmpeg's sine source has amplitude 1/8; upmixing to stereo applies a -3 dB pan law.
        let expected_peak = if channels == 1 {
            0.125
        } else {
            0.125 * std::f32::consts::FRAC_1_SQRT_2
        };
        let peak = samples.iter().fold(0.0f32, |m, v| m.max(v.abs()));
        // Lossy codecs may overshoot (pre-echo, priming transients).
        let tolerance = if lossless { 0.005 } else { 0.04 };
        assert!(
            (peak - expected_peak).abs() < tolerance,
            "{name}: peak {peak}"
        );
        if lossless {
            let c = upward_crossings(&samples);
            assert!((995..=1_001).contains(&c), "{name}: {c} crossings");
        }
    }
}

#[test]
fn mono_is_duplicated_to_both_channels() {
    let mut d = Decoder::open_file(&fixture("tone.wav")).unwrap();
    let samples = decode_all(&mut d);
    assert!(
        samples
            .as_chunks::<2>()
            .0
            .iter()
            .all(|[l, r]| (l - r).abs() < f32::EPSILON)
    );
}

#[test]
fn seeking_is_sample_accurate() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.wav");
    write_index_wav(&path, 8_000, 8_000 * 6);
    let mut d = Decoder::open_file(&path).unwrap();
    for target in [2.5f64, 0.125, 5.0, 1.0] {
        let actual = d.seek(Duration::from_secs_f64(target)).unwrap();
        assert!((actual.as_secs_f64() - target).abs() < 1e-6);
        let mut out = Vec::new();
        assert!(d.decode_next(&mut out).unwrap());
        let first = frame_index(out[0], out[1]);
        #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
        let expected = (target * 8_000.0) as u32;
        assert!(
            first.abs_diff(expected) <= 1,
            "seek {target}: frame {first}, want {expected}"
        );
    }
    // Seeking past the end clamps to just before the end.
    let end = d.seek(Duration::from_secs(60)).unwrap();
    assert!(end < Duration::from_secs(6) && end > Duration::from_millis(5_990));
}

#[test]
fn compressed_fixtures_seek_and_continue() {
    for name in ["tone.flac", "tone.mp3", "tone.ogg", "tone.m4a", "tone.webm"] {
        let mut d = Decoder::open_file(&fixture(name)).unwrap();
        let whole = decode_all(&mut d).len();
        d.seek(Duration::ZERO).unwrap();
        assert_eq!(
            decode_all(&mut d).len(),
            whole,
            "{name}: from the start again"
        );
        let mut d = Decoder::open_file(&fixture(name)).unwrap();
        // The second time the file has been read to its end.
        for from in ["the start", "the end"] {
            d.seek(Duration::from_millis(500))
                .unwrap_or_else(|e| panic!("{name}: {e}"));
            let secs = seconds(&decode_all(&mut d), 44_100);
            assert!(
                (secs - 0.5).abs() < 0.1,
                "{name}: {secs} s left after seeking to 0.5 s from {from}"
            );
        }
    }
}

/// The playing time of interleaved stereo audio.
#[allow(clippy::cast_precision_loss)]
fn seconds(stereo: &[f32], rate: u32) -> f64 {
    stereo.len() as f64 / 2.0 / f64::from(rate)
}

/// A mono IMA ADPCM WAV with 1017 samples a block. Each block is silent but for its level: 100
/// times the number of the block, starting over every 300 blocks.
fn adpcm_wav(blocks: u16) -> Vec<u8> {
    let data = u32::from(blocks) * 512;
    let mut b = Vec::new();
    b.extend_from_slice(b"RIFF");
    b.extend_from_slice(&(4 + 28 + 12 + 8 + data).to_le_bytes());
    b.extend_from_slice(b"WAVEfmt ");
    b.extend_from_slice(&20u32.to_le_bytes());
    for v in [0x11u16, 1] {
        b.extend_from_slice(&v.to_le_bytes()); // IMA ADPCM, mono
    }
    b.extend_from_slice(&8_000u32.to_le_bytes());
    b.extend_from_slice(&(8_000u32 * 512 / 1_017).to_le_bytes());
    for v in [512u16, 4, 2, 1_017] {
        b.extend_from_slice(&v.to_le_bytes()); // block size, bits, extra bytes, block length
    }
    b.extend_from_slice(b"fact");
    b.extend_from_slice(&4u32.to_le_bytes());
    b.extend_from_slice(&(u32::from(blocks) * 1_017).to_le_bytes());
    b.extend_from_slice(b"data");
    b.extend_from_slice(&data.to_le_bytes());
    for block in 0..blocks {
        b.extend_from_slice(&(block % 300 * 100).to_le_bytes());
        b.resize(b.len() + 510, 0);
    }
    b
}

#[test]
fn adpcm_wavs_can_seek() {
    // symphonia's own seek lands a thousand times too far: usually past the end, which looked
    // like the end of the track.
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("adpcm.wav");
    std::fs::write(&path, adpcm_wav(1_100)).unwrap();
    let mut d = Decoder::open_file(&path).unwrap();
    for (target, block) in [(5.0f64, 39u8), (0.2, 1), (1.0, 7), (0.0, 0), (139.0, 193)] {
        d.seek(Duration::from_secs_f64(target)).unwrap();
        let mut out = Vec::new();
        assert!(d.decode_next(&mut out).unwrap(), "{target} s is the end");
        let level = out[0] * 32_768.0 / 100.0;
        assert!(
            (level - f32::from(block)).abs() < 0.5,
            "seek {target}: block {level}, want {block}"
        );
        let left = 1_100.0 * 1_017.0 / 8_000.0 - target;
        let played = seconds(&out, 8_000) + seconds(&decode_all(&mut d), 8_000);
        assert!((played - left).abs() < 0.01, "{played} s of {left} s left");
    }
}

#[test]
fn joined_mp3s_play_to_the_end() {
    // The header at the start gives the length of the first part only.
    let one = std::fs::read(fixture("tone.mp3")).unwrap();
    let dir = tempfile::tempdir().unwrap();
    let play = |bytes: &[u8]| {
        let path = dir.path().join("joined.mp3");
        std::fs::write(&path, bytes).unwrap();
        let mut d = Decoder::open_file(&path).unwrap();
        let samples = decode_all(&mut d);
        let loud = samples.iter().filter(|s| s.abs() > 0.05).count();
        (seconds(&samples, 44_100), loud)
    };
    let (alone, loud) = play(&one);
    assert!((alone - 1.0).abs() < 0.001, "padding is cut: {alone} s");
    let (both, loud_both) = play(&[&one[..], &one[..]].concat());
    assert!((both - 2.0).abs() < 0.1, "{both} s");
    assert!(loud_both > loud * 19 / 10, "the second part is audible");
}

#[test]
fn surround_is_mixed_down() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("surround.wav");
    // Front left and right, centre, subwoofer, back left and right.
    let heard = |playing: &dyn Fn(u16) -> bool| {
        write_wav(
            &path,
            8_000,
            6,
            100,
            |_, c| {
                if playing(c) { i16::MAX } else { 0 }
            },
        );
        let mut d = Decoder::open_file(&path).unwrap();
        assert_eq!(d.info().channels, 6);
        let out = decode_all(&mut d);
        (out[0], out[1])
    };
    let (l, r) = heard(&|c| c == 2);
    assert!(l > 0.2 && (l - r).abs() < 1e-6, "the centre: {l} {r}");
    let (l, r) = heard(&|c| c == 0);
    assert!(l > 0.3 && r == 0.0, "front left: {l} {r}");
    let (l, r) = heard(&|c| c == 5);
    assert!(l == 0.0 && r > 0.2, "back right: {l} {r}");
    let (l, r) = heard(&|_| true);
    assert!(l > 0.99 && l <= 1.0 && r <= 1.0, "no clipping: {l} {r}");
}

#[test]
fn errors_for_missing_and_corrupt_files() {
    let missing = Decoder::open_file(&fixture("does-not-exist.mp3")).unwrap_err();
    assert!(matches!(missing, AudioError::Open { .. }), "{missing}");
    assert!(missing.to_string().contains("does-not-exist"));
    let corrupt = Decoder::open_file(&fixture("corrupt.mp3"));
    assert!(corrupt.is_err(), "garbage must not decode");
}

#[test]
fn unseekable_sources_report_and_refuse_seeks() {
    let bytes = std::fs::read(fixture("tone.wav")).unwrap();
    let source = ReadOnlySource::new(Cursor::new(bytes));
    let mut d = Decoder::open_source(Box::new(source), Some("wav"), Some("audio/wav")).unwrap();
    assert!(!d.info().seekable);
    assert!(matches!(
        d.seek(Duration::from_millis(10)),
        Err(AudioError::Seek(_))
    ));
    assert!(!decode_all(&mut d).is_empty());
    assert!(format!("{d:?}").contains("Decoder"));
    d.info_mut().title = Some("x".into());
    assert_eq!(d.info().title.as_deref(), Some("x"));
}

/// An in-memory source that panics on the first read after `limit` bytes have been read:
/// a stand-in for a demuxer or codec bug that malformed input triggers.
struct PanicsAfter {
    data: Cursor<Vec<u8>>,
    limit: usize,
    read: usize,
}

impl PanicsAfter {
    fn new(data: Vec<u8>, limit: usize) -> Self {
        Self {
            data: Cursor::new(data),
            limit,
            read: 0,
        }
    }
}

impl Read for PanicsAfter {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        assert!(self.read < self.limit, "simulated decoder crash");
        let n = self.data.read(buf)?;
        self.read += n;
        Ok(n)
    }
}

impl Seek for PanicsAfter {
    fn seek(&mut self, pos: SeekFrom) -> std::io::Result<u64> {
        self.data.seek(pos)
    }
}

impl MediaSource for PanicsAfter {
    fn is_seekable(&self) -> bool {
        true
    }
    fn byte_len(&self) -> Option<u64> {
        u64::try_from(self.data.get_ref().len()).ok()
    }
}

fn index_wav_bytes(frames: u32) -> Vec<u8> {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("index.wav");
    write_index_wav(&path, 8_000, frames);
    std::fs::read(path).unwrap()
}

#[test]
fn a_crash_while_opening_is_an_error() {
    let source = PanicsAfter::new(index_wav_bytes(8_000), 0);
    let err = Decoder::open_source(Box::new(source), Some("wav"), None).unwrap_err();
    assert!(matches!(err, AudioError::Decode(_)), "{err}");
    assert!(err.to_string().contains("crashed"), "{err}");
}

#[test]
fn a_decoder_that_crashed_fails_from_then_on() {
    // 2 MB of audio; the source breaks after 256 KiB, well past the header.
    let source = PanicsAfter::new(index_wav_bytes(500_000), 256 * 1024);
    let mut d = Decoder::open_source(Box::new(source), Some("wav"), None).unwrap();
    let mut out = Vec::new();
    let err = loop {
        match d.decode_next(&mut out) {
            Ok(true) => {}
            Ok(false) => panic!("reached the end without hitting the crash"),
            Err(e) => break e,
        }
    };
    assert!(err.to_string().contains("crashed"), "{err}");
    assert!(!out.is_empty(), "audio before the crash was decoded");
    // The decoder's state is suspect now: no more decoding, and no seek to revive it.
    assert!(d.decode_next(&mut out).is_err());
    assert!(d.seek(Duration::ZERO).is_err());
    assert!(d.decode_next(&mut out).is_err());
}
