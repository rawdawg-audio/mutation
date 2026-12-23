//! Spectral Feedback: a bounded recurrence over the previous output frame
//! (TDD 4.6).
//!
//! ```text
//! Y_j = (1 - G) * M_j + G * T_J(Y_(j-1))
//! ```
//!
//! `T_J` moves every bin of the previous output by `J` bins (linear
//! interpolation between the two destination bins, non-negative weights that
//! sum to at most one) and rotates each moved contribution by `i^d`, the
//! nominal one-hop phase advance of destination bin `d`. Because `T_J` and
//! every earlier operator are column-substochastic, the absolute
//! half-spectrum norm satisfies `B(Y_j) <= (1 - G) B(M_j) + G B(Y_(j-1))`:
//! with `G <= 0.96 < 1` the loop cannot grow, whatever the input and
//! however the controls move.

use super::{mul_i_pow, Complex64};

/// Largest feedback coefficient the recurrence accepts.
pub const MAX_FEEDBACK: f64 = 0.96;
/// Consecutive completely silent analysis frames after which the memory is
/// cleared to exact zero.
pub const SILENT_FRAMES_TO_CLEAR: u32 = 512;

/// `T_J`: scatters `prev` by `drift` bins into `out` (overwritten).
///
/// With `drift == 0` every bin, DC and Nyquist included, stays in place and
/// is rotated by `i^k` (real for both endpoints). With any other drift only
/// interior bins are targets; weight that would land on an endpoint or
/// outside the band is dropped.
pub fn drift_scatter(prev: &[Complex64], drift: f64, out: &mut [Complex64]) {
    let bins = prev.len();
    debug_assert_eq!(out.len(), bins);
    if drift == 0.0 || !drift.is_finite() {
        for k in 0..bins {
            out[k] = mul_i_pow(prev[k], k as i64);
        }
        return;
    }
    out.fill(Complex64 { re: 0.0, im: 0.0 });
    let whole = drift.floor();
    let frac = drift - whole;
    let whole = whole as i64;
    let last = bins as i64 - 1;
    for k in 0..bins {
        let d0 = k as i64 + whole;
        if d0 >= 1 && d0 < last {
            out[d0 as usize] += mul_i_pow(prev[k], d0) * (1.0 - frac);
        }
        let d1 = d0 + 1;
        if frac > 0.0 && d1 >= 1 && d1 < last {
            out[d1 as usize] += mul_i_pow(prev[k], d1) * frac;
        }
    }
}

