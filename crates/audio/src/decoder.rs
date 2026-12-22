//! File and stream decoding via symphonia, producing interleaved stereo `f32` samples.

use std::fs::File;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::time::Duration;

use eleven_core::TrackInfo;
use symphonia::core::audio::{Channels, Position};
use symphonia::core::codecs::audio::well_known::{CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3};
use symphonia::core::codecs::audio::{AudioDecoder, AudioDecoderOptions};
use symphonia::core::errors::Error as SymError;
use symphonia::core::formats::probe::Hint;
use symphonia::core::formats::{FormatOptions, FormatReader, SeekMode, SeekTo, TrackType};
use symphonia::core::io::{MediaSource, MediaSourceStream};
use symphonia::core::meta::MetadataOptions;
use symphonia::core::packet::Packet;
use symphonia::core::units::{Duration as Ticks, Time, TimeBase, Timestamp};

use crate::error::{AudioError, Result};

/// How many undecodable packets in a row are tolerated before giving up.
const MAX_CONSECUTIVE_DECODE_ERRORS: usize = 64;
/// How far after the requested time, in seconds, a seek may land and still be believed. Matroska
/// needs some slack: see `AGENTS.md`.
const SEEK_SLACK_SECS: f64 = 0.1;

/// The error for a panic inside symphonia.
fn crashed() -> AudioError {
    AudioError::Decode("the decoder crashed on this data".into())
}

/// Runs `f`, turning a panic into [`crashed`]. symphonia's demuxers and codecs are not
/// panic-free on malformed input, and a panic would otherwise end the thread running them:
/// the engine's (no playback until restart) or a tag scanner's. The caller must not reuse
/// state that `f` was changing when it panicked. See `AGENTS.md`.
fn catch_crash<T>(f: impl FnOnce() -> Result<T>) -> Result<T> {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or_else(|_| Err(crashed()))
}

/// A demuxer + decoder pair for the default audio track of a source.
pub struct Decoder {
    format: Box<dyn FormatReader>,
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    channels: usize,
    info: TrackInfo,
    /// The file being read, to open it again when symphonia cannot seek in it.
    path: Option<PathBuf>,
    /// A packet read ahead, to see where a seek landed.
    peeked: Option<Packet>,
    mpeg: Option<MpegLength>,
    scratch: Vec<f32>,
    /// After an accurate seek, frames before this time are discarded.
    skip_until: Option<f64>,
    /// symphonia panicked in a call on this decoder: its state can't be trusted, so every
    /// later call fails.
    crashed: bool,
}

impl std::fmt::Debug for Decoder {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Decoder")
            .field("info", &self.info)
            .finish_non_exhaustive()
    }
}

