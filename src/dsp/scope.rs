//! Per-scope acquisition: picks the window to show from the history,
//! applies coupling and the trigger, and holds the result for rendering.
//!
//! All buffers are owned by [`ScopeState`] and only grow; once the time base
//! has been used, a frame performs no heap allocation.

use crate::config::{MAX_TRACES, Mode, ScopeConfig, Source};
use crate::dsp::coupling::{self, Coupling};
use crate::dsp::history::History;
use crate::dsp::trigger::{self, TriggerMode, TriggerParams};

/// Extra samples kept on each side of the window for interpolation.
pub const MARGIN: usize = 4;
/// In Auto mode, free-run after this long without a trigger.
const AUTO_TIMEOUT_S: f32 = 0.1;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TraceSel {
    Channel(usize),
    Mix(u64),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrigStatus {
    /// Window aligned on a trigger event.
    Triggered,
    /// Auto mode free-running (no trigger found).
    Auto,
    /// Normal mode waiting for a trigger (showing the last capture).
    Waiting,
    /// Single mode armed, waiting.
    Armed,
    /// Single capture done, or frozen.
    Stopped,
}

impl TrigStatus {
    pub fn label(self) -> &'static str {
        match self {
            TrigStatus::Triggered => "TRIG'D",
            TrigStatus::Auto => "AUTO",
            TrigStatus::Waiting => "WAIT",
            TrigStatus::Armed => "ARMED",
            TrigStatus::Stopped => "STOP",
        }
    }
}

/// Resolves the traces a scope shows, in order.
pub fn traces_for(cfg: &ScopeConfig, channels: usize, out: &mut [TraceSel; MAX_TRACES]) -> usize {
    let ch = |c: u16| TraceSel::Channel((c as usize).min(channels.saturating_sub(1)));
    match (cfg.mode, cfg.source) {
        (Mode::Overlay, _) => {
            let mut n = 0;
            for c in 0..channels.min(64) {
                if cfg.overlay_mask & (1 << c) != 0 && n < MAX_TRACES {
                    out[n] = TraceSel::Channel(c);
                    n += 1;
                }
            }
            if n == 0 {
                out[0] = TraceSel::Channel(0);
                n = 1;
            }
            n
        }
        (Mode::XY, Source::Pair(a, b)) | (Mode::YT, Source::Pair(a, b)) => {
            out[0] = ch(a);
            out[1] = ch(b);
            2
        }
        (Mode::XY, Source::Channel(c)) => {
            // XY of a single channel: plot it against itself delayed by nothing (a diagonal line).
            out[0] = ch(c);
            out[1] = ch(c);
            2
        }
        (Mode::XY, Source::Mix(m)) => {
            out[0] = TraceSel::Mix(m);
            out[1] = TraceSel::Mix(m);
            2
        }
        (Mode::YT, Source::Channel(c)) => {
            out[0] = ch(c);
            1
        }
        (Mode::YT, Source::Mix(m)) => {
            out[0] = TraceSel::Mix(m);
            1
        }
    }
}

pub struct ScopeState {
    /// Display data per trace: `MARGIN + window + MARGIN + 1` samples.
    pub traces: Vec<Vec<f32>>,
    pub n_traces: usize,
    pub sel: [TraceSel; MAX_TRACES],
    /// Window length in frames.
    pub window: usize,
    /// Fractional offset of the window start (sub-sample trigger alignment).
    pub frac: f64,
    pub status: TrigStatus,
    /// Incremented each time the display data changes.
    pub generation: u64,
    /// Peak-to-peak and RMS of the first trace in the window.
    pub pk_pk: f32,
    pub rms: f32,
    /// Estimated frequency of the trigger trace (Hz), 0 if unknown.
    pub freq: f32,
    last_trigger: f64,
    last_update: u64,
    single_done: bool,
    scratch: Vec<f32>,
}

impl Default for ScopeState {
    fn default() -> Self {
        Self::new()
    }
}

impl ScopeState {
    pub fn new() -> Self {
        Self {
            traces: (0..MAX_TRACES).map(|_| Vec::new()).collect(),
            n_traces: 0,
            sel: [TraceSel::Channel(0); MAX_TRACES],
            window: 0,
            frac: 0.0,
            status: TrigStatus::Auto,
            generation: 0,
            pk_pk: 0.0,
            rms: 0.0,
            freq: 0.0,
            last_trigger: f64::MIN,
            last_update: 0,
            single_done: false,
            scratch: Vec::new(),
        }
    }

    /// Re-arms Single mode.
    pub fn arm(&mut self) {
        self.single_done = false;
        self.last_trigger = f64::MIN;
    }

