//! The spectral side of the engine: one fixed STFT/WOLA pair and the
//! operators that reshape its half spectra (TDD sections 3 and 4).
//!
//! Every operator is a plain function or small state machine over slices of
//! centered, normalized half-spectrum coefficients, so the acceptance tests
//! can drive each of them on tiny spectra against an independent model. The
//! engine composes them in the one fixed order.

pub mod diffusion;
pub mod erosion;
pub mod feedback;
pub mod phase;
pub mod replicate;
pub mod stft;
pub mod telemetry;
pub mod transient;
pub mod warp;

pub use realfft::num_complex::Complex64;

/// FFT size `N`. Fixed: it is also the reported latency.
pub const FFT_SIZE: usize = 2048;
/// Hop `H = N / 4`.
pub const HOP: usize = FFT_SIZE / 4;
/// Number of non-redundant bins `K = N / 2 + 1`.
pub const BINS: usize = FFT_SIZE / 2 + 1;

/// A coefficient magnitude below this is treated as "nothing there" by the
/// phase and peak logic (normalized coefficient units, about -160 dBFS).
pub const MAG_FLOOR: f64 = 1e-8;

/// Complex zero.
pub const ZERO: Complex64 = Complex64 { re: 0.0, im: 0.0 };

/// `i^n` for any integer `n` (exact: one of `1, i, -1, -i`).
#[inline]
pub fn i_pow(n: i64) -> Complex64 {
    match n.rem_euclid(4) {
        0 => Complex64 { re: 1.0, im: 0.0 },
        1 => Complex64 { re: 0.0, im: 1.0 },
        2 => Complex64 { re: -1.0, im: 0.0 },
        _ => Complex64 { re: 0.0, im: -1.0 },
    }
}

/// Multiplies by `i^n` exactly (a swap and sign changes, no rounding).
#[inline]
pub fn mul_i_pow(c: Complex64, n: i64) -> Complex64 {
    match n.rem_euclid(4) {
        0 => c,
        1 => Complex64 { re: -c.im, im: c.re },
        2 => Complex64 { re: -c.re, im: -c.im },
        _ => Complex64 { re: c.im, im: -c.re },
    }
}

/// `B(C)`: the sum of the absolute values of a half spectrum, the norm of
/// the feedback bound (TDD 4.6).
pub fn half_spectrum_norm(c: &[Complex64]) -> f64 {
    c.iter().map(|z| z.norm()).sum()
}

/// Weight of a transformed (moved) contribution arriving at bin `d` of a
/// `bins`-long half spectrum: `0` on DC and Nyquist, one half next to them,
/// `1` elsewhere, `0` outside. Transformed content never reaches the two
/// real endpoint bins and fades over the two bins next to each.
#[inline]
pub fn edge_taper(d: i64, bins: usize) -> f64 {
    let last = bins as i64 - 1;
    if d <= 0 || d >= last {
        0.0
    } else if d == 1 || d == last - 1 {
        0.5
    } else {
        1.0
    }
}

/// `x * x * (3 - 2 x)` on `x` clamped to `[0, 1]` between two edges.
#[inline]
pub fn smoothstep(edge0: f64, edge1: f64, x: f64) -> f64 {
    let t = ((x - edge0) / (edge1 - edge0)).max(0.0).min(1.0);
    t * t * (3.0 - 2.0 * t)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sizes_are_the_contract() {
        assert_eq!((FFT_SIZE, HOP, BINS), (2048, 512, 1025));
    }

    #[test]
    fn i_pow_is_exact_for_negative_and_large_exponents() {
        let one = Complex64 { re: 1.0, im: 0.0 };
        for n in -9i64..=9 {
            let want = match n.rem_euclid(4) {
                0 => (1.0, 0.0),
                1 => (0.0, 1.0),
                2 => (-1.0, 0.0),
                _ => (0.0, -1.0),
            };
            assert_eq!((i_pow(n).re, i_pow(n).im), want);
            assert_eq!(mul_i_pow(one, n), i_pow(n));
            let c = Complex64 { re: 0.3, im: -0.7 };
            assert_eq!(mul_i_pow(c, n), c * i_pow(n));
        }
    }

    #[test]
    fn taper_and_smoothstep_edges() {
        assert_eq!(edge_taper(0, 9), 0.0);
        assert_eq!(edge_taper(1, 9), 0.5);
        assert_eq!(edge_taper(2, 9), 1.0);
        assert_eq!(edge_taper(6, 9), 1.0);
        assert_eq!(edge_taper(7, 9), 0.5);
        assert_eq!(edge_taper(8, 9), 0.0);
        assert_eq!(edge_taper(-3, 9), 0.0);
        assert_eq!(edge_taper(12, 9), 0.0);
        assert_eq!(smoothstep(0.2, 0.4, 0.1), 0.0);
        assert_eq!(smoothstep(0.2, 0.4, 0.5), 1.0);
        assert!((smoothstep(0.2, 0.4, 0.3) - 0.5).abs() < 1e-12);
    }
}