impl Decoder {
    /// Opens a local file. The extension is used as a probing hint.
    ///
    /// # Errors
    /// Fails if the file cannot be read or its format/codec is unsupported.
    pub fn open_file(path: &Path) -> Result<Self> {
        let file = open(path)?;
        let byte_len = file.metadata().ok().map(|m| m.len());
        let ext = extension(path);
        let mut decoder = Self::open_source(Box::new(file), ext.as_deref(), None)?;
        decoder.path = Some(path.to_owned());
        // Average bitrate from the file size, as XMMS displays it.
        if let (Some(len), Some(d)) = (byte_len, decoder.info.duration)
            && d.as_secs_f64() > 0.0
        {
            // Bitrates are far below u32::MAX kbit/s; truncation is the intent.
            #[allow(
                clippy::cast_possible_truncation,
                clippy::cast_sign_loss,
                clippy::cast_precision_loss
            )]
            let kbps = (len as f64 * 8.0 / d.as_secs_f64() / 1000.0).round() as u32;
            decoder.info.bitrate_kbps = Some(kbps);
        }
        Ok(decoder)
    }

    /// Opens any media source. `extension` and `mime_type` are optional probing hints.
    ///
    /// # Errors
    /// Fails if the format or codec is unsupported, there is no audio track, or symphonia
    /// panics on the data.
    pub fn open_source(
        source: Box<dyn MediaSource>,
        extension: Option<&str>,
        mime_type: Option<&str>,
    ) -> Result<Self> {
        catch_crash(|| Self::probe(source, extension, mime_type))
    }

    fn probe(
        source: Box<dyn MediaSource>,
        extension: Option<&str>,
        mime_type: Option<&str>,
    ) -> Result<Self> {
        let seekable = source.is_seekable();
        let format = open_format(source, extension, mime_type)?;
        let setup = TrackSetup::for_default_track(format.as_ref())?;
        let mut this = Self {
            format,
            decoder: setup.decoder,
            track_id: setup.track_id,
            time_base: setup.time_base,
            sample_rate: setup.sample_rate,
            channels: setup.channels,
            info: TrackInfo::default(),
            path: None,
            peeked: None,
            mpeg: setup.mpeg,
            scratch: Vec::new(),
            skip_until: None,
            crashed: false,
        };
        this.info = TrackInfo {
            title: None,
            sample_rate: setup.sample_rate,
            // Channel counts are tiny; saturate rather than wrap just in case.
            channels: u16::try_from(setup.channels).unwrap_or(u16::MAX),
            bitrate_kbps: None,
            duration: setup.duration,
            seekable,
            codec: setup.codec,
        };
        Ok(this)
    }

    /// Rebuilds the decoder after the stream switched tracks (chained Ogg streams) or was
    /// opened again.
    fn reselect_track(&mut self) -> Result<()> {
        let setup = TrackSetup::for_default_track(self.format.as_ref())?;
        self.decoder = setup.decoder;
        self.track_id = setup.track_id;
        self.time_base = setup.time_base;
        self.sample_rate = setup.sample_rate;
        self.channels = setup.channels;
        self.mpeg = setup.mpeg;
        self.info.sample_rate = setup.sample_rate;
        self.info.channels = u16::try_from(setup.channels).unwrap_or(u16::MAX);
        self.info.codec = setup.codec;
        Ok(())
    }

    /// Technical information about the track.
    #[must_use]
    pub fn info(&self) -> &TrackInfo {
        &self.info
    }

    /// Mutable access to the track information (e.g. to add a stream's bitrate).
    pub fn info_mut(&mut self) -> &mut TrackInfo {
        &mut self.info
    }

    /// Native sample rate of the track.
    #[must_use]
    pub fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    /// Decodes the next packet and appends interleaved stereo samples to `out`.
    ///
    /// Mono is duplicated to both channels and more than two channels are mixed down to two.
    /// Returns `Ok(false)` at the end of the stream.
    ///
    /// # Errors
    /// Returns an error if too many packets in a row cannot be decoded, the source fails, or
    /// symphonia panicked in this or an earlier call.
    pub fn decode_next(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        self.guarded(|this| this.decode_packet(out))
    }

    /// Runs `f` on this decoder unless an earlier call crashed it, and marks it crashed if
    /// `f` panics.
    fn guarded<T>(&mut self, f: impl FnOnce(&mut Self) -> Result<T>) -> Result<T> {
        if self.crashed {
            return Err(crashed());
        }
        let result = catch_unwind(AssertUnwindSafe(|| f(self)));
        result.unwrap_or_else(|_| {
            self.crashed = true;
            Err(crashed())
        })
    }

    /// The track's next packet, or `None` at the end of the stream.
    fn next_packet(&mut self) -> Result<Option<Packet>> {
        if let Some(packet) = self.peeked.take() {
            return Ok(Some(packet));
        }
        loop {
            match self.format.next_packet() {
                Ok(Some(packet)) if packet.track_id != self.track_id => {}
                Ok(Some(mut packet)) => {
                    if let Some(mpeg) = &mut self.mpeg {
                        mpeg.keep_audio_past_the_end(&mut packet);
                    }
                    return Ok(Some(packet));
                }
                Ok(None) => return Ok(None),
                // Chained streams (e.g. Ogg radio) switch tracks mid-stream.
                Err(SymError::ResetRequired) => self.reselect_track()?,
                Err(SymError::IoError(e)) if e.kind() == std::io::ErrorKind::UnexpectedEof => {
                    return Ok(None);
                }
                Err(e) => return Err(AudioError::from_symphonia(e)),
            }
        }
    }

    fn decode_packet(&mut self, out: &mut Vec<f32>) -> Result<bool> {
        let mut errors = 0;
        loop {
            let Some(packet) = self.next_packet()? else {
                return Ok(false);
            };
            // Of the first frame that the decoder returns: it drops the encoder's delay.
            let packet_time = packet
                .pts
                .checked_add(packet.trim_start)
                .and_then(|ts| self.ts_to_secs(ts));
            match self.decoder.decode(&packet) {
                Ok(buf) => {
                    buf.copy_to_vec_interleaved(&mut self.scratch);
                    let gains = stereo_gains(buf.spec().channels());
                    let frames = self.scratch.len() / gains.len();
                    let mut skip = 0;
                    if let (Some(target), Some(at)) = (self.skip_until, packet_time) {
                        let behind = (target - at) * f64::from(self.sample_rate);
                        if behind >= 1.0 {
                            // `behind` is positive and bounded by the packet length.
                            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
                            let behind = behind as usize;
                            skip = behind.min(frames);
                        }
                    }
                    if skip < frames {
                        self.skip_until = None;
                    }
                    push_stereo(&self.scratch, &gains, skip, out);
                    return Ok(true);
                }
                Err(SymError::DecodeError(_) | SymError::IoError(_)) => {
                    errors += 1;
                    if errors > MAX_CONSECUTIVE_DECODE_ERRORS {
                        return Err(AudioError::Decode("too many corrupt packets".into()));
                    }
                }
                Err(e) => return Err(AudioError::from_symphonia(e)),
            }
        }
    }

    /// Seeks to `position` (sample-accurately) and returns the position actually reached.
    ///
    /// # Errors
    /// Fails if the source is not seekable, the demuxer rejects the seek, or symphonia
    /// panicked in this or an earlier call.
    pub fn seek(&mut self, position: Duration) -> Result<Duration> {
        self.guarded(|this| this.seek_to(position))
    }

    fn seek_to(&mut self, position: Duration) -> Result<Duration> {
        if !self.info.seekable {
            return Err(AudioError::Seek("source is not seekable".into()));
        }
        let mut target = position;
        if let Some(d) = self.info.duration {
            target = target.min(d.saturating_sub(Duration::from_millis(1)));
        }
        let secs = target.as_secs_f64();
        let time = Time::try_from_secs_f64(secs)
            .ok_or_else(|| AudioError::Seek("position out of range".into()))?;
        // Some of symphonia's demuxers say that they seeked and then fail or go on elsewhere (see
        // AGENTS.md). FLAC can jump back to where it was after the first packet, so it always gets
        // a fresh demuxer. It also helps MP4, which fails once it has read to the end of the file.
        // What is left, WAV with ADPCM audio, is read on from the start.
        if self.format.format_info().short_name == "flac"
            && let Err(e) = self.reopen()
        {
            log::debug!("seeking without opening the file again: {e}");
        }
        if let Err(e) = self.seek_format(time, secs) {
            log::debug!("opening the file again: {e}");
            self.reopen()?;
            if self.seek_format(time, secs).is_err() {
                self.reopen()?;
                self.read_up_to(secs)?;
            }
        }
        self.decoder.reset();
        self.skip_until = Some(secs);
        Ok(target)
    }

    /// Moves the demuxer to `time` (`secs` in seconds) and checks that it got there.
    fn seek_format(&mut self, time: Time, secs: f64) -> Result<()> {
        self.peeked = None;
        let to = SeekTo::Time {
            time,
            track_id: Some(self.track_id),
        };
        self.format
            .seek(SeekMode::Accurate, to)
            .map_err(|e| AudioError::Seek(e.to_string()))?;
        let Some(packet) = self.next_packet()? else {
            return Err(AudioError::Seek("landed at the end".into()));
        };
        if let Some(at) = self.ts_to_secs(packet.pts)
            && at > secs + SEEK_SLACK_SECS
        {
            return Err(AudioError::Seek(format!("landed at {at:.1} s")));
        }
        self.peeked = Some(packet);
        Ok(())
    }

    /// Starts over with a fresh demuxer at the start of the file.
    fn reopen(&mut self) -> Result<()> {
        let Some(path) = &self.path else {
            return Err(AudioError::Seek("source cannot be opened again".into()));
        };
        self.format = open_format(Box::new(open(path)?), extension(path).as_deref(), None)?;
        self.peeked = None;
        self.reselect_track()
    }

    /// Reads packets, without decoding them, up to the one that holds `secs`.
    fn read_up_to(&mut self, secs: f64) -> Result<()> {
        while let Some(packet) = self.next_packet()? {
            let end = packet
                .pts
                .checked_add(packet.dur)
                .and_then(|ts| self.ts_to_secs(ts));
            if end.is_none_or(|end| end > secs) {
                self.peeked = Some(packet);
                break;
            }
        }
        Ok(())
    }

    fn ts_to_secs(&self, ts: Timestamp) -> Option<f64> {
        let tb = self.time_base?;
        tb.calc_time(ts).map(|t| t.as_secs_f64())
    }
}