    pub fn reset(&mut self) {
        self.arm();
        self.last_update = 0;
        for t in &mut self.traces {
            t.clear();
        }
        self.n_traces = 0;
        self.generation += 1;
    }

    /// Window length in frames for a configuration.
    pub fn window_frames(cfg: &ScopeConfig, sample_rate: f32, hist_cap: usize) -> usize {
        let n = (cfg.time_per_div as f64 * 10.0 * sample_rate as f64).round() as usize;
        n.clamp(8, (hist_cap / 3).max(8))
    }

    /// Updates the display data.
    ///
    /// * `end` – absolute frame just past the newest sample to consider
    ///   (history `written()` minus the visual delay).
    /// * `hold` – global freeze: keep showing what we have.
    pub fn process(&mut self, hist: &History, cfg: &ScopeConfig, sample_rate: f32, end: u64, hold: bool) {
        let mut sel = [TraceSel::Channel(0); MAX_TRACES];
        let n_traces = traces_for(cfg, hist.channels(), &mut sel);
        let window = Self::window_frames(cfg, sample_rate, hist.capacity());
        let layout_changed = n_traces != self.n_traces || sel != self.sel || window != self.window;

        if hold && !layout_changed {
            self.status = TrigStatus::Stopped;
            return;
        }
        if cfg.trigger.mode == TriggerMode::Single && self.single_done && !layout_changed {
            self.status = TrigStatus::Stopped;
            return;
        }
        if layout_changed {
            self.sel = sel;
            self.n_traces = n_traces;
            self.window = window;
            self.last_trigger = f64::MIN;
        }

        let sr = sample_rate.max(1.0);
        let preroll = match cfg.coupling {
            Coupling::Ac => coupling::ac_preroll(sr, cfg.ac_cutoff_hz).min(hist.capacity() / 4),
            Coupling::Dc => 0,
        };
        let total = window + 2 * MARGIN + 1;
        let oldest = hist.oldest() + preroll as u64;
        if end < oldest + total as u64 {
            // Not enough data yet.
            self.status = TrigStatus::Waiting;
            return;
        }

        // XY mode and free-running: newest complete window.
        let free_start = end - total as u64;

        let triggered = if cfg.mode == Mode::XY {
            None
        } else {
            self.find_trigger(hist, cfg, sr, end, oldest, window, preroll)
        };

        match triggered {
            Some(t_abs) => {
                let start = t_abs - (window as f64 * cfg.trigger.position as f64);
                let base = start.floor();
                self.frac = start - base;
                let first = base as u64 - MARGIN as u64;
                self.fill_traces(hist, cfg, sr, first, total, preroll);
                self.last_trigger = t_abs;
                self.last_update = end;
                self.status = TrigStatus::Triggered;
                if cfg.trigger.mode == TriggerMode::Single {
                    self.single_done = true;
                }
            }
            None => {
                let timed_out = end.saturating_sub(self.last_update) as f32 > AUTO_TIMEOUT_S * sr;
                let free_run = cfg.mode == Mode::XY
                    || (cfg.trigger.mode == TriggerMode::Auto && timed_out)
                    || self.traces[0].is_empty() && cfg.trigger.mode == TriggerMode::Auto;
                if free_run {
                    self.frac = 0.0;
                    self.fill_traces(hist, cfg, sr, free_start, total, preroll);
                    self.status = if cfg.mode == Mode::XY {
                        TrigStatus::Triggered
                    } else {
                        TrigStatus::Auto
                    };
                    if cfg.mode == Mode::XY {
                        self.last_update = end;
                    }
                } else {
                    self.status = match cfg.trigger.mode {
                        TriggerMode::Single => TrigStatus::Armed,
                        TriggerMode::Normal => TrigStatus::Waiting,
                        TriggerMode::Auto => self.status,
                    };
                }
            }
        }
    }

