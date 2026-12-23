//! Warp: the three frequency maps and the fade that makes a mode change
//! click-free (TDD 4.1).
//!
//! The maps are pure functions of a frequency in hertz. The engine, the
//! editor's transfer curve and the tests all call these same functions, so a
//! drawn curve is the map the audio takes.

use crate::params::WARP_MODE_COUNT;

/// The Warp submode.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WarpMode {
    /// `f' = P * (f / P)^(2^(2 S))`.
    Bend = 0,
    /// `f' = f + 2000 * S` hertz.
    Translate = 1,
    /// `f' = 2 P - f`.
    Mirror = 2,
}

/// Hertz moved by Translate at `Shape = 1`.
pub const TRANSLATE_SPAN_HZ: f64 = 2000.0;

impl WarpMode {
    /// From the plain parameter value (rounded and clamped).
    pub fn from_plain(v: f64) -> WarpMode {
        match if v.is_finite() { v.round().clamp(0.0, (WARP_MODE_COUNT - 1) as f64) as u8 } else { 0 } {
            1 => WarpMode::Translate,
            2 => WarpMode::Mirror,
            _ => WarpMode::Bend,
        }
    }

    /// `true` if the map reverses the order of frequencies (Mirror).
    #[inline]
    pub fn reverses(self) -> bool {
        matches!(self, WarpMode::Mirror)
    }

    /// `true` if this mode with this Shape maps every frequency to itself,
    /// in which case the warped route is not used at all and the original
    /// spectrum passes unchanged.
    #[inline]
    pub fn is_identity(self, shape: f64) -> bool {
        !matches!(self, WarpMode::Mirror) && shape == 0.0
    }
}

/// The largest usable pivot at this sample rate: two bins below Nyquist.
#[inline]
pub fn pivot_limit_hz(sample_rate: f64, fft_size: usize) -> f64 {
    sample_rate * 0.5 - 2.0 * sample_rate / fft_size as f64
}

/// The warp map in hertz. Returns the mapped frequency, which may be
/// non-positive, above Nyquist or non-finite: the caller drops such
/// contributions, it never folds or clamps them into the band.
#[inline]
pub fn warp_hz(mode: WarpMode, shape: f64, pivot_hz: f64, f_hz: f64) -> f64 {
    match mode {
        WarpMode::Bend => {
            if f_hz <= 0.0 {
                return f_hz;
            }
            let exponent = (2.0 * shape).exp2();
            pivot_hz * (f_hz / pivot_hz).powf(exponent)
        }
        WarpMode::Translate => f_hz + TRANSLATE_SPAN_HZ * shape,
        WarpMode::Mirror => 2.0 * pivot_hz - f_hz,
    }
}

/// `true` if a mapped position (in bins) is a legal target: finite and
/// strictly inside the band.
#[inline]
pub fn in_band(bin: f64, bins: usize) -> bool {
    bin.is_finite() && bin > 0.0 && bin < (bins - 1) as f64
}

/// Fades the warped contribution out over two frames, switches the mode
/// while it is silent, and fades it back in over two frames. The most
/// recently requested mode always wins; a request to return to the mode
/// still playing simply fades back in.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ModeFade {
    active: WarpMode,
    /// Fade position in half steps: 2 = full, 1 = half, 0 = silent.
    level: u8,
}

impl ModeFade {
    /// Starts fully faded in on `mode`.
    pub fn new(mode: WarpMode) -> ModeFade {
        ModeFade { active: mode, level: 2 }
    }

    /// The mode the warped route uses in this frame.
    #[inline]
    pub fn mode(&self) -> WarpMode {
        self.active
    }

    /// Gain of the warped route in this frame (`0`, `0.5` or `1`).
    #[inline]
    pub fn gain(&self) -> f64 {
        self.level as f64 * 0.5
    }

    /// `true` if `requested` is the playing mode and it is fully faded in:
    /// another frame would change nothing.
    #[inline]
    pub fn is_settled(&self, requested: WarpMode) -> bool {
        self.active == requested && self.level == 2
    }

    /// Advances one frame towards `requested` and returns
    /// `(mode, gain, switched)` for this frame. `switched` is `true` in the
    /// one silent frame in which the mode changed: the warped routes' phases
    /// are reset there.
    pub fn step(&mut self, requested: WarpMode) -> (WarpMode, f64, bool) {
        let mut switched = false;
        if requested != self.active {
            if self.level > 0 {
                self.level -= 1;
            }
            if self.level == 0 {
                self.active = requested;
                switched = true;
            }
        } else if self.level < 2 {
            self.level += 1;
        }
        (self.active, self.gain(), switched)
    }

