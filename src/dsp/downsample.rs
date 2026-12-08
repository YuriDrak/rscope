//! Reduction of a sample window to screen columns.
//!
//! * [`minmax_columns`] keeps every peak: each column stores the minimum and
//!   maximum of all samples that fall into it (plus the boundary sample of the
//!   neighbouring column, so steep edges are drawn as continuous vertical bars).
//! * [`resample`] produces one value per output point when zoomed in
//!   (fewer samples than pixels), with selectable interpolation.

use serde::{Deserialize, Serialize};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
pub enum Interp {
    /// Straight lines between samples.
    #[default]
    Linear,
    /// Sample-and-hold steps.
    Step,
    /// Band-limited reconstruction (Lanczos, a = 3).
    Sinc,
}

/// Computes `cols` min/max pairs over `src`, where column `c` covers the
/// fractional sample range `[start + c*spp, start + (c+1)*spp]`.
/// The output vector is cleared and refilled (no reallocation once it has grown).
pub fn minmax_columns(src: &[f32], start: f64, spp: f64, cols: usize, out: &mut Vec<[f32; 2]>) {
    out.clear();
    if src.is_empty() || cols == 0 {
        return;
    }
    let last = src.len() - 1;
    for c in 0..cols {
        let a = start + c as f64 * spp;
        let b = a + spp;
        let i0 = (a.floor().max(0.0) as usize).min(last);
        let i1 = (b.ceil().max(0.0) as usize).min(last);
        let mut lo = src[i0];
        let mut hi = lo;
        for &v in &src[i0..=i1.max(i0)] {
            lo = lo.min(v);
            hi = hi.max(v);
        }
        out.push([lo, hi]);
    }
}

/// Lanczos kernel with a = 3.
#[inline]
fn lanczos3(x: f32) -> f32 {
    let x = x.abs();
    if x < 1e-6 {
        1.0
    } else if x >= 3.0 {
        0.0
    } else {
        let px = std::f32::consts::PI * x;
        3.0 * px.sin() * (px / 3.0).sin() / (px * px)
    }
}

/// Evaluates the signal at fractional positions `start + k*step` for
/// `k in 0..n`, pushing `(k, value)` into `out` (cleared first).
pub fn resample(src: &[f32], start: f64, step: f64, n: usize, interp: Interp, out: &mut Vec<f32>) {
    out.clear();
    if src.is_empty() {
        out.resize(n, 0.0);
        return;
    }
    let last = (src.len() - 1) as isize;
    let at = |i: isize| src[i.clamp(0, last) as usize];
    for k in 0..n {
        let t = start + k as f64 * step;
        let i = t.floor() as isize;
        let f = (t - i as f64) as f32;
        let v = match interp {
            Interp::Step => at(i),
            Interp::Linear => at(i) + (at(i + 1) - at(i)) * f,
            Interp::Sinc => {
                let mut acc = 0.0;
                let mut wsum = 0.0;
                for j in -2..=3 {
                    let w = lanczos3(f - j as f32);
                    acc += at(i + j as isize) * w;
                    wsum += w;
                }
                if wsum.abs() > 1e-6 { acc / wsum } else { at(i) }
            }
        };
        out.push(v);
    }
}

/// Stride needed to show at most `max_points` of `len` samples (for XY mode).
pub fn xy_stride(len: usize, max_points: usize) -> usize {
    if max_points == 0 {
        return len.max(1);
    }
    len.div_ceil(max_points).max(1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn minmax_preserves_single_sample_spike() {
        let mut s = vec![0.0f32; 48_000];
        s[12_345] = 0.9;
        s[30_000] = -0.7;
        let mut out = Vec::new();
        let cols = 100;
        minmax_columns(&s, 0.0, s.len() as f64 / cols as f64, cols, &mut out);
        assert_eq!(out.len(), cols);
        let max = out.iter().map(|c| c[1]).fold(f32::MIN, f32::max);
        let min = out.iter().map(|c| c[0]).fold(f32::MAX, f32::min);
        assert_eq!(max, 0.9);
        assert_eq!(min, -0.7);
        // The spike appears in the column that contains it.
        assert_eq!(out[12_345 * cols / 48_000][1], 0.9);
    }

    #[test]
    fn minmax_every_sample_is_covered() {
        // Random-ish data: the global min/max must equal the column extremes.
        let s: Vec<f32> = (0..9973).map(|i| ((i * 7919) % 2003) as f32 / 1000.0 - 1.0).collect();
        let gmin = s.iter().cloned().fold(f32::MAX, f32::min);
        let gmax = s.iter().cloned().fold(f32::MIN, f32::max);
        for cols in [1usize, 7, 64, 333, 1920] {
            let mut out = Vec::new();
            minmax_columns(&s, 0.0, s.len() as f64 / cols as f64, cols, &mut out);
            let max = out.iter().map(|c| c[1]).fold(f32::MIN, f32::max);
            let min = out.iter().map(|c| c[0]).fold(f32::MAX, f32::min);
            assert_eq!((min, max), (gmin, gmax), "cols {cols}");
            assert!(out.iter().all(|c| c[0] <= c[1]));
        }
    }

    #[test]
    fn minmax_adjacent_columns_overlap_for_continuity() {
        // A step edge: the column with the edge must span both levels.
        let s: Vec<f32> = (0..100).map(|i| if i < 50 { -1.0 } else { 1.0 }).collect();
        let mut out = Vec::new();
        minmax_columns(&s, 0.0, 10.0, 10, &mut out);
        assert_eq!(out[4], [-1.0, 1.0]);
        assert_eq!(out[0], [-1.0, -1.0]);
        assert_eq!(out[9], [1.0, 1.0]);
    }

    #[test]
    fn minmax_reuses_output_allocation() {
        let s = vec![0.5f32; 1000];
        let mut out = Vec::with_capacity(256);
        let ptr = out.as_ptr();
        for _ in 0..10 {
            minmax_columns(&s, 0.0, 4.0, 250, &mut out);
        }
        assert_eq!(out.as_ptr(), ptr);
    }

    #[test]
    fn resample_linear_and_step() {
        let s = [0.0, 1.0, 0.0];
        let mut out = Vec::new();
        resample(&s, 0.0, 0.5, 5, Interp::Linear, &mut out);
        assert_eq!(out, vec![0.0, 0.5, 1.0, 0.5, 0.0]);
        resample(&s, 0.0, 0.5, 5, Interp::Step, &mut out);
        assert_eq!(out, vec![0.0, 0.0, 1.0, 1.0, 0.0]);
    }

    #[test]
    fn resample_sinc_passes_through_samples_and_is_smooth() {
        let s: Vec<f32> = (0..64).map(|i| (i as f32 * 0.3).sin()).collect();
        let mut out = Vec::new();
        resample(&s, 10.0, 1.0, 20, Interp::Sinc, &mut out);
        for (k, v) in out.iter().enumerate() {
            assert!((v - s[10 + k]).abs() < 1e-4);
        }
        // Between samples, the reconstruction of a well-sampled sine is close to the true value.
        resample(&s, 20.5, 1.0, 10, Interp::Sinc, &mut out);
        for (k, v) in out.iter().enumerate() {
            let truth = ((20.5 + k as f32) * 0.3).sin();
            assert!((v - truth).abs() < 0.02, "k {k}: {v} vs {truth}");
        }
    }

    #[test]
    fn xy_stride_limits_points() {
        assert_eq!(xy_stride(1000, 4096), 1);
        assert_eq!(xy_stride(10_000, 4096), 3);
        assert!(10_000usize.div_ceil(xy_stride(10_000, 4096)) <= 4096);
    }
}
