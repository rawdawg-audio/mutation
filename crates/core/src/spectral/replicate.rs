//! Warp and Replication as one fused route-scatter pass (TDD 3.2, 4.1, 4.2).
//!
//! Conceptually the spectrum is first split into an identity part `(1 - W)`
//! and a warped part `W`, and each part then into a main branch `(1 - R)`
//! and two replicas `R / 2` at `2^(+I/12)` and `2^(-I/12)` times its
//! frequencies. That is six routes with weights that sum to one. The
//! identity main route is the original complex spectrum, untouched. The
//! other five move whole spectral lobes: every interior bin belongs to its
//! nearest magnitude peak, the lobe keeps its shape (reversed under Mirror),
//! and one propagated phase per route and peak advances by the *mapped*
//! instantaneous frequency of that peak, so a moved partial keeps a
//! coherent phase path from frame to frame instead of inheriting the phase
//! of whatever happened to be in the destination bin.
//!
//! Scatter weights are non-negative and sum to at most one per source bin
//! (linear interpolation between the two destination bins, times the
//! boundary taper, times the route weight): the pass cannot increase the
//! half-spectrum norm. Content mapped out of the band is dropped, never
//! folded back.

use super::phase::{instantaneous_bin, match_previous, wrap_pi, Peaks};
use super::warp::{in_band, warp_hz, WarpMode};
use super::{edge_taper, Complex64};
use std::f64::consts::PI;

/// Number of transformed routes (the sixth route is the direct spectrum).
pub const ROUTES: usize = 5;

/// A peak below this magnitude (normalized coefficient, about -140 dBFS)
/// does not anchor a lobe.
pub const PEAK_FLOOR: f64 = 1e-7;

/// Index of each transformed route.
pub mod route {
    /// Warped, main branch.
    pub const WARP_MAIN: usize = 0;
    /// Unwarped, upper replica.
    pub const PLAIN_UP: usize = 1;
    /// Unwarped, lower replica.
    pub const PLAIN_DOWN: usize = 2;
    /// Warped, upper replica.
    pub const WARP_UP: usize = 3;
    /// Warped, lower replica.
    pub const WARP_DOWN: usize = 4;
}

/// Where a moved lobe is centred.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// The peak *bin* is mapped and the lobe keeps its offsets from that bin
    /// (the literal rule of TDD 3.2).
    PeakBin,
    /// The lobe's measured centre (the peak's instantaneous frequency) is
    /// mapped, so the lobe lands on the frequency its phase advances at.
    /// Identical to `PeakBin` wherever the map has slope one.
    Instantaneous,
}

/// Frame controls of the pass.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RemapControls {
    pub mode: WarpMode,
    /// Warp weight `W` in `[0, 1]`: the smoothed Warp amount, or zero
    /// whenever the map is the identity.
    pub warp: f64,
    /// Gain of the three warped routes during a mode change (`1`, `0.5` or
    /// `0`). The unwarped routes keep their weights while it is below one.
    pub fade: f64,
    pub shape: f64,
    pub pivot_hz: f64,
    /// Replication `R` in `[0, 0.8]`.
    pub replication: f64,
    /// Replica frequency ratio `2^(I / 12)`.
    pub ratio: f64,
    /// Width of one bin in hertz, `fs / N`.
    pub bin_hz: f64,
}

impl RemapControls {
    /// `true` if the pass leaves the spectrum untouched.
    #[inline]
    pub fn is_neutral(&self) -> bool {
        self.warp == 0.0 && self.replication == 0.0
    }
}

/// The weight of the direct spectrum and of each transformed route. They
/// are non-negative and sum to one when `fade` is one and to less while the
/// warped routes are faded for a mode change.
#[inline]
pub fn route_weights(warp: f64, replication: f64, fade: f64) -> (f64, [f64; ROUTES]) {
    let w = warp.max(0.0).min(1.0);
    let r = replication.max(0.0).min(1.0);
    let g = fade.max(0.0).min(1.0);
    let half = 0.5 * r;
    ((1.0 - w) * (1.0 - r), [g * w * (1.0 - r), (1.0 - w) * half, (1.0 - w) * half, g * w * half, g * w * half])
}

/// `true` for the routes that go through the warp map.
#[inline]
pub fn route_is_warped(r: usize) -> bool {
    matches!(r, route::WARP_MAIN | route::WARP_UP | route::WARP_DOWN)
}