fn time_to_duration(time: Time) -> Option<Duration> {
    let secs = time.as_secs_f64();
    (secs.abs() < 1e9 && secs >= 0.0).then(|| Duration::from_secs_f64(secs))
}

/// Converts a frame count to a duration at `sample_rate`.
#[must_use]
pub fn frames_to_duration(frames: u64, sample_rate: u32) -> Duration {
    if sample_rate == 0 {
        return Duration::ZERO;
    }
    let rate = u64::from(sample_rate);
    Duration::from_secs(frames / rate)
        + Duration::from_nanos((frames % rate) * 1_000_000_000 / rate)
}

fn open(path: &Path) -> Result<File> {
    File::open(path).map_err(|source| AudioError::Open {
        path: path.display().to_string(),
        source,
    })
}

fn extension(path: &Path) -> Option<String> {
    path.extension()
        .map(|e| e.to_string_lossy().to_ascii_lowercase())
}

/// Finds the demuxer for a source.
fn open_format(
    source: Box<dyn MediaSource>,
    extension: Option<&str>,
    mime_type: Option<&str>,
) -> Result<Box<dyn FormatReader>> {
    let mss = MediaSourceStream::new(source, Default::default());
    let mut hint = Hint::new();
    if let Some(ext) = extension {
        hint.with_extension(ext);
    }
    if let Some(mime) = mime_type {
        hint.mime_type(mime);
    }
    symphonia::default::get_probe()
        .probe(
            &hint,
            mss,
            FormatOptions::default(),
            MetadataOptions::default(),
        )
        .map_err(AudioError::from_symphonia)
}

