//! Edge trigger with hysteresis and sub-sample crossing position.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Edge {
    #[default]
    Rising,
    Falling,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum TriggerMode {
    /// Free-runs when no trigger is found within the auto timeout.
    #[default]
    Auto,
    /// Updates only on a trigger event.
    Normal,
    /// Captures once, then stops until re-armed.
    Single,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TriggerParams {
    pub level: f32,
    pub edge: Edge,
    /// Noise rejection band: the signal must first move `hysteresis` away
    /// from `level` on the opposite side before a crossing counts.
    pub hysteresis: f32,
}

/// Scans `buf[from..to]` and returns the fractional index of the last valid
/// crossing. A value `t` means the crossing lies between samples `floor(t)` and
/// `floor(t) + 1`. Crossings are searched with the arming state starting fresh
/// at `from`, which makes the result deterministic for a given window.
pub fn find_last(buf: &[f32], from: usize, to: usize, p: &TriggerParams) -> Option<f64> {
    scan(buf, from, to, p, false)
}

/// Like [`find_last`] but returns the first valid crossing.
pub fn find_first(buf: &[f32], from: usize, to: usize, p: &TriggerParams) -> Option<f64> {
    scan(buf, from, to, p, true)
}

#[allow(clippy::needless_range_loop)] // the index is the result
fn scan(buf: &[f32], from: usize, to: usize, p: &TriggerParams, first: bool) -> Option<f64> {
    let to = to.min(buf.len());
    if to < from + 2 {
        return None;
    }
    let hyst = p.hysteresis.abs();
    // Normalise falling edges to rising edges by negating the signal.
    let sign = match p.edge {
        Edge::Rising => 1.0f32,
        Edge::Falling => -1.0f32,
    };
    let level = p.level * sign;
    let arm_level = level - hyst;
    let mut armed = false;
    let mut found = None;
    let mut prev = buf[from] * sign;
    if prev < arm_level || (hyst == 0.0 && prev < level) {
        armed = true;
    }
    for i in from + 1..to {
        let x = buf[i] * sign;
        if armed && prev < level && x >= level {
            let frac = if x != prev { (level - prev) / (x - prev) } else { 0.0 };
            let t = (i - 1) as f64 + frac.clamp(0.0, 1.0) as f64;
            if first {
                return Some(t);
            }
            found = Some(t);
            armed = false;
        }
        if x < arm_level || (hyst == 0.0 && x < level) {
            armed = true;
        }
        prev = x;
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sine(n: usize, period: f32, phase: f32) -> Vec<f32> {
        (0..n)
            .map(|i| (2.0 * std::f32::consts::PI * (i as f32 / period) + phase).sin())
            .collect()
    }

    #[test]
    fn rising_crossings_of_sine() {
        // Period of 100 samples, rising zero crossings at 0, 100, 200, ...
        let s = sine(1000, 100.0, 0.0);
        let p = TriggerParams {
            level: 0.0,
            edge: Edge::Rising,
            hysteresis: 0.05,
        };
        let first = find_first(&s, 1, s.len(), &p).unwrap();
        assert!((first - 100.0).abs() < 0.01, "first {first}");
        let last = find_last(&s, 0, s.len(), &p).unwrap();
        assert!((last - 900.0).abs() < 0.01, "last {last}");
    }

    #[test]
    fn falling_edge_and_level() {
        let s = sine(1000, 100.0, 0.0);
        // Falling through 0.5 happens at phase 150 deg -> 100*150/360 = 41.67
        let p = TriggerParams {
            level: 0.5,
            edge: Edge::Falling,
            hysteresis: 0.05,
        };
        let t = find_first(&s, 0, s.len(), &p).unwrap();
        assert!((t - 41.667).abs() < 0.05, "t {t}");
    }

    #[test]
    fn subsample_interpolation() {
        let s = [-1.0, -0.5, 0.5, 1.0];
        let p = TriggerParams {
            level: 0.0,
            edge: Edge::Rising,
            hysteresis: 0.0,
        };
        let t = find_first(&s, 0, s.len(), &p).unwrap();
        assert!((t - 1.5).abs() < 1e-6);
    }

    #[test]
    fn hysteresis_rejects_noise() {
        // Small wiggle around the level must not retrigger; only the full swing counts.
        let s = [-1.0, 0.1, -0.01, 0.1, -0.01, 0.1, 1.0, -1.0, 1.0];
        let p = TriggerParams {
            level: 0.0,
            edge: Edge::Rising,
            hysteresis: 0.2,
        };
        let mut hits = Vec::new();
        let mut from = 0;
        while let Some(t) = find_first(&s, from, s.len(), &p) {
            hits.push(t.floor() as usize);
            from = t.floor() as usize + 1;
            // Restart the scan below the arming level as a caller would on the next frame.
            while from < s.len() && s[from] > -0.2 {
                from += 1;
            }
        }
        assert_eq!(hits, vec![0, 7]);
    }

    #[test]
    fn no_trigger_when_level_out_of_range() {
        let s = sine(500, 50.0, 0.0);
        let p = TriggerParams {
            level: 2.0,
            edge: Edge::Rising,
            hysteresis: 0.0,
        };
        assert!(find_last(&s, 0, s.len(), &p).is_none());
    }

    #[test]
    fn empty_or_tiny_ranges() {
        let p = TriggerParams {
            level: 0.0,
            edge: Edge::Rising,
            hysteresis: 0.0,
        };
        assert!(find_first(&[], 0, 0, &p).is_none());
        assert!(find_first(&[0.0], 0, 1, &p).is_none());
        assert!(find_first(&[-1.0, 1.0], 1, 2, &p).is_none());
    }
}