/// One step of the recurrence. `memory` holds `Y_(j-1)` on entry and `Y_j`
/// on return; `y` receives `Y_j`; `scratch` is overwritten.
///
/// With `feedback == 0` the result is `m` bit for bit and the memory simply
/// follows it, so nothing can build up unheard.
pub fn step(m: &[Complex64], memory: &mut [Complex64], feedback: f64, drift: f64, scratch: &mut [Complex64], y: &mut [Complex64]) {
    let g = feedback.max(0.0).min(MAX_FEEDBACK);
    if g == 0.0 || !g.is_finite() {
        y.copy_from_slice(m);
        memory.copy_from_slice(m);
        return;
    }
    drift_scatter(memory, drift, scratch);
    let keep = 1.0 - g;
    for k in 0..m.len() {
        y[k] = m[k] * keep + scratch[k] * g;
    }
    memory.copy_from_slice(y);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::{half_spectrum_norm, i_pow};

    fn spectrum(bins: usize, seed: u64) -> Vec<Complex64> {
        let mut s = seed;
        let mut next = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            ((s >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0
        };
        let mut c: Vec<Complex64> = (0..bins).map(|_| Complex64 { re: next(), im: next() }).collect();
        c[0].im = 0.0;
        c[bins - 1].im = 0.0;
        c
    }

    #[test]
    fn zero_drift_rotates_in_place_and_keeps_endpoints_real() {
        let prev = spectrum(17, 1);
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; 17];
        drift_scatter(&prev, 0.0, &mut out);
        for k in 0..17 {
            assert_eq!(out[k], prev[k] * i_pow(k as i64));
        }
        assert_eq!(out[0].im, 0.0);
        assert_eq!(out[16].im, 0.0);
    }

    #[test]
    fn integer_and_fractional_drift_land_where_the_formula_says() {
        let bins = 33;
        let mut prev = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let c = Complex64 { re: 0.2, im: 0.5 };
        prev[10] = c;
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        drift_scatter(&prev, 3.0, &mut out);
        assert_eq!(out[13], c * i_pow(13));
        assert_eq!(out.iter().filter(|z| z.norm() > 0.0).count(), 1);
        drift_scatter(&prev, -2.25, &mut out);
        // -2.25 = -3 + 0.75: 25 % to bin 7, 75 % to bin 8.
        assert!((out[7] - c * i_pow(7) * 0.25).norm() < 1e-15);
        assert!((out[8] - c * i_pow(8) * 0.75).norm() < 1e-15);
        assert_eq!(out.iter().filter(|z| z.norm() > 0.0).count(), 2);
    }

    #[test]
    fn drift_never_writes_endpoints_or_wraps_and_never_grows_the_norm() {
        let bins = 33;
        let prev = spectrum(bins, 9);
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        for i in -160..=160 {
            let drift = i as f64 * 0.05;
            drift_scatter(&prev, drift, &mut out);
            if drift != 0.0 {
                assert_eq!(out[0].norm(), 0.0, "drift {drift}");
                assert_eq!(out[bins - 1].norm(), 0.0, "drift {drift}");
            }
            assert!(half_spectrum_norm(&out) <= half_spectrum_norm(&prev) * (1.0 + 1e-14), "drift {drift}");
        }
        // A bin pushed past the top disappears instead of coming back low.
        let mut one = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        one[30] = Complex64 { re: 1.0, im: 0.0 };
        drift_scatter(&one, 8.0, &mut out);
        assert!(out.iter().all(|z| z.norm() == 0.0));
        one.fill(Complex64 { re: 0.0, im: 0.0 });
        one[2] = Complex64 { re: 1.0, im: 0.0 };
        drift_scatter(&one, -8.0, &mut out);
        assert!(out.iter().all(|z| z.norm() == 0.0));
    }

    #[test]
    fn zero_feedback_is_the_current_frame_bit_for_bit() {
        let m = spectrum(17, 3);
        let mut memory = spectrum(17, 4);
        let mut scratch = vec![Complex64 { re: 0.0, im: 0.0 }; 17];
        let mut y = vec![Complex64 { re: 0.0, im: 0.0 }; 17];
        step(&m, &mut memory, 0.0, 5.0, &mut scratch, &mut y);
        assert_eq!(y, m);
        assert_eq!(memory, m);
    }

    #[test]
    fn recurrence_matches_its_closed_form_and_is_capped() {
        // A single interior bin with zero drift and constant input m:
        // y_j = (1-g) m + g i^k y_(j-1).
        let bins = 17;
        let k = 6usize;
        let g = 0.9;
        let mc = Complex64 { re: 0.3, im: -0.1 };
        let mut m = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        m[k] = mc;
        let mut memory = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut scratch = memory.clone();
        let mut y = memory.clone();
        let mut model = Complex64 { re: 0.0, im: 0.0 };
        for _ in 0..200 {
            step(&m, &mut memory, g, 0.0, &mut scratch, &mut y);
            model = mc * (1.0 - g) + model * i_pow(k as i64) * g;
            assert!((y[k] - model).norm() < 1e-13);
            assert!(half_spectrum_norm(&y) <= mc.norm() + 1e-13);
        }
        // A coefficient above the cap is clamped to it.
        let mut a = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut b = a.clone();
        let mut mem_a = spectrum(bins, 5);
        let mut mem_b = mem_a.clone();
        step(&m, &mut mem_a, 7.0, 1.5, &mut scratch, &mut a);
        step(&m, &mut mem_b, MAX_FEEDBACK, 1.5, &mut scratch, &mut b);
        assert_eq!(a, b);
    }
}
