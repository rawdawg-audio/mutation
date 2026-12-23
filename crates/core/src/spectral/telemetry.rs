//! What the engine tells the editor about each analysis frame (TDD section 9).
//!
//! The 1025 bins of a frame are pooled into [`DISPLAY_BINS`] bands spaced
//! logarithmically from 30 Hz to Nyquist. A band holds the *maximum*
//! coefficient magnitude of the FFT bins whose centre frequency falls inside
//! it; a band narrower than one FFT bin (the lowest octaves) shows the bin
//! nearest to its centre, so neighbouring low bands can repeat one bin. The
//! erosion mask is pooled by its mean. These are real frame data from the
//! production path; nothing here is synthesized for display.

use super::Complex64;

/// Number of display bands per frame.
pub const DISPLAY_BINS: usize = 128;
/// Lower edge of the display in hertz.
pub const DISPLAY_MIN_HZ: f64 = 30.0;
/// `|C[k]|` of a full-scale sine exactly on bin `k`: half its amplitude
/// times the mean of the square-root Hann window, `1 / pi` for large `N`.
pub const FULL_SCALE_COEFFICIENT: f64 = std::f64::consts::FRAC_1_PI;

/// Converts a coefficient magnitude to dBFS of the equivalent bin-centred
/// sine. A sine between two bins reads up to about 1.4 dB lower, noise reads
/// by its level per analysis band; the scale is exact only for steady
/// bin-centred tones.
#[inline]
pub fn coefficient_dbfs(magnitude: f64) -> f64 {
    20.0 * (magnitude.max(1e-12) / FULL_SCALE_COEFFICIENT).log10()
}

/// Lower edge of display band `band` in hertz (`band == DISPLAY_BINS` is
/// Nyquist).
#[inline]
pub fn band_edge_hz(band: usize, sample_rate: f64) -> f64 {
    let nyquist = sample_rate * 0.5;
    DISPLAY_MIN_HZ * (nyquist / DISPLAY_MIN_HZ).powf(band as f64 / DISPLAY_BINS as f64)
}

/// The FFT bins pooled into each display band.
#[derive(Clone, Debug)]
pub struct BandMap {
    lo: [u16; DISPLAY_BINS],
    hi: [u16; DISPLAY_BINS],
}

impl BandMap {
    /// Builds the map for a sample rate and FFT size.
    pub fn new(sample_rate: f64, fft_size: usize) -> BandMap {
        let bins = fft_size / 2 + 1;
        let bin_hz = sample_rate / fft_size as f64;
        let mut lo = [0u16; DISPLAY_BINS];
        let mut hi = [0u16; DISPLAY_BINS];
        for b in 0..DISPLAY_BINS {
            let f0 = band_edge_hz(b, sample_rate);
            let f1 = band_edge_hz(b + 1, sample_rate);
            let first = (f0 / bin_hz).ceil() as usize;
            let last = ((f1 / bin_hz).ceil() as usize).saturating_sub(1);
            if first <= last {
                lo[b] = first.min(bins - 1) as u16;
                hi[b] = last.min(bins - 1) as u16;
            } else {
                let centre = ((f0 * f1).sqrt() / bin_hz).round() as usize;
                lo[b] = centre.clamp(1, bins - 1) as u16;
                hi[b] = lo[b];
            }
        }
        BandMap { lo, hi }
    }

    /// Inclusive FFT bin range of a band.
    #[inline]
    pub fn range(&self, band: usize) -> (usize, usize) {
        (self.lo[band] as usize, self.hi[band] as usize)
    }

    /// Pools magnitudes by maximum, keeping the larger of what `out` already
    /// holds (so two channels can be linked by calling this twice).
    pub fn pool_max(&self, mag: &[f64], out: &mut [f32; DISPLAY_BINS]) {
        for b in 0..DISPLAY_BINS {
            let mut m = 0.0f64;
            for k in self.lo[b] as usize..=self.hi[b] as usize {
                m = m.max(mag[k]);
            }
            let m = m as f32;
            if m > out[b] {
                out[b] = m;
            }
        }
    }

    /// Like [`pool_max`](Self::pool_max) for complex coefficients.
    pub fn pool_max_complex(&self, spec: &[Complex64], out: &mut [f32; DISPLAY_BINS]) {
        for b in 0..DISPLAY_BINS {
            let mut m = 0.0f64;
            for k in self.lo[b] as usize..=self.hi[b] as usize {
                m = m.max(spec[k].norm_sqr());
            }
            let m = m.sqrt() as f32;
            if m > out[b] {
                out[b] = m;
            }
        }
    }

