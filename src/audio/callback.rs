//! Real-time side: code that runs inside the audio callbacks.
//!
//! Rules followed here: no locks, no allocation, no syscalls, no logging.
//! Communication is through `rtrb` wait-free SPSC rings and atomics only.

use std::sync::Arc;
use std::sync::atomic::Ordering::Relaxed;

use cpal::{FromSample, InputCallbackInfo, OutputCallbackInfo, Sample};

use super::AudioStats;

/// Maximum output channels for the pass-through map.
pub const MAX_OUT_CHANNELS: usize = 32;

/// Owned by the input callback (or the test generator thread).
pub struct InputProcessor {
    pub(crate) scope_tx: rtrb::Producer<f32>,
    pub(crate) out_tx: Option<rtrb::Producer<f32>>,
    pub(crate) in_ch: usize,
    pub(crate) out_ch: usize,
    /// For each output channel, the input channel it carries (-1 = silent).
    pub(crate) map: [i16; MAX_OUT_CHANNELS],
    pub(crate) stats: Arc<AudioStats>,
}

impl InputProcessor {
    /// `map[o]` = input channel played on output channel `o` (-1 = silence).
    pub fn new(
        scope_tx: rtrb::Producer<f32>,
        out_tx: Option<rtrb::Producer<f32>>,
        in_ch: usize,
        out_ch: usize,
        map: &[i16],
        stats: Arc<AudioStats>,
    ) -> Self {
        let mut m = [-1i16; MAX_OUT_CHANNELS];
        for (d, s) in m.iter_mut().zip(map) {
            *d = *s;
        }
        Self {
            scope_tx,
            out_tx,
            in_ch: in_ch.max(1),
            out_ch: out_ch.max(1),
            map: m,
            stats,
        }
    }

    /// Handles one interleaved input buffer.
    #[inline]
    pub fn process<T>(&mut self, data: &[T])
    where
        T: Sample,
        f32: FromSample<T>,
    {
        let ch = self.in_ch;
        let frames = data.len() / ch;
        let st = &*self.stats;
        st.callbacks.fetch_add(1, Relaxed);
        st.in_frames.fetch_add(frames as u64, Relaxed);
        st.last_in_block.store(frames as u32, Relaxed);

        // 1. Scope ring. Only whole frames are written so the reader stays aligned.
        let fit = (self.scope_tx.slots() / ch).min(frames);
        if fit < frames {
            st.overruns.fetch_add(1, Relaxed);
        }
        if fit > 0
            && let Ok(chunk) = self.scope_tx.write_chunk_uninit(fit * ch)
        {
            chunk.fill_from_iter(data[..fit * ch].iter().map(|s| f32::from_sample(*s)));
        }

        // 2. Pass-through ring, remapping channels.
        if let Some(out) = self.out_tx.as_mut() {
            let och = self.out_ch;
            let fit = (out.slots() / och).min(frames);
            if fit < frames {
                st.pt_overruns.fetch_add(1, Relaxed);
            }
            if fit > 0
                && let Ok(chunk) = out.write_chunk_uninit(fit * och)
            {
                let map = &self.map;
                let iter = (0..fit).flat_map(move |f| {
                    (0..och).map(move |o| {
                        let src = map[o];
                        if src >= 0 && (src as usize) < ch {
                            f32::from_sample(data[f * ch + src as usize])
                        } else {
                            0.0
                        }
                    })
                });
                chunk.fill_from_iter(iter);
            }
        }
    }

    pub fn note_timestamp(&self, info: &InputCallbackInfo) {
        let ts = info.timestamp();
        if let Some(d) = ts.callback.checked_duration_since(ts.capture) {
            self.stats
                .in_latency_us
                .store(d.as_micros().min(u32::MAX as u128) as u32, Relaxed);
        }
    }
}

/// Owned by the output callback.
pub struct OutputProcessor {
    pub(crate) rx: rtrb::Consumer<f32>,
    pub(crate) ch: usize,
    /// Target ring fill in frames before playback (re)starts.
    pub(crate) target: usize,
    pub(crate) primed: bool,
    pub(crate) stats: Arc<AudioStats>,
}

impl OutputProcessor {
    pub fn new(rx: rtrb::Consumer<f32>, ch: usize, target_frames: usize, stats: Arc<AudioStats>) -> Self {
        Self {
            rx,
            ch: ch.max(1),
            target: target_frames,
            primed: false,
            stats,
        }
    }

    #[inline]
    pub fn process<T>(&mut self, data: &mut [T], info: &OutputCallbackInfo)
    where
        T: Sample + FromSample<f32>,
    {
        let st = &*self.stats;
        let ts = info.timestamp();
        if let Some(d) = ts.playback.checked_duration_since(ts.callback) {
            st.out_latency_us
                .store(d.as_micros().min(u32::MAX as u128) as u32, Relaxed);
        }
        let ch = self.ch;
        let frames = data.len() / ch;
        st.last_out_block.store(frames as u32, Relaxed);
        let avail = self.rx.slots() / ch;
        st.pt_fill.store(avail as u32, Relaxed);

        if !self.primed {
            if avail >= self.target {
                self.primed = true;
            } else {
                data.fill(T::EQUILIBRIUM);
                return;
            }
        }

        // Clock drift between input and output devices: if the ring grows well past the
        // target, drop the excess so latency stays bounded.
        let high = self.target * 2 + frames;
        if avail > high {
            let drop = (avail - self.target) * ch;
            if let Ok(chunk) = self.rx.read_chunk(drop) {
                chunk.commit_all();
            }
            st.drift_drops.fetch_add(1, Relaxed);
        }

        let avail = self.rx.slots() / ch;
        let n = avail.min(frames) * ch;
        if let Ok(chunk) = self.rx.read_chunk(n) {
            let (a, b) = chunk.as_slices();
            for (d, s) in data.iter_mut().zip(a.iter().chain(b.iter())) {
                *d = T::from_sample(*s);
            }
            chunk.commit_all();
        }
        if n < data.len() {
            data[n..].fill(T::EQUILIBRIUM);
            st.underruns.fetch_add(1, Relaxed);
            // Re-prime so we do not crackle on every block when the input stalls.
            self.primed = false;
        }
    }
}
