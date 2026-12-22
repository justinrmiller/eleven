//! A silent output that consumes audio on its own thread.
//!
//! Used when no sound card is available (headless machines, CI) and by the test-suite, where
//! `realtime: false` lets a one-second clip "play" in a few milliseconds.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::{Opened, Output, Pipes, Shared};
use crate::decoder::frames_to_duration;

/// How far behind its schedule the real-time output may fall (e.g. after a system suspend)
/// before it starts a new schedule instead of rendering in a burst to catch up.
const MAX_LAG: Duration = Duration::from_millis(100);

/// Times real-time blocks against a fixed schedule, so the time spent rendering and the
/// overshoot of each sleep don't add up: a fixed sleep per block played about 2 % slow.
#[derive(Debug)]
struct Pacer {
    start: Instant,
    frames: u64,
    rate: u32,
}

impl Pacer {
    fn new(now: Instant, rate: u32) -> Self {
        Self {
            start: now,
            frames: 0,
            rate,
        }
    }

    /// Records a block of `frames` rendered at `now`; returns how long to wait for the next.
    fn wait_after(&mut self, frames: u64, now: Instant) -> Duration {
        self.frames += frames;
        let due = self.start + frames_to_duration(self.frames, self.rate);
        if let Some(wait) = due.checked_duration_since(now) {
            wait
        } else {
            if now.duration_since(due) > MAX_LAG {
                *self = Self::new(now, self.rate);
            }
            Duration::ZERO
        }
    }
}

/// The null output; stops its thread when dropped.
pub struct NullOutput {
    sample_rate: u32,
    realtime: bool,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl NullOutput {
    /// Starts the null output and returns it with the producer and visualiser ends.
    #[must_use]
    pub fn open(sample_rate: u32, realtime: bool, shared: Arc<Shared>) -> Opened {
        let sample_rate = sample_rate.max(1_000);
        let Pipes {
            producer,
            mut renderer,
            vis,
        } = Pipes::new(shared, sample_rate);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_flag = Arc::clone(&stop);
        // 10 ms blocks when pacing like a device, larger blocks when running flat out.
        let block_frames = if realtime {
            (sample_rate / 100) as usize
        } else {
            4_096
        };
        let thread = std::thread::Builder::new()
            .name("eleven-null-output".into())
            .spawn(move || {
                let mut buf = vec![0.0f32; block_frames * 2];
                let mut pacer = Pacer::new(Instant::now(), sample_rate);
                while !stop_flag.load(Ordering::Relaxed) {
                    renderer.render(&mut buf, 2);
                    let wait = if realtime {
                        pacer.wait_after(block_frames as u64, Instant::now())
                    } else {
                        Duration::from_micros(100)
                    };
                    std::thread::sleep(wait);
                }
            })
            .ok();
        let output = Self {
            sample_rate,
            realtime,
            stop,
            thread,
        };
        (Box::new(output), producer, vis)
    }
}

impl Output for NullOutput {
    fn sample_rate(&self) -> u32 {
        self.sample_rate
    }

    fn name(&self) -> String {
        if self.realtime {
            "Silent output".to_owned()
        } else {
            "Null output (fast)".to_owned()
        }
    }
}

impl Drop for NullOutput {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumes_pushed_audio() {
        let shared = Arc::new(Shared::default());
        let (out, mut producer, mut vis) = NullOutput::open(8_000, false, Arc::clone(&shared));
        assert_eq!(out.sample_rate(), 8_000);
        assert!(out.name().contains("Null"));
        for _ in 0..1_000 {
            producer.push(0.25).unwrap();
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        while shared.frames_played() < 500 && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(1));
        }
        assert_eq!(shared.frames_played(), 500);
        assert!(vis.pop().is_ok());
        drop(out);
    }

    #[test]
    fn realtime_pacing_does_not_accumulate_sleep_overshoot() {
        let t0 = Instant::now();
        let ms = Duration::from_millis;
        let mut pacer = Pacer::new(t0, 1_000);
        // Each 10-frame block lasts 10 ms. Every sleep overshoots by 1 ms, yet each block is
        // still due on the 10 ms grid.
        let mut now = t0;
        for block in 1..=100u32 {
            let wait = pacer.wait_after(10, now);
            assert_eq!(now + wait, t0 + ms(10) * block, "block {block}");
            now += wait + ms(1);
        }
        // Behind schedule but within MAX_LAG: no wait, so it catches up.
        let due = t0 + ms(1_010);
        assert_eq!(pacer.wait_after(10, due + ms(50)), Duration::ZERO);
        // Far behind (a suspend): a new schedule starts instead of a burst of catching up.
        let late = t0 + ms(5_000);
        assert_eq!(pacer.wait_after(10, late), Duration::ZERO);
        assert_eq!(pacer.wait_after(10, late), ms(10));
    }

    #[test]
    fn realtime_mode_names_itself() {
        let shared = Arc::new(Shared::default());
        let (out, _p, _v) = NullOutput::open(10, true, shared);
        assert_eq!(
            out.sample_rate(),
            1_000,
            "rates are clamped to something sane"
        );
        assert_eq!(out.name(), "Silent output");
    }
}
