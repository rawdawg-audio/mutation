//! Diffusion: coherent spectral smearing (TDD 4.3).
//!
//! Each interior bin keeps `1 - D` of itself and spreads `D` over the bins
//! up to `B` away on each side with triangular weights. A coefficient moved
//! by `o` bins is rotated by `exp(i 2 pi o j H / N) = i^(o j)` (frame index
//! `j`), which gives it the nominal frame-to-frame phase advance of the bin
//! it now sits in; without that the smeared energy would largely cancel in
//! the overlap-add.

use super::{mul_i_pow, Complex64};

/// Largest radius in bins.
pub const MAX_RADIUS: usize = 12;

/// One side of the kernel: `side[m - 1]` is the weight at distance `m`
/// (`1..=MAX_RADIUS`). The two sides together sum to `amount`.
pub type Kernel = [f64; MAX_RADIUS];

/// Builds the kernel for a continuous radius: the convex blend of the
/// integer triangular kernels at `floor(radius)` and `ceil(radius)`, where
/// the integer kernel of radius `b` gives distance `m` the weight
/// `(b + 1 - m) / (b (b + 1))` on each side.
pub fn kernel(amount: f64, radius: f64) -> Kernel {
    let d = amount.max(0.0).min(1.0);
    let r = if radius.is_finite() { radius.max(1.0).min(MAX_RADIUS as f64) } else { 1.0 };
    let b0 = r.floor() as usize;
    let f = r - b0 as f64;
    let mut side = [0.0; MAX_RADIUS];
    let tri = |b: usize, m: usize| if m <= b { (b + 1 - m) as f64 / (b * (b + 1)) as f64 } else { 0.0 };
    for m in 1..=MAX_RADIUS {
        let lo = tri(b0, m);
        let hi = if b0 < MAX_RADIUS { tri(b0 + 1, m) } else { lo };
        side[m - 1] = d * ((1.0 - f) * lo + f * hi);
    }
    side
}

/// Applies diffusion to `input` at frame `frame_index`, writing `out`.
///
/// DC and Nyquist are neither moved nor written to by moved content: each
/// keeps `1 - amount` of itself, so both stay real. Weight that would land
/// on an endpoint or outside the band is dropped without renormalizing.
/// With `amount == 0` the output is the input, bit for bit.
pub fn apply(input: &[Complex64], amount: f64, radius: f64, frame_index: u64, out: &mut [Complex64]) {
    let bins = input.len();
    debug_assert_eq!(out.len(), bins);
    if amount == 0.0 || bins < 3 {
        out.copy_from_slice(input);
        return;
    }
    let side = kernel(amount, radius);
    let keep = 1.0 - amount.max(0.0).min(1.0);
    let reach = side.iter().rposition(|w| *w > 0.0).map(|i| i + 1).unwrap_or(0);
    let j = (frame_index % 4) as i64;
    for d in 0..bins {
        out[d] = input[d] * keep;
    }
    for d in 1..bins - 1 {
        let mut acc = Complex64 { re: 0.0, im: 0.0 };
        for m in 1..=reach {
            let w = side[m - 1];
            // Source below: moved up by +m.
            if d > m {
                acc += mul_i_pow(input[d - m], m as i64 * j) * w;
            }
            // Source above: moved down by -m.
            if d + m < bins - 1 {
                acc += mul_i_pow(input[d + m], -(m as i64) * j) * w;
            }
        }
        out[d] += acc;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::half_spectrum_norm;

    #[test]
    fn integer_kernels_are_triangular_and_sum_to_the_amount() {
        for b in 1..=MAX_RADIUS {
            let k = kernel(1.0, b as f64);
            let sum: f64 = k.iter().sum::<f64>() * 2.0;
            assert!((sum - 1.0).abs() < 1e-14, "b={b} sum={sum}");
            for m in 1..=MAX_RADIUS {
                let want = if m <= b { (b + 1 - m) as f64 / (b * (b + 1)) as f64 } else { 0.0 };
                assert!((k[m - 1] - want).abs() < 1e-15);
            }
        }
        // Fractional radius: convex blend, still sums to the amount.
        let k = kernel(0.6, 2.5);
        let a = kernel(0.6, 2.0);
        let b = kernel(0.6, 3.0);
        for m in 0..MAX_RADIUS {
            assert!((k[m] - 0.5 * (a[m] + b[m])).abs() < 1e-15);
            assert!(k[m] >= 0.0);
        }
        assert!((k.iter().sum::<f64>() * 2.0 - 0.6).abs() < 1e-14);
        // Out-of-range controls are clamped.
        assert_eq!(kernel(1.0, 99.0), kernel(1.0, 12.0));
        assert_eq!(kernel(1.0, f64::NAN), kernel(1.0, 1.0));
        assert_eq!(kernel(5.0, 3.0), kernel(1.0, 3.0));
    }

    #[test]
    fn zero_amount_is_the_identity_bit_for_bit() {
        let input: Vec<Complex64> = (0..33).map(|k| Complex64::from_polar(0.1 + k as f64 * 0.01, k as f64)).collect();
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; 33];
        apply(&input, 0.0, 7.3, 5, &mut out);
        assert_eq!(out, input);
    }

    #[test]
    fn a_single_bin_spreads_with_the_kernel_and_the_frame_rotation() {
        let bins = 65;
        let mut input = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let c = Complex64 { re: 0.3, im: -0.2 };
        input[30] = c;
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        for j in 0..9u64 {
            apply(&input, 0.75, 3.0, j, &mut out);
            let side = kernel(0.75, 3.0);
            assert!((out[30] - c * 0.25).norm() < 1e-15);
            for m in 1..=3usize {
                let up = c * crate::spectral::i_pow(m as i64 * j as i64) * side[m - 1];
                let down = c * crate::spectral::i_pow(-(m as i64) * j as i64) * side[m - 1];
                assert!((out[30 + m] - up).norm() < 1e-15, "j={j} m={m}");
                assert!((out[30 - m] - down).norm() < 1e-15, "j={j} m={m}");
            }
            assert_eq!(out[34].norm(), 0.0);
            assert_eq!(out[26].norm(), 0.0);
            assert!((half_spectrum_norm(&out) - c.norm()).abs() < 1e-14);
        }
    }

    #[test]
    fn endpoints_stay_real_and_receive_nothing() {
        let bins = 17;
        let mut input: Vec<Complex64> = (0..bins).map(|k| Complex64::from_polar(0.1, 0.3 + k as f64)).collect();
        input[0] = Complex64 { re: 0.4, im: 0.0 };
        input[bins - 1] = Complex64 { re: -0.2, im: 0.0 };
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        apply(&input, 1.0, 12.0, 3, &mut out);
        assert_eq!(out[0], Complex64 { re: 0.0, im: 0.0 });
        assert_eq!(out[bins - 1].im, 0.0);
        apply(&input, 0.5, 12.0, 3, &mut out);
        assert_eq!(out[0], Complex64 { re: 0.2, im: 0.0 });
        assert_eq!(out[bins - 1], Complex64 { re: -0.1, im: 0.0 });
        assert!(half_spectrum_norm(&out) <= half_spectrum_norm(&input) + 1e-14);
    }
}