    /// Searches for the most recent valid trigger. Returns its absolute position.
    #[allow(clippy::too_many_arguments)]
    fn find_trigger(
        &mut self,
        hist: &History,
        cfg: &ScopeConfig,
        sr: f32,
        end: u64,
        oldest: u64,
        window: usize,
        preroll: usize,
    ) -> Option<f64> {
        let tc = &cfg.trigger;
        let pre = (window as f64 * tc.position as f64).ceil() as u64;
        let post = window as u64 - pre.min(window as u64);
        // Latest trigger position that still has a full window (+ margins) after it.
        let search_end = end.checked_sub(post + MARGIN as u64 + 1)?;
        // Search back one window (at least 50 ms so low frequencies still trigger).
        let span = (window as u64).max((sr * 0.05) as u64);
        let min_start = oldest + pre + MARGIN as u64 + 1;
        let holdoff = (tc.holdoff_ms * 0.001 * sr) as f64;
        let after_last = if self.last_trigger > 0.0 {
            (self.last_trigger + holdoff).ceil() as u64
        } else {
            0
        };
        let search_start = search_end.saturating_sub(span).max(min_start).max(after_last);
        if search_start + 2 >= search_end {
            return None;
        }
        // Extract with coupling pre-roll before the searched range.
        let region_start = search_start - preroll as u64;
        let len = (search_end - region_start) as usize;
        self.scratch.resize(len, 0.0);
        let trace = (tc.trace as usize).min(self.n_traces.saturating_sub(1));
        extract(hist, self.sel[trace], region_start, &mut self.scratch);
        if cfg.coupling == Coupling::Ac {
            coupling::ac_couple(&mut self.scratch, sr, cfg.ac_cutoff_hz);
        }
        let p = TriggerParams {
            level: tc.level,
            edge: tc.edge,
            hysteresis: tc.hysteresis,
        };
        let t = trigger::find_last(&self.scratch, preroll, len, &p)?;
        // Frequency estimate from the previous crossing in the same buffer.
        let prev = trigger::find_last(&self.scratch, preroll, t.floor() as usize, &p);
        self.freq = prev.map(|p0| sr / (t - p0) as f32).unwrap_or(0.0);
        Some(region_start as f64 + t)
    }

    fn fill_traces(&mut self, hist: &History, cfg: &ScopeConfig, sr: f32, first: u64, total: usize, preroll: usize) {
        for k in 0..self.n_traces {
            let buf = &mut self.traces[k];
            buf.resize(total + preroll, 0.0);
            extract(hist, self.sel[k], first - preroll as u64, buf);
            if cfg.coupling == Coupling::Ac {
                coupling::ac_couple(buf, sr, cfg.ac_cutoff_hz);
                buf.copy_within(preroll.., 0);
            }
            buf.truncate(total);
        }
        // Measurements on the first trace.
        let w = &self.traces[0][MARGIN..MARGIN + self.window];
        let (mut lo, mut hi, mut sq) = (f32::MAX, f32::MIN, 0.0f64);
        for &v in w {
            lo = lo.min(v);
            hi = hi.max(v);
            sq += (v * v) as f64;
        }
        self.pk_pk = hi - lo;
        self.rms = (sq / w.len().max(1) as f64).sqrt() as f32;
        self.generation = self.generation.wrapping_add(1);
    }
}

fn extract(hist: &History, sel: TraceSel, start: u64, out: &mut [f32]) {
    match sel {
        TraceSel::Channel(c) => hist.copy_channel(c, start, out),
        TraceSel::Mix(m) => hist.copy_mix(m, start, out),
    }
}

#[cfg(test)]
#[allow(clippy::field_reassign_with_default)]
mod tests {
    use super::*;
    use crate::dsp::Edge;

    fn fill_sine(h: &mut History, frames: usize, period: f32, phase0: usize) {
        let ch = h.channels();
        let mut buf = Vec::with_capacity(frames * ch);
        for i in 0..frames {
            let v = (2.0 * std::f32::consts::PI * ((i + phase0) as f32 / period)).sin();
            for c in 0..ch {
                buf.push(if c == 0 { v } else { 0.5 * v });
            }
        }
        h.push_interleaved(&buf);
    }

    #[test]
    fn triggered_window_is_phase_stable() {
        let sr = 48_000.0;
        let mut h = History::new(2, 1 << 16);
        let mut cfg = ScopeConfig::default();
        cfg.time_per_div = 0.0005; // 5 ms window = 240 frames
        cfg.trigger.level = 0.0;
        cfg.trigger.edge = Edge::Rising;
        let mut s = ScopeState::new();
        // Feed in blocks of odd size so frame boundaries fall at arbitrary phases.
        let mut first: Option<Vec<f32>> = None;
        let mut fed = 0;
        for _ in 0..20 {
            fill_sine(&mut h, 997, 96.3, fed);
            fed += 997;
            s.process(&h, &cfg, sr, h.written(), false);
            assert_eq!(s.status, TrigStatus::Triggered);
            let w: Vec<f32> = s.traces[0][MARGIN..MARGIN + s.window].to_vec();
            // At the trigger position (centre) the signal crosses zero going up.
            let centre = (s.window as f64 * 0.5 + s.frac) as usize;
            assert!(
                w[centre] <= 0.05 && w[centre + 1] >= -0.05,
                "centre {} {}",
                w[centre],
                w[centre + 1]
            );
            if let Some(f) = &first {
                // Every capture looks the same, apart from sub-sample shift.
                let err: f32 = f.iter().zip(&w).map(|(a, b)| (a - b).abs()).fold(0.0, f32::max);
                assert!(err < 0.07, "err {err}");
            } else {
                first = Some(w);
            }
            assert!((s.freq - sr / 96.3).abs() < 2.0, "freq {}", s.freq);
        }
    }

