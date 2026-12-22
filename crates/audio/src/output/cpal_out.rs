//! Sound-card output via cpal.
//!
//! The cpal stream is created and owned by a dedicated thread, so the (platform-dependent,
//! sometimes `!Send`) stream object never crosses threads. Dropping [`CpalOutput`] stops it.

use std::sync::Arc;
use std::sync::mpsc;
use std::thread::JoinHandle;

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::{FromSample, SampleFormat, SizedSample, StreamConfig};

use super::{Opened, Output, Pipes, Renderer, Shared};
use crate::error::{AudioError, Result};

/// A running cpal output stream.
pub struct CpalOutput {
    sample_rate: u32,
    name: String,
    stop: Option<mpsc::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

type OpenResult = Result<(u32, String, rtrb::Producer<f32>, rtrb::Consumer<f32>)>;

impl CpalOutput {
    /// Opens `device_name` (or the default device) and starts streaming.
    ///
    /// # Errors
    /// Fails if no device is available or the stream cannot be built.
    pub fn open(device_name: Option<&str>, shared: Arc<Shared>) -> Result<Opened> {
        let (result_tx, result_rx) = mpsc::channel::<OpenResult>();
        let (stop_tx, stop_rx) = mpsc::channel::<()>();
        let wanted = device_name.map(str::to_owned);
        let thread = std::thread::Builder::new()
            .name("eleven-cpal-output".into())
            .spawn(move || {
                match start_stream(wanted.as_deref(), shared) {
                    Ok((stream, rate, name, producer, vis)) => {
                        let _ = result_tx.send(Ok((rate, name, producer, vis)));
                        // Keep the stream alive until asked to stop (or the owner is dropped).
                        let _ = stop_rx.recv();
                        drop(stream);
                    }
                    Err(e) => {
                        let _ = result_tx.send(Err(e));
                    }
                }
            })
            .map_err(|e| AudioError::Device(format!("cannot spawn output thread: {e}")))?;
        let (sample_rate, name, producer, vis) = result_rx
            .recv()
            .map_err(|_| AudioError::Device("output thread exited".into()))??;
        let output = Self {
            sample_rate,
            name,
            stop: Some(stop_tx),
            thread: Some(thread),
        };
        Ok((Box::new(output), producer, vis))
    }
}

impl Output for CpalOutput {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn name(&self) -> String {
        self.name.clone()
    }
}

impl Drop for CpalOutput {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// Names of the available output devices on the default host.
#[must_use]
pub fn list_devices() -> Vec<String> {
    let host = cpal::default_host();
    host.output_devices()
        .map(|devices| {
            devices
                .filter_map(|d| d.description().ok().map(|desc| desc.name().to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

type Started = (
    cpal::Stream,
    u32,
    String,
    rtrb::Producer<f32>,
    rtrb::Consumer<f32>,
);

fn start_stream(device_name: Option<&str>, shared: Arc<Shared>) -> Result<Started> {
    let host = cpal::default_host();
    let device = match device_name {
        Some(wanted) => host
            .output_devices()
            .map_err(|e| AudioError::Device(e.to_string()))?
            .find(|d| d.description().is_ok_and(|desc| desc.name() == wanted))
            .or_else(|| host.default_output_device()),
        None => host.default_output_device(),
    }
    .ok_or_else(|| AudioError::Device("no output device available".into()))?;
    let name = device
        .description()
        .map_or_else(|_| "Unknown device".to_owned(), |d| d.name().to_owned());
    let supported = device
        .default_output_config()
        .map_err(|e| AudioError::Device(e.to_string()))?;
    let format = supported.sample_format();
    let config: StreamConfig = supported.into();
    let rate = config.sample_rate;
    let on_error = error_handler(Arc::clone(&shared));
    let Pipes {
        producer,
        renderer,
        vis,
    } = Pipes::new(shared, rate);
    let stream = match format {
        SampleFormat::F32 => build_f32(&device, config, renderer, on_error),
        SampleFormat::I16 => build::<i16>(&device, config, renderer, on_error),
        SampleFormat::U16 => build::<u16>(&device, config, renderer, on_error),
        // 24-bit USB sound cards, when chosen by name.
        SampleFormat::I24 => build::<cpal::I24>(&device, config, renderer, on_error),
        SampleFormat::U24 => build::<cpal::U24>(&device, config, renderer, on_error),
        SampleFormat::I32 => build::<i32>(&device, config, renderer, on_error),
        SampleFormat::U32 => build::<u32>(&device, config, renderer, on_error),
        SampleFormat::F64 => build::<f64>(&device, config, renderer, on_error),
        SampleFormat::I8 => build::<i8>(&device, config, renderer, on_error),
        SampleFormat::U8 => build::<u8>(&device, config, renderer, on_error),
        other => Err(AudioError::Device(format!(
            "unsupported sample format {other}"
        ))),
    }?;
    stream
        .play()
        .map_err(|e| AudioError::Device(e.to_string()))?;
    Ok((stream, rate, name, producer, vis))
}

/// Whether a stream error means the stream is gone for good (it stops calling back).
fn is_fatal(kind: cpal::ErrorKind) -> bool {
    matches!(
        kind,
        cpal::ErrorKind::DeviceNotAvailable
            | cpal::ErrorKind::StreamInvalidated
            | cpal::ErrorKind::HostUnavailable
    )
}

/// The stream error callback: logs, and asks the engine to reopen the output when the
/// device went away (e.g. headphones unplugged), instead of waiting on a dead stream.
fn error_handler(shared: Arc<Shared>) -> impl FnMut(cpal::Error) + Send + 'static {
    move |err: cpal::Error| {
        log::warn!("audio stream error: {err}");
        if is_fatal(err.kind()) {
            shared.report_stream_lost();
        }
    }
}

fn build_f32(
    device: &cpal::Device,
    config: StreamConfig,
    mut renderer: Renderer,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream> {
    let channels = usize::from(config.channels);
    device
        .build_output_stream(
            config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| renderer.render(data, channels),
            on_error,
            None,
        )
        .map_err(|e| AudioError::Device(e.to_string()))
}

/// Converts a sample for the device. Decoded audio can go beyond full scale, where the conversion
/// to 24 bits wraps around: the loudest peaks would come out as pops. See `AGENTS.md`.
fn to_device<T: FromSample<f32>>(sample: f32) -> T {
    T::from_sample_(sample.clamp(-1.0, 1.0_f32.next_down()))
}

fn build<T>(
    device: &cpal::Device,
    config: StreamConfig,
    mut renderer: Renderer,
    on_error: impl FnMut(cpal::Error) + Send + 'static,
) -> Result<cpal::Stream>
where
    T: SizedSample + FromSample<f32>,
{
    let channels = usize::from(config.channels);
    let mut scratch: Vec<f32> = Vec::new();
    device
        .build_output_stream(
            config,
            move |data: &mut [T], _: &cpal::OutputCallbackInfo| {
                if scratch.len() != data.len() {
                    scratch.resize(data.len(), 0.0);
                }
                renderer.render(&mut scratch, channels);
                for (d, s) in data.iter_mut().zip(&scratch) {
                    *d = to_device(*s);
                }
            },
            on_error,
            None,
        )
        .map_err(|e| AudioError::Device(e.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn peaks_beyond_full_scale_do_not_wrap_around() {
        for (sample, top) in [(1.0f32, 8_388_607), (1.2, 8_388_607), (-1.2, -8_388_608)] {
            assert_eq!(to_device::<cpal::I24>(sample).inner(), top, "{sample}");
            assert_eq!(
                to_device::<cpal::U24>(sample).inner(),
                top + 8_388_608,
                "{sample}"
            );
        }
        assert_eq!(to_device::<i16>(1.2), i16::MAX);
        assert_eq!(to_device::<i16>(-1.2), i16::MIN);
        assert_eq!(to_device::<u8>(0.0), 128);
    }
}
