//! Phase bookkeeping for frequency remapping (TDD 3.2): principal wrapping,
//! instantaneous-frequency estimation from two consecutive centered frames,
//! deterministic peak picking, grouping of bins around peaks and bounded
//! peak matching across frames.

use super::{Complex64, MAG_FLOOR};
use std::f64::consts::PI;

/// `2 pi`.
pub const TWO_PI: f64 = 2.0 * PI;

/// Reduces an angle to the principal interval `[-pi, pi)`.
#[inline]
pub fn wrap_pi(x: f64) -> f64 {
    if !x.is_finite() {
        return 0.0;
    }
    let y = (x + PI).rem_euclid(TWO_PI) - PI;
    // `rem_euclid` can return exactly `TWO_PI` after rounding.
    if y >= PI {
        y - TWO_PI
    } else {
        y
    }
}

/// Instantaneous frequency of bin `k`, in bins (fractional), from the
/// current and previous centered coefficients of that bin:
///
/// ```text
/// expected = 2 pi k H / N          (H / N = 1 / 4)
/// delta    = wrap(theta_j - theta_(j-1) - expected)
/// nu_bins  = k + delta * N / (2 pi H)
/// ```
///
/// Returns `None` (the caller falls back to the bin centre and starts a new
/// phase) when either magnitude is missing, non-finite or below
/// [`MAG_FLOOR`]. The estimate is bounded to `[0, bins - 1]`.
#[inline]
pub fn instantaneous_bin(now: Complex64, prev: Complex64, k: usize, bins: usize) -> Option<f64> {
    let a = now.norm_sqr();
    let b = prev.norm_sqr();
    let floor = MAG_FLOOR * MAG_FLOOR;
    if !(a.is_finite() && b.is_finite()) || a < floor || b < floor {
        return None;
    }
    // theta_j - theta_(j-1) as the argument of now * conj(prev).
    let cross = now * prev.conj();
    let advance = cross.im.atan2(cross.re);
    // expected = k * pi / 2, reduced exactly through k mod 4.
    let expected = (k % 4) as f64 * (PI / 2.0);
    let delta = wrap_pi(advance - expected);
    let nu = k as f64 + delta * (2.0 / PI);
    if !nu.is_finite() {
        return None;
    }
    Some(nu.max(0.0).min((bins - 1) as f64))
}

/// Value of [`Peaks::group`] for a bin that belongs to no peak.
pub const NO_PEAK: u16 = u16::MAX;

/// The peaks of one frame and the grouping of bins around them. All storage
/// is allocated once; `detect` never allocates.
#[derive(Clone, Debug)]
pub struct Peaks {
    /// Peak bin indices in ascending order (`list[..count]`).
    list: Box<[u16]>,
    count: usize,
    /// `true` at peak bins.
    is_peak: Box<[bool]>,
}

impl Peaks {
    /// Storage for a half spectrum of `bins` bins.
    pub fn new(bins: usize) -> Peaks {
        Peaks { list: vec![0u16; bins / 2 + 1].into_boxed_slice(), count: 0, is_peak: vec![false; bins].into_boxed_slice() }
    }

    /// Forgets every peak.
    pub fn clear(&mut self) {
        self.count = 0;
        self.is_peak.fill(false);
    }

    /// Peak bins in ascending order.
    #[inline]
    pub fn bins(&self) -> &[u16] {
        &self.list[..self.count]
    }

    /// `true` if bin `k` is a peak.
    #[inline]
    pub fn is_peak(&self, k: usize) -> bool {
        self.is_peak[k]
    }

    /// Finds the peaks of `mag`: an interior bin `k` (never DC or Nyquist)
    /// with `mag[k] > mag[k-1]`, `mag[k] >= mag[k+1]` (so the lower bin of a
    /// tied plateau wins) and `mag[k] >= floor`.
    pub fn detect(&mut self, mag: &[f64], floor: f64) {
        let bins = mag.len();
        debug_assert_eq!(bins, self.is_peak.len());
        self.count = 0;
        self.is_peak.fill(false);
        if bins < 3 {
            return;
        }
        for k in 1..bins - 1 {
            let m = mag[k];
            if m >= floor && m > mag[k - 1] && m >= mag[k + 1] && self.count < self.list.len() {
                self.list[self.count] = k as u16;
                self.count += 1;
                self.is_peak[k] = true;
            }
        }
    }

    /// The inclusive range of interior bins grouped with peak number `i`
    /// (index into [`bins`](Self::bins)): every interior bin belongs to its
    /// nearest peak by index, a tie going to the lower peak.
    #[inline]
    pub fn group_range(&self, i: usize, bins: usize) -> (usize, usize) {
        let p = self.list[i] as usize;
        let lo = if i == 0 { 1 } else { (self.list[i - 1] as usize + p) / 2 + 1 };
        let hi = if i + 1 == self.count { bins - 2 } else { (p + self.list[i + 1] as usize) / 2 };
        (lo, hi)
    }
}

