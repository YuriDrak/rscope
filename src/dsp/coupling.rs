//! Software AC/DC input coupling.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Coupling {
    #[default]
    Dc,
    Ac,
}

/// One-pole high-pass filter applied in place (AC coupling).
///
/// The state is initialised as if the first sample had been present forever,
/// so the DC component is removed from the very first output sample and
/// callers only need a short pre-roll for low-frequency transients to settle.
pub fn ac_couple(buf: &mut [f32], sample_rate: f32, cutoff_hz: f32) {
    if buf.is_empty() {
        return;
    }
    let dt = 1.0 / sample_rate.max(1.0);
    let rc = 1.0 / (2.0 * std::f32::consts::PI * cutoff_hz.max(0.01));
    let a = rc / (rc + dt);
    let mut x_prev = buf[0];
    let mut y = 0.0f32;
    for v in buf.iter_mut() {
        let x = *v;
        y = a * (y + x - x_prev);
        x_prev = x;
        *v = y;
    }
}

/// Number of pre-roll samples needed for the filter to settle (about 3 time constants).
pub fn ac_preroll(sample_rate: f32, cutoff_hz: f32) -> usize {
    let tau = 1.0 / (2.0 * std::f32::consts::PI * cutoff_hz.max(0.01));
    (3.0 * tau * sample_rate) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn removes_dc_offset() {
        let sr = 48_000.0;
        let mut s: Vec<f32> = (0..48_000)
            .map(|i| 0.5 + 0.2 * (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr).sin())
            .collect();
        ac_couple(&mut s, sr, 5.0);
        let tail = &s[24_000..];
        let mean: f32 = tail.iter().sum::<f32>() / tail.len() as f32;
        assert!(mean.abs() < 0.01, "mean {mean}");
        let peak = tail.iter().cloned().fold(0.0f32, |a, b| a.max(b.abs()));
        assert!((peak - 0.2).abs() < 0.01, "peak {peak}");
    }

    #[test]
    fn constant_input_gives_zero_immediately() {
        let mut s = vec![0.7f32; 100];
        ac_couple(&mut s, 48_000.0, 10.0);
        assert!(s.iter().all(|v| v.abs() < 1e-6));
    }
}