/// How much of each source channel goes to the left and the right output.
///
/// More than two channels are mixed down as usual: the centre and the surrounds at -3 dB, without
/// the subwoofer channel, and everything scaled so that it cannot clip.
fn stereo_gains(channels: &Channels) -> Vec<[f32; 2]> {
    const LEFT: [f32; 2] = [1.0, 0.0];
    const RIGHT: [f32; 2] = [0.0, 1.0];
    const HALF: f32 = std::f32::consts::FRAC_1_SQRT_2;
    let left_side = Position::REAR_LEFT
        | Position::SIDE_LEFT
        | Position::FRONT_LEFT_CENTER
        | Position::FRONT_LEFT_WIDE
        | Position::TOP_FRONT_LEFT
        | Position::TOP_SIDE_LEFT
        | Position::TOP_REAR_LEFT
        | Position::BOTTOM_FRONT_LEFT;
    let right_side = Position::REAR_RIGHT
        | Position::SIDE_RIGHT
        | Position::FRONT_RIGHT_CENTER
        | Position::FRONT_RIGHT_WIDE
        | Position::TOP_FRONT_RIGHT
        | Position::TOP_SIDE_RIGHT
        | Position::TOP_REAR_RIGHT
        | Position::BOTTOM_FRONT_RIGHT;
    let mut gains: Vec<[f32; 2]> = match channels {
        _ if channels.count() <= 1 => return vec![[1.0, 1.0]],
        _ if channels.count() == 2 => return vec![LEFT, RIGHT],
        // Channels are stored in the order of their position bits.
        Channels::Positioned(positions) => positions
            .iter()
            .map(|p| match p {
                Position::FRONT_LEFT => LEFT,
                Position::FRONT_RIGHT => RIGHT,
                Position::LFE1 | Position::LFE2 => [0.0, 0.0],
                p if left_side.contains(p) => [HALF, 0.0],
                p if right_side.contains(p) => [0.0, HALF],
                _ => [HALF, HALF],
            })
            .collect(),
        // Nothing says what the channels are: play the first two.
        _ => {
            let mut gains = vec![[0.0, 0.0]; channels.count()];
            (gains[0], gains[1]) = (LEFT, RIGHT);
            gains
        }
    };
    let sum = |side: usize| gains.iter().map(|g| g[side]).sum::<f32>();
    let loudest = sum(0).max(sum(1)).max(1.0);
    for gain in gains.iter_mut().flatten() {
        *gain /= loudest;
    }
    gains
}