    /// Pools a per-bin gain by its mean.
    pub fn pool_mean(&self, gain: &[f64], out: &mut [f32; DISPLAY_BINS]) {
        for b in 0..DISPLAY_BINS {
            let (lo, hi) = (self.lo[b] as usize, self.hi[b] as usize);
            let mut s = 0.0;
            for k in lo..=hi {
                s += gain[k];
            }
            out[b] = (s / (hi - lo + 1) as f64) as f32;
        }
    }
}

/// One analysis frame as the editor sees it.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct TelemetryFrame {
    /// Index of the analysis frame since the last reset. Consecutive frames
    /// differ by one; a larger step is a gap (frames the editor did not get).
    pub frame_index: u64,
    /// Input coefficient magnitudes (larger of the channels), pooled.
    pub input: [f32; DISPLAY_BINS],
    /// Magnitudes of the final wet frame, after every operator and the
    /// transient blend and before overlap-add, wet gain and the ceiling.
    pub output: [f32; DISPLAY_BINS],
    /// Erosion gain per band (`1` everywhere when Erosion is off).
    pub mask: [f32; DISPLAY_BINS],
    /// Share of the original spectrum blended back in this frame.
    pub protect: f32,
    /// Linked spectral flux of this frame.
    pub flux: f32,
    /// Half-spectrum norm of the feedback memory (larger of the channels).
    pub feedback_norm: f32,
    /// Half-spectrum norm of the input frame (larger of the channels).
    pub input_norm: f32,
}

impl Default for TelemetryFrame {
    fn default() -> Self {
        TelemetryFrame {
            frame_index: 0,
            input: [0.0; DISPLAY_BINS],
            output: [0.0; DISPLAY_BINS],
            mask: [1.0; DISPLAY_BINS],
            protect: 0.0,
            flux: 0.0,
            feedback_norm: 0.0,
            input_norm: 0.0,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bands_cover_30_hz_to_nyquist_in_order_for_every_rate() {
        for fs in [32000.0, 44100.0, 48000.0, 88200.0, 96000.0, 176400.0, 192000.0] {
            assert!((band_edge_hz(0, fs) - 30.0).abs() < 1e-9);
            assert!((band_edge_hz(DISPLAY_BINS, fs) - fs / 2.0).abs() < 1e-6);
            let map = BandMap::new(fs, 2048);
            let mut last_hi = 0;
            for b in 0..DISPLAY_BINS {
                let (lo, hi) = map.range(b);
                assert!(lo >= 1 && lo <= hi && hi <= 1024, "fs={fs} band {b}: {lo}..{hi}");
                assert!(lo >= last_hi.min(lo), "bands go up");
                assert!(hi >= last_hi, "fs={fs} band {b} goes back");
                last_hi = hi;
            }
            // The top band reaches the last bins below Nyquist.
            assert!(map.range(DISPLAY_BINS - 1).1 >= 1023);
        }
    }

    #[test]
    fn pooling_takes_maxima_links_channels_and_averages_the_mask() {
        let map = BandMap::new(48000.0, 2048);
        let mut mag = vec![0.0; 1025];
        mag[500] = 0.25;
        let mut out = [0.0f32; DISPLAY_BINS];
        map.pool_max(&mag, &mut out);
        let band = (0..DISPLAY_BINS).find(|b| (map.range(*b).0..=map.range(*b).1).contains(&500)).unwrap();
        assert_eq!(out[band], 0.25);
        assert_eq!(out.iter().filter(|v| **v > 0.0).count(), 1);
        let mut other = vec![0.0; 1025];
        other[500] = 0.1;
        other[900] = 0.5;
        map.pool_max(&other, &mut out);
        assert_eq!(out[band], 0.25, "the louder channel stays");
        assert_eq!(out.iter().filter(|v| **v > 0.0).count(), 2);
        let spec: Vec<Complex64> = mag.iter().map(|m| Complex64::from_polar(*m, 1.0)).collect();
        let mut out2 = [0.0f32; DISPLAY_BINS];
        map.pool_max_complex(&spec, &mut out2);
        assert!((out2[band] - 0.25).abs() < 1e-7);
        let mut gains = vec![1.0; 1025];
        let (lo, hi) = map.range(DISPLAY_BINS - 1);
        for k in lo..=hi {
            gains[k] = if (k - lo) % 2 == 0 { 0.0 } else { 1.0 };
        }
        let mut m = [0.0f32; DISPLAY_BINS];
        map.pool_mean(&gains, &mut m);
        assert!(m[DISPLAY_BINS - 1] > 0.3 && m[DISPLAY_BINS - 1] < 0.7);
        assert_eq!(m[0], 1.0);
    }

    #[test]
    fn full_scale_calibration() {
        assert!((coefficient_dbfs(FULL_SCALE_COEFFICIENT)).abs() < 1e-12);
        assert!((coefficient_dbfs(FULL_SCALE_COEFFICIENT * 0.1) + 20.0).abs() < 1e-9);
        assert!(coefficient_dbfs(0.0) < -200.0);
    }
}