    /// Jumps to `mode`, fully faded in (reset and patch load at rest).
    pub fn set(&mut self, mode: WarpMode) {
        *self = ModeFade::new(mode);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn maps_match_their_formulas() {
        // Bend: identity at S = 0 and at the pivot; exponent 4 at S = 1.
        for f in [50.0, 440.0, 1000.0, 9000.0] {
            assert!((warp_hz(WarpMode::Bend, 0.0, 1000.0, f) - f).abs() < 1e-9);
        }
        assert!((warp_hz(WarpMode::Bend, 0.7, 1000.0, 1000.0) - 1000.0).abs() < 1e-9);
        assert!((warp_hz(WarpMode::Bend, 1.0, 1000.0, 2000.0) - 16000.0).abs() < 1e-6);
        assert!((warp_hz(WarpMode::Bend, -1.0, 1000.0, 16000.0) - 2000.0).abs() < 1e-6);
        assert!((warp_hz(WarpMode::Bend, 0.5, 500.0, 250.0) - 125.0).abs() < 1e-9);
        // Translate: uniform shift in hertz, pivot ignored.
        assert_eq!(warp_hz(WarpMode::Translate, 0.25, 123.0, 440.0), 940.0);
        assert_eq!(warp_hz(WarpMode::Translate, -1.0, 8000.0, 440.0), -1560.0);
        // Mirror: reflection, shape ignored.
        assert_eq!(warp_hz(WarpMode::Mirror, 0.9, 1000.0, 300.0), 1700.0);
        assert_eq!(warp_hz(WarpMode::Mirror, -0.9, 1000.0, 2500.0), -500.0);
    }

    #[test]
    fn bend_is_monotonic_for_every_shape() {
        for s in [-1.0, -0.5, -0.01, 0.01, 0.5, 1.0] {
            let mut last = 0.0;
            for i in 1..2000 {
                let f = i as f64 * 11.0;
                let m = warp_hz(WarpMode::Bend, s, 1000.0, f);
                assert!(m > last, "s={s} f={f}");
                last = m;
            }
        }
    }

    #[test]
    fn identity_and_band_tests() {
        assert!(WarpMode::Bend.is_identity(0.0));
        assert!(WarpMode::Translate.is_identity(0.0));
        assert!(!WarpMode::Mirror.is_identity(0.0));
        assert!(!WarpMode::Bend.is_identity(1e-9));
        assert!(in_band(0.5, 1025) && in_band(1023.9, 1025));
        assert!(!in_band(0.0, 1025) && !in_band(1024.0, 1025) && !in_band(-3.0, 1025));
        assert!(!in_band(f64::NAN, 1025) && !in_band(f64::INFINITY, 1025));
        assert_eq!(WarpMode::from_plain(1.4), WarpMode::Translate);
        assert_eq!(WarpMode::from_plain(9.0), WarpMode::Mirror);
        assert_eq!(WarpMode::from_plain(f64::NAN), WarpMode::Bend);
        assert!((pivot_limit_hz(48000.0, 2048) - (24000.0 - 46.875)).abs() < 1e-9);
    }

    #[test]
    fn mode_change_fades_out_two_frames_switches_and_fades_in_two() {
        let mut f = ModeFade::new(WarpMode::Bend);
        assert_eq!(f.step(WarpMode::Bend), (WarpMode::Bend, 1.0, false));
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Bend, 0.5, false));
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Mirror, 0.0, true));
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Mirror, 0.5, false));
        assert!(!f.is_settled(WarpMode::Mirror), "one more frame to full");
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Mirror, 1.0, false));
        assert!(f.is_settled(WarpMode::Mirror) && !f.is_settled(WarpMode::Bend));
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Mirror, 1.0, false));
    }

    #[test]
    fn rapid_changes_honour_the_latest_request() {
        let mut f = ModeFade::new(WarpMode::Bend);
        // Asked to leave, then asked to stay: fades back in without switching.
        assert_eq!(f.step(WarpMode::Translate), (WarpMode::Bend, 0.5, false));
        assert_eq!(f.step(WarpMode::Bend), (WarpMode::Bend, 1.0, false));
        // Target changes while fading out: the latest one is taken at silence.
        assert_eq!(f.step(WarpMode::Translate), (WarpMode::Bend, 0.5, false));
        assert_eq!(f.step(WarpMode::Mirror), (WarpMode::Mirror, 0.0, true));
        // Target changes again while silent: switches again, stays silent.
        assert_eq!(f.step(WarpMode::Translate), (WarpMode::Translate, 0.0, true));
        assert_eq!(f.step(WarpMode::Translate), (WarpMode::Translate, 0.5, false));
        // And while fading in: back out.
        assert_eq!(f.step(WarpMode::Bend), (WarpMode::Bend, 0.0, true));
        assert_eq!(f.step(WarpMode::Bend), (WarpMode::Bend, 0.5, false));
        assert_eq!(f.step(WarpMode::Bend), (WarpMode::Bend, 1.0, false));
    }
}