/// Matches the current peak at bin `p` to the nearest unclaimed peak of the
/// previous frame within two bins (a tie goes to the lower bin), claims it
/// and returns its bin.
#[inline]
pub fn match_previous(prev: &Peaks, claimed: &mut [bool], p: usize) -> Option<usize> {
    let bins = claimed.len() as i64;
    const ORDER: [i64; 5] = [0, -1, 1, -2, 2];
    for d in ORDER {
        let q = p as i64 + d;
        if q < 1 || q > bins - 2 {
            continue;
        }
        let q = q as usize;
        if prev.is_peak[q] && !claimed[q] {
            claimed[q] = true;
            return Some(q);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wrap_is_principal_and_total() {
        assert_eq!(wrap_pi(0.0), 0.0);
        assert_eq!(wrap_pi(PI), -PI);
        assert_eq!(wrap_pi(-PI), -PI);
        assert!((wrap_pi(3.0 * PI + 0.25) - (-PI + 0.25)).abs() < 1e-12);
        assert!((wrap_pi(-7.5 * PI) - 0.5 * PI).abs() < 1e-12);
        assert_eq!(wrap_pi(f64::NAN), 0.0);
        assert_eq!(wrap_pi(f64::INFINITY), 0.0);
        for i in -2000..2000 {
            let x = i as f64 * 0.0137;
            let w = wrap_pi(x);
            assert!((-PI..PI).contains(&w));
            let turns = (x - w) / TWO_PI;
            assert!((turns - turns.round()).abs() < 1e-9);
        }
    }

    #[test]
    fn instantaneous_bin_recovers_an_off_bin_advance() {
        // A component at nu bins advances its centered phase by
        // 2 pi nu H / N = nu pi / 2 per hop.
        for (k, nu) in [(100usize, 100.3f64), (100, 99.6), (7, 7.0), (513, 514.2), (2, 0.4)] {
            let prev = Complex64::from_polar(0.2, 0.7);
            let now = Complex64::from_polar(0.2, 0.7 + nu * PI / 2.0);
            let got = instantaneous_bin(now, prev, k, 1025).unwrap();
            assert!((got - nu).abs() < 1e-9, "k={k} nu={nu} got={got}");
        }
        // Estimates are bounded to the band.
        let prev = Complex64::from_polar(0.2, 0.0);
        // Bin 1 with delta = -0.9 pi: 1 - 1.8 bins, clamped to DC.
        let now = Complex64::from_polar(0.2, PI / 2.0 - 0.9 * PI);
        assert_eq!(instantaneous_bin(now, prev, 1, 1025), Some(0.0));
        // Bin 1023 with delta = +0.9 pi: 1024.8 bins, clamped to Nyquist.
        let now = Complex64::from_polar(0.2, 1023.0 * PI / 2.0 + 0.9 * PI);
        assert_eq!(instantaneous_bin(now, prev, 1023, 1025), Some(1024.0));
    }

    #[test]
    fn instantaneous_bin_refuses_missing_history() {
        let c = Complex64::from_polar(0.1, 0.3);
        let tiny = Complex64::from_polar(1e-9, 0.3);
        let zero = Complex64 { re: 0.0, im: 0.0 };
        let nan = Complex64 { re: f64::NAN, im: 0.0 };
        assert!(instantaneous_bin(c, zero, 10, 1025).is_none());
        assert!(instantaneous_bin(c, tiny, 10, 1025).is_none());
        assert!(instantaneous_bin(tiny, c, 10, 1025).is_none());
        assert!(instantaneous_bin(c, nan, 10, 1025).is_none());
        assert!(instantaneous_bin(c, c, 10, 1025).is_some());
    }

    #[test]
    fn peaks_plateaus_floor_and_endpoints() {
        //            0    1    2    3    4    5    6    7    8
        let mag = [0.9, 0.2, 0.5, 0.5, 0.1, 0.0, 1e-12, 0.3, 0.9];
        let mut p = Peaks::new(mag.len());
        p.detect(&mag, 1e-7);
        // 0 and 8 are endpoints; 2 wins the 2/3 plateau; 6 is below the floor;
        // 7 is not above its upper neighbour.
        assert_eq!(p.bins(), &[2]);
        assert!(p.is_peak(2) && !p.is_peak(3));
        assert_eq!(p.group_range(0, mag.len()), (1, 7));

        let mag = [0.0, 0.3, 0.1, 0.2, 0.05, 0.05, 0.4, 0.1, 0.0];
        p.detect(&mag, 1e-7);
        assert_eq!(p.bins(), &[1, 3, 6]);
        // Bin 2 is equally far from 1 and 3: the lower peak takes it.
        assert_eq!(p.group_range(0, mag.len()), (1, 2));
        assert_eq!(p.group_range(1, mag.len()), (3, 4));
        assert_eq!(p.group_range(2, mag.len()), (5, 7));

        p.detect(&[0.0; 9], 1e-7);
        assert!(p.bins().is_empty());
        p.detect(&[0.5; 9], 1e-7);
        assert!(p.bins().is_empty(), "a flat spectrum has no strict rise");
    }

    #[test]
    fn matching_is_nearest_unclaimed_within_two_bins_lower_on_ties() {
        let mut prev = Peaks::new(16);
        let mut mag = [0.0f64; 16];
        for k in [3usize, 5, 10] {
            mag[k] = 1.0;
        }
        prev.detect(&mag, 1e-7);
        assert_eq!(prev.bins(), &[3, 5, 10]);
        let mut claimed = [false; 16];
        // 4 is equally far from 3 and 5: lower wins, then 5 is still free.
        assert_eq!(match_previous(&prev, &mut claimed, 4), Some(3));
        assert_eq!(match_previous(&prev, &mut claimed, 4), Some(5));
        assert_eq!(match_previous(&prev, &mut claimed, 4), None);
        assert_eq!(match_previous(&prev, &mut claimed, 12), Some(10));
        assert_eq!(match_previous(&prev, &mut claimed, 13), None);
        let mut claimed = [false; 16];
        assert_eq!(match_previous(&prev, &mut claimed, 13), None, "three bins away is out of reach");
        assert_eq!(match_previous(&prev, &mut claimed, 1), Some(3));
    }
}
