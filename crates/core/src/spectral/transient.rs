//! Transient detection from the unmodified input spectrum (TDD section 5).
//!
//! The positive spectral flux of a frame, `sum(max(0, A_j - A_(j-1)))`
//! normalized by `max(sum(A_j), 1e-8)` and clamped to `[0, 1]`, is close to
//! one when energy appears out of silence and close to zero for a steady
//! tone. The envelope attacks within one hop and decays with a 45 ms time
//! constant; Protect times the envelope is the share of the original
//! spectrum blended back into the frame.

use super::{smoothstep, Complex64};

/// Flux at which protection starts.
pub const FLUX_LOW: f64 = 0.12;
/// Flux at which protection is complete.
pub const FLUX_HIGH: f64 = 0.55;
/// Envelope decay time constant in seconds.
pub const DECAY_SECONDS: f64 = 0.045;
/// An envelope below this is dropped to exact zero.
const ENVELOPE_FLOOR: f64 = 1e-9;

/// Normalized positive spectral flux between two magnitude frames.
pub fn flux(mag: &[f64], mag_prev: &[f64]) -> f64 {
    debug_assert_eq!(mag.len(), mag_prev.len());
    let mut rise = 0.0;
    let mut total = 0.0;
    for k in 0..mag.len() {
        let d = mag[k] - mag_prev[k];
        if d > 0.0 {
            rise += d;
        }
        total += mag[k];
    }
    if !total.is_finite() {
        return 0.0;
    }
    let f = rise / total.max(1e-8);
    if f.is_finite() {
        f.max(0.0).min(1.0)
    } else {
        0.0
    }
}

/// Per-hop decay coefficient `exp(-H / (0.045 fs))`.
#[inline]
pub fn decay_per_hop(hop: usize, sample_rate: f64) -> f64 {
    (-(hop as f64) / (DECAY_SECONDS * sample_rate)).exp()
}

/// The linked detector envelope.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Detector {
    envelope: f64,
}

impl Detector {
    /// Current envelope in `[0, 1]`.
    #[inline]
    pub fn envelope(&self) -> f64 {
        self.envelope
    }

    /// Clears the envelope.
    pub fn reset(&mut self) {
        self.envelope = 0.0;
    }

    /// Feeds the frame's linked flux (the maximum over channels) and returns
    /// the new envelope: `max(smoothstep(0.12, 0.55, flux), e * decay)`.
    pub fn update(&mut self, linked_flux: f64, decay: f64) -> f64 {
        let hit = smoothstep(FLUX_LOW, FLUX_HIGH, linked_flux);
        let mut e = hit.max(self.envelope * decay);
        if e < ENVELOPE_FLOOR {
            e = 0.0;
        }
        self.envelope = e;
        e
    }
}

/// Blends the original spectrum back: `z = y + t * (c - y)`, which is the
/// convex blend `(1 - t) y + t c` and is exactly `y` for `t == 0` and
/// exactly `y` wherever `y == c`.
pub fn blend(y: &[Complex64], c: &[Complex64], t: f64, z: &mut [Complex64]) {
    debug_assert!(y.len() == c.len() && y.len() == z.len());
    if t == 0.0 {
        z.copy_from_slice(y);
        return;
    }
    let t = t.max(0.0).min(1.0);
    for k in 0..y.len() {
        z[k] = y[k] + (c[k] - y[k]) * t;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn flux_is_one_out_of_silence_zero_when_steady_and_bounded() {
        let a = [0.1, 0.4, 0.2, 0.0];
        let silent = [0.0; 4];
        assert_eq!(flux(&a, &silent), 1.0);
        assert_eq!(flux(&a, &a), 0.0);
        assert_eq!(flux(&silent, &a), 0.0, "a decay is not an attack");
        assert_eq!(flux(&silent, &silent), 0.0);
        let b = [0.2, 0.3, 0.2, 0.1];
        // rise = 0.1 + 0.1, total = 0.8
        assert!((flux(&b, &a) - 0.25).abs() < 1e-15);
        assert_eq!(flux(&[f64::NAN, 1.0], &[0.0, 0.0]), 0.0);
    }

    #[test]
    fn envelope_attacks_in_one_hop_and_decays_with_45_ms() {
        let decay = decay_per_hop(512, 48000.0);
        assert!((decay - (-512.0f64 / (0.045 * 48000.0)).exp()).abs() < 1e-15);
        let mut d = Detector::default();
        assert_eq!(d.update(0.05, decay), 0.0, "below the lower flux edge nothing happens");
        assert_eq!(d.update(0.9, decay), 1.0);
        let e1 = d.update(0.0, decay);
        assert!((e1 - decay).abs() < 1e-15);
        let e2 = d.update(0.0, decay);
        assert!((e2 - decay * decay).abs() < 1e-15);
        // A weaker hit does not pull the envelope down.
        let mid = smoothstep(FLUX_LOW, FLUX_HIGH, 0.2);
        assert!(mid < e2);
        assert_eq!(d.update(0.2, decay), e2 * decay);
        // It reaches exact zero in finite time.
        for _ in 0..200 {
            d.update(0.0, decay);
        }
        assert_eq!(d.envelope(), 0.0);
    }

    #[test]
    fn blend_is_convex_and_exact_at_its_ends() {
        let y = [Complex64 { re: 0.1, im: 0.3 }, Complex64 { re: -0.7, im: 0.2 }];
        let c = [Complex64 { re: 0.5, im: -0.1 }, Complex64 { re: -0.7, im: 0.2 }];
        let mut z = [Complex64 { re: 0.0, im: 0.0 }; 2];
        blend(&y, &c, 0.0, &mut z);
        assert_eq!(z, y);
        blend(&y, &c, 1.0, &mut z);
        assert!((z[0] - c[0]).norm() < 1e-16);
        blend(&y, &c, 0.25, &mut z);
        assert!((z[0] - (y[0] * 0.75 + c[0] * 0.25)).norm() < 1e-16);
        assert_eq!(z[1], y[1], "identical bins pass exactly");
    }
}