/// Appends interleaved audio with one channel per entry of `gains` (see [`stereo_gains`]) as
/// stereo, skipping the first `skip` frames.
///
/// Damaged files with floating-point samples can hold NaN, infinity and absurdly large numbers.
/// They become silence: a single one would stay in the equaliser's filters and mute the rest of
/// the track.
fn push_stereo(interleaved: &[f32], gains: &[[f32; 2]], skip: usize, out: &mut Vec<f32>) {
    let sane = |s: f32| if s.abs() < 1e9 { s } else { 0.0 };
    let frames = interleaved.chunks_exact(gains.len().max(1)).skip(skip);
    out.reserve(frames.len() * 2);
    for frame in frames {
        let [l, r] = match *frame {
            [mono] => [mono, mono],
            [l, r] => [l, r],
            _ => frame
                .iter()
                .zip(gains)
                .fold([0.0, 0.0], |[l, r], (s, g)| [l + s * g[0], r + s * g[1]]),
        };
        out.extend([sane(l), sane(r)]);
    }
}

/// Where an MPEG audio file says that it ends.
///
/// symphonia silences everything after that, but the length can be wrong: without a Xing or VBRI
/// header it is a guess from the first frames' bitrate, and in joined files the header gives the
/// first part's length only. Remove once symphonia fixes this: see `AGENTS.md`.
#[derive(Debug, Clone, Copy)]
struct MpegLength {
    /// Timestamp after the last frame, encoder padding included.
    end: i64,
    /// MPEG version, layer and sample rate of the first packet.
    kind: Option<[u8; 2]>,
}

impl MpegLength {
    /// Undoes the silencing of a packet after the end, if it is the same kind of audio as the
    /// rest: tags at the end of a file can look like a frame too.
    fn keep_audio_past_the_end(&mut self, packet: &mut Packet) {
        let [_, second, third, ..] = *packet.data else {
            return;
        };
        let kind = [second & 0b1111_1110, third & 0b0000_1100];
        if *self.kind.get_or_insert(kind) == kind && packet.pts.get() >= self.end {
            packet.trim_end = Ticks::ZERO;
        }
    }
}