/// Maps a position in bins through route `r`. The result may be out of band
/// or non-finite; callers test it with [`in_band`].
#[inline]
pub fn map_bin(ctl: &RemapControls, r: usize, bin: f64) -> f64 {
    let f = bin * ctl.bin_hz;
    let g = if route_is_warped(r) { warp_hz(ctl.mode, ctl.shape, ctl.pivot_hz, f) } else { f };
    let h = match r {
        route::PLAIN_UP | route::WARP_UP => g * ctl.ratio,
        route::PLAIN_DOWN | route::WARP_DOWN => g / ctl.ratio,
        _ => g,
    };
    h / ctl.bin_hz
}

/// Per-channel state of the pass: this frame's and the previous frame's
/// peaks and one propagated phase per route and peak. Built once; `process`
/// never allocates.
#[derive(Clone, Debug)]
pub struct Remapper {
    bins: usize,
    peaks: Peaks,
    prev_peaks: Peaks,
    claimed: Box<[bool]>,
    /// Propagated phase per route, indexed by peak bin. NaN where the route
    /// had no legal target for that peak.
    phase: [Box<[f64]>; ROUTES],
    prev_phase: [Box<[f64]>; ROUTES],
    /// Routes that carried weight in the previous frame.
    live: [bool; ROUTES],
    have_prev: bool,
    placement: Placement,
}

impl Remapper {
    /// State for half spectra of `bins` bins.
    pub fn new(bins: usize) -> Remapper {
        let col = || vec![f64::NAN; bins].into_boxed_slice();
        Remapper {
            bins,
            peaks: Peaks::new(bins),
            prev_peaks: Peaks::new(bins),
            claimed: vec![false; bins].into_boxed_slice(),
            phase: std::array::from_fn(|_| col()),
            prev_phase: std::array::from_fn(|_| col()),
            live: [false; ROUTES],
            have_prev: false,
            placement: Placement::Instantaneous,
        }
    }

    /// Bytes held by this state.
    pub fn buffer_bytes(&self) -> usize {
        self.bins * (2 * ROUTES * 8 + 1 + 2) + (self.bins / 2 + 1) * 4
    }

    /// Chooses where moved lobes are centred (see [`Placement`]).
    pub fn set_placement(&mut self, placement: Placement) {
        self.placement = placement;
    }

    /// The placement rule in use.
    pub fn placement(&self) -> Placement {
        self.placement
    }

    /// Forgets all peaks and phases (reset, fault recovery).
    pub fn reset(&mut self) {
        self.peaks.clear();
        self.prev_peaks.clear();
        self.live = [false; ROUTES];
        self.have_prev = false;
    }

    /// Drops the propagated phases of the three warped routes only (Warp
    /// mode switch). The replica routes of the unwarped part keep theirs.
    pub fn reset_warped(&mut self) {
        for r in 0..ROUTES {
            if route_is_warped(r) {
                self.live[r] = false;
            }
        }
    }

    /// The peaks found in the most recent frame that ran the pass.
    pub fn peaks(&self) -> &Peaks {
        &self.peaks
    }

    /// Propagated phase of route `r` at peak bin `p` in the most recent
    /// frame (NaN if the route had no target there).
    pub fn route_phase(&self, r: usize, p: usize) -> f64 {
        self.phase[r][p]
    }

