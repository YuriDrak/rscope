//! Built-in multichannel test signal, exposed as the "test:signal" device.
//!
//! Lets the app (and the benchmarks) run without any audio hardware. The
//! generator thread paces itself with `sleep` and feeds the same
//! [`InputProcessor`] as a real input callback.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use super::callback::InputProcessor;

pub const TEST_DEVICE_ID: &str = "test:signal";
pub const TEST_CHANNELS: u16 = 8;

/// Deterministic synthetic signals, one per channel:
/// 0: 440 Hz sine, 1: 660 Hz sine (3:2 Lissajous with 0), 2: 220 Hz square,
/// 3: 110 Hz saw with 0.3 DC offset, 4: white noise, 5: 1 kHz AM by 3 Hz,
/// 6: 50-2000 Hz chirp, 7: 25 Hz pulse train.
pub struct Generator {
    sr: f32,
    ch: usize,
    n: u64,
    rng: u32,
}

impl Generator {
    pub fn new(sample_rate: u32, channels: usize) -> Self {
        Self {
            sr: sample_rate as f32,
            ch: channels.max(1),
            n: 0,
            rng: 0x1234_5678,
        }
    }

    pub fn fill(&mut self, out: &mut [f32]) {
        use std::f64::consts::TAU;
        let sr = self.sr as f64;
        for frame in out.chunks_exact_mut(self.ch) {
            let t = self.n as f64 / sr;
            for (c, s) in frame.iter_mut().enumerate() {
                *s = match c % 8 {
                    0 => (TAU * 440.0 * t).sin() * 0.8,
                    1 => (TAU * 660.0 * t).sin() * 0.8,
                    2 => {
                        if (t * 220.0).fract() < 0.5 {
                            0.6
                        } else {
                            -0.6
                        }
                    }
                    3 => 0.3 + ((t * 110.0).fract() * 2.0 - 1.0) * 0.5,
                    4 => {
                        // xorshift32
                        self.rng ^= self.rng << 13;
                        self.rng ^= self.rng >> 17;
                        self.rng ^= self.rng << 5;
                        (self.rng as f64 / u32::MAX as f64 * 2.0 - 1.0) * 0.3
                    }
                    5 => (TAU * 1000.0 * t).sin() * (0.5 + 0.4 * (TAU * 3.0 * t).sin()),
                    6 => {
                        let period = 2.0;
                        let tt = t % period;
                        let k = (2000.0 - 50.0) / period;
                        (TAU * (50.0 * tt + 0.5 * k * tt * tt)).sin() * 0.7
                    }
                    _ => {
                        if (t * 25.0).fract() < 0.02 {
                            0.9
                        } else {
                            0.0
                        }
                    }
                } as f32;
            }
            self.n += 1;
        }
    }
}

pub struct TestStream {
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl TestStream {
    pub fn start(sample_rate: u32, channels: usize, block: usize, mut proc: InputProcessor) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = stop.clone();
        let handle = std::thread::Builder::new()
            .name("rscope-testsignal".into())
            .spawn(move || {
                let mut gen_ = Generator::new(sample_rate, channels);
                let mut buf = vec![0.0f32; block * channels];
                let period = Duration::from_secs_f64(block as f64 / sample_rate as f64);
                let mut next = Instant::now();
                while !stop2.load(Ordering::Relaxed) {
                    gen_.fill(&mut buf);
                    proc.process(&buf);
                    next += period;
                    let now = Instant::now();
                    if next > now {
                        std::thread::sleep(next - now);
                    } else if now - next > Duration::from_millis(200) {
                        next = now; // fell far behind (e.g. suspended): resync
                    }
                }
            })
            .expect("spawn test signal thread");
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

impl Drop for TestStream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
