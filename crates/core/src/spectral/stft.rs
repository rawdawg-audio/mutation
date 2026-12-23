//! The fixed real-input STFT and its weighted overlap-add inverse (TDD 3.1).
//!
//! Analysis: `C[k] = (-1)^k * DFT(x[m] * w[m])[k] / N` with the periodic
//! square-root Hann window `w`. Synthesis: undo the centering, force DC and
//! Nyquist real, inverse real FFT (unnormalized: the `1/N` is already in the
//! coefficients), multiply by `w[m] / 2` and add into the overlap ring. For
//! `H = N / 4` the squared window sums to exactly 2 over four hops, so an
//! unmodified spectrum reconstructs the input.
//!
//! All buffers and both FFT plans are built in [`Stft::new`]; `analyze` and
//! `synthesize` only use prepared scratch and never allocate.

use super::Complex64;
use realfft::{ComplexToReal, RealFftPlanner, RealToComplex};
use std::sync::Arc;

/// Why an STFT could not be built.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum StftError {
    /// `n` must be a multiple of 4 and at least 8.
    BadSize,
}

/// One analysis/synthesis pair with its scratch.
pub struct Stft {
    n: usize,
    window: Box<[f64]>,
    forward: Arc<dyn RealToComplex<f64>>,
    inverse: Arc<dyn ComplexToReal<f64>>,
    forward_scratch: Box<[Complex64]>,
    inverse_scratch: Box<[Complex64]>,
    time: Box<[f64]>,
    spec: Box<[Complex64]>,
}

impl std::fmt::Debug for Stft {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Stft").field("n", &self.n).finish()
    }
}

/// The periodic square-root Hann window of length `n`.
pub fn sqrt_hann(n: usize) -> Vec<f64> {
    (0..n).map(|m| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * m as f64 / n as f64).cos()).max(0.0).sqrt()).collect()
}

impl Stft {
    /// Plans both transforms for frame length `n` (hop `n / 4`).
    pub fn new(n: usize) -> Result<Stft, StftError> {
        if n < 8 || n % 4 != 0 {
            return Err(StftError::BadSize);
        }
        let mut planner = RealFftPlanner::<f64>::new();
        let forward = planner.plan_fft_forward(n);
        let inverse = planner.plan_fft_inverse(n);
        let zero = Complex64 { re: 0.0, im: 0.0 };
        Ok(Stft {
            n,
            window: sqrt_hann(n).into_boxed_slice(),
            forward_scratch: vec![zero; forward.get_scratch_len()].into_boxed_slice(),
            inverse_scratch: vec![zero; inverse.get_scratch_len()].into_boxed_slice(),
            forward,
            inverse,
            time: vec![0.0; n].into_boxed_slice(),
            spec: vec![zero; n / 2 + 1].into_boxed_slice(),
        })
    }

    /// Frame length `N`.
    #[inline]
    pub fn size(&self) -> usize {
        self.n
    }

    /// Number of half-spectrum bins `N / 2 + 1`.
    #[inline]
    pub fn bins(&self) -> usize {
        self.n / 2 + 1
    }

    /// The analysis (and synthesis) window.
    #[inline]
    pub fn window(&self) -> &[f64] {
        &self.window
    }

    /// Bytes held by this STFT's buffers (plans excluded).
    pub fn buffer_bytes(&self) -> usize {
        (self.window.len() + self.time.len()) * 8 + (self.forward_scratch.len() + self.inverse_scratch.len() + self.spec.len()) * 16
    }

    /// Analyzes the `N` samples of `ring` that start at `start` (wrapping)
    /// into `out` (centered, normalized). Returns `false` and writes zeros
    /// if the transform failed or produced a non-finite value.
    pub fn analyze(&mut self, ring: &[f32], start: usize, out: &mut [Complex64]) -> bool {
        let n = self.n;
        debug_assert!(ring.len() == n && out.len() == n / 2 + 1 && start < n);
        let first = n - start;
        for m in 0..first {
            self.time[m] = ring[start + m] as f64 * self.window[m];
        }
        for m in first..n {
            self.time[m] = ring[m - first] as f64 * self.window[m];
        }
        let ok = self.forward.process_with_scratch(&mut self.time, out, &mut self.forward_scratch).is_ok();
        let scale = 1.0 / n as f64;
        let mut finite = ok;
        for (k, c) in out.iter_mut().enumerate() {
            let s = if k & 1 == 0 { scale } else { -scale };
            c.re *= s;
            c.im *= s;
            finite &= c.re.is_finite() && c.im.is_finite();
        }
        if !finite {
            out.fill(Complex64 { re: 0.0, im: 0.0 });
        }
        finite
    }