    #[test]
    fn normal_mode_holds_without_trigger() {
        let sr = 48_000.0;
        let mut h = History::new(1, 1 << 16);
        let mut cfg = ScopeConfig::default();
        cfg.trigger.mode = TriggerMode::Normal;
        cfg.trigger.level = 0.0;
        let mut s = ScopeState::new();
        fill_sine(&mut h, 20_000, 100.0, 0);
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Triggered);
        let generation = s.generation;
        // A flat signal never crosses the level: the last capture stays on screen.
        h.push_interleaved(&vec![0.5; 20_000]);
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Waiting);
        assert_eq!(s.generation, generation, "display must be held");
    }

    #[test]
    fn auto_mode_free_runs_on_dc() {
        let sr = 48_000.0;
        let mut h = History::new(1, 1 << 16);
        h.push_interleaved(&vec![0.5; 30_000]);
        let cfg = ScopeConfig::default();
        let mut s = ScopeState::new();
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Auto);
        assert_eq!(s.traces[0].len(), s.window + 2 * MARGIN + 1);
    }

    #[test]
    fn single_mode_captures_once() {
        let sr = 48_000.0;
        let mut h = History::new(1, 1 << 16);
        let mut cfg = ScopeConfig::default();
        cfg.trigger.mode = TriggerMode::Single;
        let mut s = ScopeState::new();
        h.push_interleaved(&vec![-0.5; 20_000]);
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Armed);
        fill_sine(&mut h, 20_000, 100.0, 0);
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Triggered);
        let generation = s.generation;
        fill_sine(&mut h, 20_000, 77.0, 0);
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Stopped);
        assert_eq!(s.generation, generation);
        s.arm();
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Triggered);
    }

    #[test]
    fn holdoff_skips_triggers() {
        // With a 100-sample period and 3 ms holdoff (144 samples) the distance between
        // consecutive accepted triggers must be at least 200 samples.
        let sr = 48_000.0;
        let mut h = History::new(1, 1 << 16);
        let mut cfg = ScopeConfig::default();
        cfg.time_per_div = 0.0001; // 48-sample window
        cfg.trigger.holdoff_ms = 3.0;
        let mut s = ScopeState::new();
        fill_sine(&mut h, 10_000, 100.0, 0);
        let mut fed = 10_000;
        s.process(&h, &cfg, sr, h.written(), false);
        let mut last = s.last_trigger;
        for _ in 0..50 {
            fill_sine(&mut h, 50, 100.0, fed);
            fed += 50;
            s.process(&h, &cfg, sr, h.written(), false);
            if s.status == TrigStatus::Triggered && s.last_trigger != last {
                assert!(s.last_trigger - last >= 199.0, "{} -> {}", last, s.last_trigger);
                last = s.last_trigger;
            }
        }
    }

    #[test]
    fn ac_coupling_centres_offset_signal() {
        let sr = 48_000.0;
        let mut h = History::new(1, 1 << 17);
        let data: Vec<f32> = (0..60_000)
            .map(|i| 0.6 + 0.2 * (2.0 * std::f32::consts::PI * i as f32 / 48.0).sin())
            .collect();
        h.push_interleaved(&data);
        let mut cfg = ScopeConfig::default();
        cfg.coupling = Coupling::Ac;
        let mut s = ScopeState::new();
        s.process(&h, &cfg, sr, h.written(), false);
        assert_eq!(s.status, TrigStatus::Triggered, "AC coupled signal crosses 0");
        let w = &s.traces[0][MARGIN..MARGIN + s.window];
        let mean: f32 = w.iter().sum::<f32>() / w.len() as f32;
        assert!(mean.abs() < 0.02, "mean {mean}");
    }

    #[test]
    fn no_allocation_after_warmup() {
        let sr = 48_000.0;
        let mut h = History::new(2, 1 << 16);
        let mut cfg = ScopeConfig::default();
        cfg.source = Source::Pair(0, 1);
        let mut s = ScopeState::new();
        fill_sine(&mut h, 20_000, 100.0, 0);
        s.process(&h, &cfg, sr, h.written(), false);
        let ptrs: Vec<*const f32> = s.traces.iter().map(|t| t.as_ptr()).collect();
        let sp = s.scratch.as_ptr();
        for k in 0..20 {
            fill_sine(&mut h, 512, 100.0, 20_000 + k * 512);
            s.process(&h, &cfg, sr, h.written(), false);
        }
        let now: Vec<*const f32> = s.traces.iter().map(|t| t.as_ptr()).collect();
        assert_eq!(ptrs[..2], now[..2]);
        assert_eq!(sp, s.scratch.as_ptr());
    }
}
