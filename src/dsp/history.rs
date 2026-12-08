//! Multichannel sample history.
//!
//! The render thread drains the lock-free ring coming from the audio callback
//! into this planar circular buffer. Each channel is stored contiguously so a
//! scope that reads one channel walks memory linearly. Positions are absolute
//! frame counts (`u64`), so there is no ambiguity when the buffer wraps.

/// Planar circular buffer of `f32` frames, capacity rounded up to a power of two.
pub struct History {
    channels: usize,
    cap: usize,
    mask: usize,
    data: Vec<f32>,
    written: u64,
}

impl History {
    /// Allocates the whole buffer once. `min_frames` is rounded up to a power of two.
    pub fn new(channels: usize, min_frames: usize) -> Self {
        let channels = channels.max(1);
        let cap = min_frames.max(1024).next_power_of_two();
        Self {
            channels,
            cap,
            mask: cap - 1,
            data: vec![0.0; cap * channels],
            written: 0,
        }
    }

    pub fn channels(&self) -> usize {
        self.channels
    }

    pub fn capacity(&self) -> usize {
        self.cap
    }

    /// Total number of frames ever written (absolute position of the next frame).
    pub fn written(&self) -> u64 {
        self.written
    }

    /// Absolute position of the oldest frame still stored.
    pub fn oldest(&self) -> u64 {
        self.written.saturating_sub(self.cap as u64)
    }

    pub fn clear(&mut self) {
        self.data.fill(0.0);
        self.written = 0;
    }

    /// Appends interleaved frames. A trailing partial frame is ignored.
    pub fn push_interleaved(&mut self, data: &[f32]) {
        let ch = self.channels;
        let frames = data.len() / ch;
        let mut pos = (self.written as usize) & self.mask;
        for frame in data.chunks_exact(ch).take(frames) {
            for (c, &s) in frame.iter().enumerate() {
                // SAFETY-free indexing: c < ch and pos < cap.
                self.data[c * self.cap + pos] = s;
            }
            pos = (pos + 1) & self.mask;
        }
        self.written += frames as u64;
    }

    /// Value of one sample, or 0.0 if it is not (or no longer) stored.
    #[inline]
    pub fn get(&self, ch: usize, abs: u64) -> f32 {
        if ch >= self.channels || abs >= self.written || abs < self.oldest() {
            return 0.0;
        }
        self.data[ch * self.cap + (abs as usize & self.mask)]
    }

    /// Copies `out.len()` frames of channel `ch` starting at absolute frame `start`.
    /// Frames that are not stored are written as 0.0.
    pub fn copy_channel(&self, ch: usize, start: u64, out: &mut [f32]) {
        if ch >= self.channels {
            out.fill(0.0);
            return;
        }
        let lo = self.oldest();
        let hi = self.written;
        let base = &self.data[ch * self.cap..(ch + 1) * self.cap];
        let mut i = 0usize;
        let n = out.len();
        while i < n {
            let abs = start + i as u64;
            if abs < lo || abs >= hi {
                out[i] = 0.0;
                i += 1;
                continue;
            }
            // Copy the longest run that is valid and does not wrap.
            let idx = abs as usize & self.mask;
            let run = (n - i).min(self.cap - idx).min((hi - abs) as usize);
            out[i..i + run].copy_from_slice(&base[idx..idx + run]);
            i += run;
        }
    }

    /// Averages the channels selected by `mask` (bit n = channel n) into `out`.
    pub fn copy_mix(&self, mask: u64, start: u64, out: &mut [f32]) {
        let chans: u32 = (0..self.channels.min(64)).filter(|c| mask & (1u64 << c) != 0).count() as u32;
        out.fill(0.0);
        if chans == 0 {
            return;
        }
        let g = 1.0 / chans as f32;
        let lo = self.oldest();
        let hi = self.written;
        for c in 0..self.channels.min(64) {
            if mask & (1u64 << c) == 0 {
                continue;
            }
            let base = &self.data[c * self.cap..(c + 1) * self.cap];
            for (i, o) in out.iter_mut().enumerate() {
                let abs = start + i as u64;
                if abs >= lo && abs < hi {
                    *o += base[abs as usize & self.mask] * g;
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_and_read_back_with_wrap() {
        let mut h = History::new(2, 1024);
        assert_eq!(h.capacity(), 1024);
        let mut frame = Vec::new();
        for i in 0..3000u32 {
            frame.push(i as f32);
            frame.push(-(i as f32));
        }
        h.push_interleaved(&frame);
        assert_eq!(h.written(), 3000);
        assert_eq!(h.oldest(), 3000 - 1024);
        let mut out = vec![0.0; 10];
        h.copy_channel(0, 2990, &mut out);
        assert_eq!(out, (2990..3000).map(|v| v as f32).collect::<Vec<_>>());
        h.copy_channel(1, 2990, &mut out);
        assert_eq!(out[0], -2990.0);
        // Data older than the capacity reads as zero.
        h.copy_channel(0, 0, &mut out);
        assert!(out.iter().all(|&v| v == 0.0));
        // Reading across the wrap point.
        let start = 2048 - 5;
        h.copy_channel(0, start, &mut out);
        assert_eq!(out[0], start as f32);
        assert_eq!(out[9], (start + 9) as f32);
    }

    #[test]
    fn mix_averages_channels() {
        let mut h = History::new(3, 1024);
        h.push_interleaved(&[1.0, 3.0, 100.0, 1.0, 3.0, 100.0]);
        let mut out = [0.0; 2];
        h.copy_mix(0b011, 0, &mut out);
        assert_eq!(out, [2.0, 2.0]);
    }
}