    /// Runs the pass on the centered spectrum `c` (previous frame `c_prev`,
    /// magnitudes `mag`) and writes the result to `out`.
    pub fn process(&mut self, c: &[Complex64], c_prev: &[Complex64], mag: &[f64], ctl: &RemapControls, out: &mut [Complex64]) {
        let bins = self.bins;
        debug_assert!(c.len() == bins && c_prev.len() == bins && mag.len() == bins && out.len() == bins);
        let (direct, weights) = route_weights(ctl.warp, ctl.replication, ctl.fade);
        // The direct route: the original complex spectrum, endpoints included.
        for k in 0..bins {
            out[k] = c[k] * direct;
        }
        if !weights.iter().any(|w| *w > 0.0) {
            // Nothing is moved: all routes are inactive and restart from the
            // source phase when they fade back in.
            self.live = [false; ROUTES];
            self.have_prev = false;
            return;
        }

        std::mem::swap(&mut self.peaks, &mut self.prev_peaks);
        std::mem::swap(&mut self.phase, &mut self.prev_phase);
        self.peaks.detect(mag, PEAK_FLOOR);
        self.claimed.fill(false);
        let reversed_mode = ctl.mode.reverses();

        for i in 0..self.peaks.bins().len() {
            let p = self.peaks.bins()[i] as usize;
            let matched = if self.have_prev { match_previous(&self.prev_peaks, &mut self.claimed, p) } else { None };
            let nu = instantaneous_bin(c[p], c_prev[p], p, bins);
            let theta = c[p].im.atan2(c[p].re);
            let (lo, hi) = self.peaks.group_range(i, bins);
            let source = nu.unwrap_or(p as f64);
            for r in 0..ROUTES {
                let w = weights[r];
                if !(w > 0.0) {
                    continue;
                }
                let reversed = reversed_mode && route_is_warped(r);
                let inst = map_bin(ctl, r, source);
                // Where the peak bin itself lands.
                let centre = match self.placement {
                    Placement::PeakBin => map_bin(ctl, r, p as f64),
                    Placement::Instantaneous => {
                        let lead = p as f64 - source;
                        if reversed {
                            inst - lead
                        } else {
                            inst + lead
                        }
                    }
                };
                if !in_band(centre, bins) || !in_band(inst, bins) {
                    self.phase[r][p] = f64::NAN;
                    continue;
                }
                let carried = match (matched, nu) {
                    (Some(q), Some(_)) if self.live[r] => self.prev_phase[r][q],
                    _ => f64::NAN,
                };
                let phi = if carried.is_finite() {
                    // 2 pi H f' / fs with f' in bins and H / N = 1 / 4.
                    wrap_pi(carried + inst * (PI / 2.0))
                } else if reversed {
                    wrap_pi(-theta)
                } else {
                    theta
                };
                self.phase[r][p] = phi;
                let rot = Complex64::from_polar(w, if reversed { phi + theta } else { phi - theta });
                let d0 = centre.floor();
                let frac = centre - d0;
                let d0 = d0 as i64;
                for s in lo..=hi {
                    let off = s as i64 - p as i64;
                    let (base, v) = if reversed { (d0 - off, c[s].conj() * rot) } else { (d0 + off, c[s] * rot) };
                    let wa = (1.0 - frac) * edge_taper(base, bins);
                    if wa > 0.0 {
                        out[base as usize] += v * wa;
                    }
                    let wb = frac * edge_taper(base + 1, bins);
                    if wb > 0.0 {
                        out[(base + 1) as usize] += v * wb;
                    }
                }
            }
        }
        for r in 0..ROUTES {
            self.live[r] = weights[r] > 0.0;
        }
        self.have_prev = true;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spectral::half_spectrum_norm;

    fn ctl(mode: WarpMode, warp: f64, shape: f64, replication: f64) -> RemapControls {
        RemapControls { mode, warp, fade: 1.0, shape, pivot_hz: 1000.0, replication, ratio: 2.0, bin_hz: 48000.0 / 2048.0 }
    }

    #[test]
    fn weights_are_convex() {
        for (w, r) in [(0.0, 0.0), (1.0, 0.8), (0.3, 0.5), (1.0, 0.0), (0.0, 0.8)] {
            let (d, t) = route_weights(w, r, 1.0);
            assert!(d >= 0.0 && t.iter().all(|x| *x >= 0.0));
            assert!((d + t.iter().sum::<f64>() - 1.0).abs() < 1e-15);
            // During a mode change only the warped routes are reduced.
            let (dh, th) = route_weights(w, r, 0.5);
            assert_eq!(dh, d);
            assert_eq!((th[route::PLAIN_UP], th[route::PLAIN_DOWN]), (t[route::PLAIN_UP], t[route::PLAIN_DOWN]));
            for q in [route::WARP_MAIN, route::WARP_UP, route::WARP_DOWN] {
                assert_eq!(th[q], 0.5 * t[q]);
            }
            let (_, t0) = route_weights(w, r, 0.0);
            assert_eq!((t0[route::WARP_MAIN], t0[route::WARP_UP], t0[route::WARP_DOWN]), (0.0, 0.0, 0.0));
        }
        assert_eq!(route_weights(0.0, 0.0, 1.0), (1.0, [0.0; ROUTES]));
        // Out-of-range inputs cannot produce a negative or expanding weight.
        let (d, t) = route_weights(7.0, -3.0, 9.0);
        assert_eq!((d, t), (0.0, [1.0, 0.0, 0.0, 0.0, 0.0]));
    }

    #[test]
    fn neutral_controls_copy_the_spectrum_bit_for_bit() {
        let bins = 65;
        let c: Vec<Complex64> = (0..bins).map(|k| Complex64::from_polar(0.01 + (k % 7) as f64 * 0.003, k as f64 * 0.37)).collect();
        let mag: Vec<f64> = c.iter().map(|z| z.norm()).collect();
        let mut out = vec![Complex64 { re: 9.0, im: 9.0 }; bins];
        let mut rm = Remapper::new(bins);
        let k = ctl(WarpMode::Bend, 0.0, 0.5, 0.0);
        assert!(k.is_neutral());
        rm.process(&c, &c, &mag, &k, &mut out);
        assert_eq!(out, c);
    }

    #[test]
    fn a_translated_lobe_lands_shifted_with_its_shape_and_never_grows_the_norm() {
        let bins = 129;
        let mut c = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        // A lobe at bin 40.
        c[39] = Complex64::from_polar(0.05, 0.4);
        c[40] = Complex64::from_polar(0.10, 0.4);
        c[41] = Complex64::from_polar(0.05, 0.4);
        let mag: Vec<f64> = c.iter().map(|z| z.norm()).collect();
        let prev = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut rm = Remapper::new(bins);
        // Shift by exactly 10 bins: 10 * bin_hz = 2000 * S.
        let mut k = ctl(WarpMode::Translate, 1.0, 0.0, 0.0);
        k.shape = 10.0 * k.bin_hz / 2000.0;
        rm.process(&c, &prev, &mag, &k, &mut out);
        for s in 0..bins {
            let want = if (49..=51).contains(&s) { c[s - 10] } else { Complex64 { re: 0.0, im: 0.0 } };
            assert!((out[s] - want).norm() < 1e-12, "bin {s}: {:?} vs {want:?}", out[s]);
        }
        assert!(half_spectrum_norm(&out) <= half_spectrum_norm(&c) + 1e-12);
    }

    #[test]
    fn out_of_band_targets_are_dropped_not_folded() {
        let bins = 129;
        let mut c = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        c[120] = Complex64::from_polar(0.1, 0.0);
        let mag: Vec<f64> = c.iter().map(|z| z.norm()).collect();
        let prev = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut out = vec![Complex64 { re: 1.0, im: 1.0 }; bins];
        let mut rm = Remapper::new(bins);
        let mut k = ctl(WarpMode::Translate, 1.0, 0.0, 0.0);
        k.shape = 20.0 * k.bin_hz / 2000.0; // 120 + 20 is past Nyquist (128)
        rm.process(&c, &prev, &mag, &k, &mut out);
        assert!(out.iter().all(|z| z.norm() == 0.0), "a folded alias would show up below Nyquist");
        assert!(rm.route_phase(route::WARP_MAIN, 120).is_nan());
    }

    #[test]
    fn mirror_reverses_the_lobe_and_conjugates_its_relative_phase() {
        let bins = 129;
        let mut c = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        c[29] = Complex64::from_polar(0.02, 0.9);
        c[30] = Complex64::from_polar(0.10, 0.5);
        c[31] = Complex64::from_polar(0.06, 0.2);
        let mag: Vec<f64> = c.iter().map(|z| z.norm()).collect();
        let prev = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut rm = Remapper::new(bins);
        let mut k = ctl(WarpMode::Mirror, 1.0, 0.0, 0.0);
        k.pivot_hz = 50.0 * k.bin_hz; // 2P - f: bin 30 -> bin 70
        rm.process(&c, &prev, &mag, &k, &mut out);
        // New peak: its phase starts at minus the source phase.
        assert!((out[70] - Complex64::from_polar(0.10, -0.5)).norm() < 1e-12);
        // Neighbours swap sides and keep their conjugated offset from the peak.
        assert!((out[71] - Complex64::from_polar(0.02, -0.9)).norm() < 1e-12);
        assert!((out[69] - Complex64::from_polar(0.06, -0.2)).norm() < 1e-12);
    }

    #[test]
    fn a_matched_peak_advances_by_the_mapped_instantaneous_frequency() {
        let bins = 129;
        let nu = 40.3; // source frequency in bins
        let frame = |j: f64| {
            let mut c = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
            let ph = 0.2 + j * nu * PI / 2.0;
            c[39] = Complex64::from_polar(0.03, ph);
            c[40] = Complex64::from_polar(0.10, ph);
            c[41] = Complex64::from_polar(0.06, ph);
            c
        };
        let mut rm = Remapper::new(bins);
        let k = ctl(WarpMode::Bend, 0.0, 0.0, 0.8);
        let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut prev = vec![Complex64 { re: 0.0, im: 0.0 }; bins];
        let mut last = [f64::NAN; ROUTES];
        for j in 0..6 {
            let c = frame(j as f64);
            let mag: Vec<f64> = c.iter().map(|z| z.norm()).collect();
            rm.process(&c, &prev, &mag, &k, &mut out);
            for r in [route::PLAIN_UP, route::PLAIN_DOWN] {
                let phi = rm.route_phase(r, 40);
                if j >= 2 {
                    let target = map_bin(&k, r, nu);
                    let step = wrap_pi(phi - last[r] - target * PI / 2.0);
                    assert!(step.abs() < 1e-9, "route {r} frame {j}: off by {step}");
                }
                last[r] = phi;
            }
            // Warped routes carry no weight here and stay unset or stale-free.
            assert!(half_spectrum_norm(&out) <= half_spectrum_norm(&c) + 1e-12);
            prev = c;
        }
    }
}