/// Everything needed to decode one track.
struct TrackSetup {
    decoder: Box<dyn AudioDecoder>,
    track_id: u32,
    time_base: Option<TimeBase>,
    sample_rate: u32,
    channels: usize,
    duration: Option<Duration>,
    codec: String,
    mpeg: Option<MpegLength>,
}

impl TrackSetup {
    fn for_default_track(format: &dyn FormatReader) -> Result<Self> {
        let track = format
            .default_track(TrackType::Audio)
            .or_else(|| format.first_track_known_codec(TrackType::Audio))
            .ok_or_else(|| AudioError::Unsupported("no audio track".into()))?;
        let params = track
            .codec_params
            .as_ref()
            .and_then(|p| p.audio())
            .ok_or_else(|| AudioError::Unsupported("track has no audio parameters".into()))?;
        let decoder = symphonia::default::get_codecs()
            .make_audio_decoder(params, &AudioDecoderOptions::default())
            .map_err(AudioError::from_symphonia)?;
        let sample_rate = params.sample_rate.unwrap_or(44_100);
        let channels = params.channels.as_ref().map_or(2, |c| c.count().max(1));
        let duration = match (track.time_base, track.duration) {
            (Some(tb), Some(d)) => tb.calc_duration(d).and_then(time_to_duration),
            _ => track.num_frames.map(|n| frames_to_duration(n, sample_rate)),
        };
        // Matroska and WebM give the length of the file, not of its tracks.
        let media = format.media_info();
        let duration = duration.or_else(|| {
            let length = media.time_base?.calc_duration(media.duration?)?;
            time_to_duration(length)
        });
        let codec = decoder.codec_info().short_name.to_owned();
        let is_mpeg = [CODEC_ID_MP1, CODEC_ID_MP2, CODEC_ID_MP3].contains(&params.codec);
        let mpeg = track.num_frames.filter(|_| is_mpeg).map(|n| MpegLength {
            end: i64::try_from(n)
                .unwrap_or(i64::MAX)
                .saturating_add(track.padding.unwrap_or(0).into()),
            kind: None,
        });
        Ok(Self {
            decoder,
            track_id: track.id,
            time_base: track.time_base,
            sample_rate,
            channels,
            duration,
            codec,
            mpeg,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn invalid_samples_become_silence() {
        let mut out = Vec::new();
        push_stereo(
            &[0.5, f32::NAN, f32::INFINITY, -0.5, 1e30, 0.1],
            &[[1.0, 0.0], [0.0, 1.0]],
            0,
            &mut out,
        );
        assert_eq!(out, [0.5, 0.0, 0.0, -0.5, 0.0, 0.1]);
    }

    #[test]
    fn only_the_same_kind_of_mpeg_audio_counts_after_the_end() {
        let mut mpeg = MpegLength {
            end: 1_152,
            kind: None,
        };
        // Whether a packet with this header, silenced by symphonia, is heard after all.
        let mut heard = |pts: i64, header: [u8; 4]| {
            let (pts, dur) = (Timestamp::new(pts), Ticks::new(1_152));
            let mut packet = Packet::new(0, pts, dur, header.to_vec());
            packet.trim_end = dur;
            mpeg.keep_audio_past_the_end(&mut packet);
            packet.trim_end == Ticks::ZERO
        };
        let song = [0xff, 0xfb, 0x90, 0x00];
        assert!(!heard(0, song), "before the end, trimming is right");
        assert!(heard(1_152, song));
        assert!(heard(2_304, [0xff, 0xfa, 0xe0, 0x40]), "another bitrate");
        assert!(!heard(2_304, [0xff, 0xe3, 0x80, 0xc0]), "MPEG 2.5: a tag");
    }

    #[test]
    fn unlabelled_channels_play_the_first_two() {
        let gains = stereo_gains(&Channels::Discrete(4));
        assert_eq!(gains, [[1.0, 0.0], [0.0, 1.0], [0.0, 0.0], [0.0, 0.0]]);
    }
}