    /// Reconstructs one frame from the centered spectrum `spec` and adds it
    /// into the overlap ring `ola` starting at `start` (wrapping). Returns
    /// `false` and adds nothing if the result was not finite.
    pub fn synthesize(&mut self, spec: &[Complex64], ola: &mut [f64], start: usize) -> bool {
        let n = self.n;
        let bins = n / 2 + 1;
        debug_assert!(spec.len() == bins && ola.len() == n && start < n);
        for k in 0..bins {
            let c = spec[k];
            self.spec[k] = if k & 1 == 0 { c } else { -c };
        }
        // Real input needs real DC and Nyquist bins.
        self.spec[0].im = 0.0;
        self.spec[bins - 1].im = 0.0;
        let ok = self.inverse.process_with_scratch(&mut self.spec, &mut self.time, &mut self.inverse_scratch).is_ok();
        let mut finite = ok;
        for m in 0..n {
            let v = self.time[m] * self.window[m] * 0.5;
            finite &= v.is_finite();
            self.time[m] = v;
        }
        if !finite {
            return false;
        }
        let first = n - start;
        for m in 0..first {
            ola[start + m] += self.time[m];
        }
        for m in first..n {
            ola[m - first] += self.time[m];
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn window_is_periodic_sqrt_hann_and_its_square_sums_to_two() {
        for n in [8usize, 64, 2048] {
            let w = sqrt_hann(n);
            assert_eq!(w[0], 0.0);
            assert!((w[n / 2] - 1.0).abs() < 1e-15);
            // Periodic, not symmetric: w[n] would be 0, w[n-1] is not.
            assert!(w[n - 1] > 0.0);
            let h = n / 4;
            for m in 0..h {
                let s: f64 = (0..4).map(|q| w[m + q * h] * w[m + q * h]).sum();
                assert!((s - 2.0).abs() < 4e-15, "n={n} m={m} s={s}");
            }
        }
    }

    #[test]
    fn sizes_that_cannot_overlap_by_four_are_refused() {
        assert_eq!(Stft::new(6).err(), Some(StftError::BadSize));
        assert_eq!(Stft::new(4).err(), Some(StftError::BadSize));
        assert!(Stft::new(8).is_ok());
    }

    #[test]
    fn a_bin_centred_cosine_has_the_documented_coefficient() {
        // x[m] = a cos(2 pi k0 m / N + phi): |C[k0]| = a * mean(w) / 2 and the
        // centered phase is the phase of the cosine at the window centre.
        // (Far from DC and Nyquist, so the image of the negative frequency,
        // which falls off with the square of the distance, is negligible.)
        let n = 2048;
        let mut st = Stft::new(n).unwrap();
        let (a, k0, phi) = (0.5f64, 300usize, 0.3f64);
        let ring: Vec<f32> =
            (0..n).map(|m| (a * (2.0 * std::f64::consts::PI * k0 as f64 * m as f64 / n as f64 + phi).cos()) as f32).collect();
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; n / 2 + 1];
        assert!(st.analyze(&ring, 0, &mut out));
        let mean_w: f64 = st.window().iter().sum::<f64>() / n as f64;
        assert!((out[k0].norm() - a * mean_w / 2.0).abs() < 2e-6, "{} vs {}", out[k0].norm(), a * mean_w / 2.0);
        let centre_phase = phi + std::f64::consts::PI * k0 as f64;
        let d = (out[k0].arg() - centre_phase).rem_euclid(2.0 * std::f64::consts::PI);
        assert!(d < 1e-5 || d > 2.0 * std::f64::consts::PI - 1e-5, "phase off by {d}");
        assert!((mean_w - 2.0 / std::f64::consts::PI).abs() < 1e-6, "mean of the window is 2 / pi");
    }

    #[test]
    fn non_finite_spectra_add_nothing() {
        let n = 16;
        let mut st = Stft::new(n).unwrap();
        let mut spec = vec![Complex64 { re: 0.0, im: 0.0 }; n / 2 + 1];
        spec[3].re = f64::NAN;
        let mut ola = vec![0.25; n];
        assert!(!st.synthesize(&spec, &mut ola, 5));
        assert!(ola.iter().all(|v| *v == 0.25));
    }
}
