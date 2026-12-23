//! The one deterministic evolving pattern behind Erosion and Phase Mutation
//! (TDD 4.4, 4.5).
//!
//! The spectrum is divided into groups of eight bins. Each group has two
//! hashed phase offsets (one for the erosion mask, an independent one for
//! the phase pattern). At pattern clock `tau` in `[0, 1)`:
//!
//! ```text
//! mask_g  = 0.5 + 0.5 sin(2 pi tau + 2 pi u_g)     in [0, 1]
//! twist_g =           sin(2 pi tau + 2 pi v_g)     in [-1, 1]
//! ```
//!
//! and a bin takes the linear interpolation of the *values* of its two
//! neighbouring groups. Nothing here is random per frame: the same seed and
//! the same clock always give the same pattern.
//!
//! A seed change keeps what is currently applied and glides to the new
//! pattern: each group remembers the difference between its current value
//! and the new target and that difference decays with a 30 ms one-pole per
//! hop. Once the difference has decayed the pattern is exactly the formula
//! above.

use super::phase::TWO_PI;
use super::{smoothstep, Complex64};

/// Bins per pattern group.
pub const GROUP_BINS: usize = 8;
/// Half width of the erosion pass edge around the density threshold.
pub const EDGE: f64 = 0.08;
/// A glide residual below this is dropped (the pattern is then exact).
const RESIDUAL_FLOOR: f64 = 1e-9;

/// SplitMix64 finalizer.
#[inline]
fn splitmix64(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

/// Reproducible uniform value in `[0, 1)` for a seed, a group and a stream
/// (`0` = erosion mask, `1` = phase pattern): the high 53 bits of a
/// SplitMix64 hash.
#[inline]
pub fn hash_unit(seed: u32, group: u32, stream: u32) -> f64 {
    let key = ((seed as u64) << 40) ^ ((stream as u64) << 32) ^ group as u64;
    (splitmix64(key) >> 11) as f64 * (1.0 / (1u64 << 53) as f64)
}

/// The pass fraction of the erosion mask at mask value `m`:
/// `smoothstep(q_cut - 0.08, q_cut + 0.08, m)` with `q_cut = 1 - density`.
#[inline]
pub fn pass(density: f64, m: f64) -> f64 {
    let cut = 1.0 - density;
    smoothstep(cut - EDGE, cut + EDGE, m)
}

/// Erosion gain of a bin: `(1 - E) + E * pass`.
#[inline]
pub fn erosion_gain(erosion: f64, density: f64, m: f64) -> f64 {
    (1.0 - erosion) + erosion * pass(density, m)
}

/// The pattern state shared by both channels.
#[derive(Clone, Debug)]
pub struct Pattern {
    bins: usize,
    seed: u32,
    /// Hashed offsets per group, in turns.
    mask_offset: Box<[f64]>,
    twist_offset: Box<[f64]>,
    /// Glide residuals per group.
    mask_residual: Box<[f64]>,
    twist_residual: Box<[f64]>,
    /// Current group values.
    mask: Box<[f64]>,
    twist: Box<[f64]>,
    gliding: bool,
}

impl Pattern {
    /// A pattern for half spectra of `bins` bins.
    pub fn new(bins: usize, seed: u32) -> Pattern {
        let groups = (bins - 1) / GROUP_BINS + 2;
        let z = || vec![0.0; groups].into_boxed_slice();
        let mut p = Pattern {
            bins,
            seed,
            mask_offset: z(),
            twist_offset: z(),
            mask_residual: z(),
            twist_residual: z(),
            mask: z(),
            twist: z(),
            gliding: false,
        };
        p.rehash(seed);
        p.advance(0.0, 0.0);
        p
    }

    fn rehash(&mut self, seed: u32) {
        self.seed = seed;
        for g in 0..self.mask_offset.len() {
            self.mask_offset[g] = hash_unit(seed, g as u32, 0);
            self.twist_offset[g] = hash_unit(seed, g as u32, 1);
        }
    }

    /// Number of groups (one more than needed to interpolate the last bin).
    pub fn groups(&self) -> usize {
        self.mask.len()
    }

    /// The seed whose pattern is the current target.
    pub fn seed(&self) -> u32 {
        self.seed
    }

    /// `true` while a seed change is still gliding.
    pub fn is_gliding(&self) -> bool {
        self.gliding
    }

    /// Restarts at `seed` with no glide (reset).
    pub fn reset(&mut self, seed: u32) {
        self.rehash(seed);
        self.mask_residual.fill(0.0);
        self.twist_residual.fill(0.0);
        self.gliding = false;
        self.advance(0.0, 0.0);
    }

    /// Switches the target pattern to `seed` at clock `tau`, keeping the
    /// currently applied group values as the start of the glide.
    pub fn set_seed(&mut self, seed: u32, tau: f64) {
        if seed == self.seed {
            return;
        }
        self.rehash(seed);
        for g in 0..self.mask.len() {
            let (m, t) = self.targets(g, tau);
            self.mask_residual[g] = self.mask[g] - m;
            self.twist_residual[g] = self.twist[g] - t;
        }
        self.gliding = true;
    }

    #[inline]
    fn targets(&self, g: usize, tau: f64) -> (f64, f64) {
        let m = 0.5 + 0.5 * (TWO_PI * (tau + self.mask_offset[g])).sin();
        let t = (TWO_PI * (tau + self.twist_offset[g])).sin();
        (m, t)
    }

    /// Computes this frame's group values at clock `tau`. `decay` is the
    /// per-hop glide coefficient `exp(-H / (0.03 fs))`.
    pub fn advance(&mut self, tau: f64, decay: f64) {
        let mut any = false;
        for g in 0..self.mask.len() {
            let (m, t) = self.targets(g, tau);
            if self.gliding {
                let mut rm = self.mask_residual[g] * decay;
                let mut rt = self.twist_residual[g] * decay;
                if rm.abs() < RESIDUAL_FLOOR {
                    rm = 0.0;
                }
                if rt.abs() < RESIDUAL_FLOOR {
                    rt = 0.0;
                }
                any |= rm != 0.0 || rt != 0.0;
                self.mask_residual[g] = rm;
                self.twist_residual[g] = rt;
                self.mask[g] = (m + rm).max(0.0).min(1.0);
                self.twist[g] = (t + rt).max(-1.0).min(1.0);
            } else {
                self.mask[g] = m;
                self.twist[g] = t;
            }
        }
        self.gliding = any;
    }

    /// Interpolated mask value of bin `k`, in `[0, 1]`.
    #[inline]
    pub fn mask_at(&self, k: usize) -> f64 {
        let g = k / GROUP_BINS;
        let f = (k % GROUP_BINS) as f64 / GROUP_BINS as f64;
        self.mask[g] + (self.mask[g + 1] - self.mask[g]) * f
    }

    /// Interpolated phase-pattern value of bin `k`, in `[-1, 1]`.
    #[inline]
    pub fn twist_at(&self, k: usize) -> f64 {
        let g = k / GROUP_BINS;
        let f = (k % GROUP_BINS) as f64 / GROUP_BINS as f64;
        self.twist[g] + (self.twist[g + 1] - self.twist[g]) * f
    }

    /// Writes the erosion gain of every bin.
    pub fn erosion_gains(&self, erosion: f64, density: f64, gains: &mut [f64]) {
        debug_assert_eq!(gains.len(), self.bins);
        for k in 0..self.bins {
            gains[k] = erosion_gain(erosion, density, self.mask_at(k));
        }
    }

    /// Writes the phase-mutation rotor `exp(i pi A q)` of every bin. DC and
    /// Nyquist get exactly one, so they stay real.
    pub fn phase_rotors(&self, amount: f64, rotors: &mut [Complex64]) {
        debug_assert_eq!(rotors.len(), self.bins);
        let one = Complex64 { re: 1.0, im: 0.0 };
        rotors[0] = one;
        rotors[self.bins - 1] = one;
        for k in 1..self.bins - 1 {
            let a = std::f64::consts::PI * amount * self.twist_at(k);
            rotors[k] = Complex64 { re: a.cos(), im: a.sin() };
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hash_is_reproducible_uniform_and_independent_per_stream() {
        assert_eq!(hash_unit(2026, 5, 0), hash_unit(2026, 5, 0));
        assert_ne!(hash_unit(2026, 5, 0), hash_unit(2026, 5, 1));
        assert_ne!(hash_unit(2026, 5, 0), hash_unit(2027, 5, 0));
        assert_ne!(hash_unit(2026, 5, 0), hash_unit(2026, 6, 0));
        let mut sum = 0.0;
        let mut buckets = [0u32; 10];
        let n = 20_000u32;
        for i in 0..n {
            let u = hash_unit(i % 65536, i / 7, 0);
            assert!((0.0..1.0).contains(&u));
            sum += u;
            buckets[(u * 10.0) as usize] += 1;
        }
        assert!((sum / n as f64 - 0.5).abs() < 0.01);
        assert!(buckets.iter().all(|b| (*b as f64 - n as f64 / 10.0).abs() < n as f64 * 0.02), "{buckets:?}");
    }

    #[test]
    fn pattern_follows_the_formula_and_interpolates_values() {
        let p = {
            let mut p = Pattern::new(1025, 2026);
            p.advance(0.37, 0.9);
            p
        };
        assert_eq!(p.groups(), 130);
        for g in [0usize, 1, 64, 128] {
            let want = 0.5 + 0.5 * (TWO_PI * (0.37 + hash_unit(2026, g as u32, 0))).sin();
            assert!((p.mask_at(g * 8) - want).abs() < 1e-15);
            let want_t = (TWO_PI * (0.37 + hash_unit(2026, g as u32, 1))).sin();
            assert!((p.twist_at(g * 8) - want_t).abs() < 1e-15);
        }
        // Halfway between two groups: the mean of their values.
        let mid = 0.5 * (p.mask_at(16) + p.mask_at(24));
        assert!((p.mask_at(20) - mid).abs() < 1e-15);
        for k in 0..1025 {
            assert!((0.0..=1.0).contains(&p.mask_at(k)));
            assert!((-1.0..=1.0).contains(&p.twist_at(k)));
        }
    }

    #[test]
    fn gains_are_bounded_and_zero_erosion_does_not_leak_the_mask() {
        let mut p = Pattern::new(1025, 7);
        p.advance(0.1, 0.9);
        let mut g = vec![0.0; 1025];
        p.erosion_gains(0.0, 0.5, &mut g);
        assert!(g.iter().all(|x| *x == 1.0));
        p.erosion_gains(1.0, 0.5, &mut g);
        assert!(g.iter().all(|x| (0.0..=1.0).contains(x)));
        assert!(g.contains(&0.0) && g.contains(&1.0), "full erosion opens real holes");
        // More density lets more through.
        let open = |d: f64| {
            let mut g = vec![0.0; 1025];
            p.erosion_gains(1.0, d, &mut g);
            g.iter().sum::<f64>()
        };
        assert!(open(0.05) < open(0.5) && open(0.5) < open(0.95));
        assert_eq!(pass(0.5, 0.5 - EDGE), 0.0);
        assert_eq!(pass(0.5, 0.5 + EDGE), 1.0);
        assert!((pass(0.5, 0.5) - 0.5).abs() < 1e-12);
    }

    #[test]
    fn rotors_are_unit_and_leave_the_endpoints_real() {
        let mut p = Pattern::new(1025, 99);
        p.advance(0.6, 0.9);
        let mut r = vec![Complex64 { re: 0.0, im: 0.0 }; 1025];
        p.phase_rotors(1.0, &mut r);
        assert_eq!(r[0], Complex64 { re: 1.0, im: 0.0 });
        assert_eq!(r[1024], Complex64 { re: 1.0, im: 0.0 });
        for k in 1..1024 {
            assert!((r[k].norm() - 1.0).abs() < 1e-14);
            let want = std::f64::consts::PI * p.twist_at(k);
            assert!((r[k].arg() - want).abs() < 1e-12 || (r[k].arg().abs() - want.abs()).abs() < 1e-9);
        }
        p.phase_rotors(0.0, &mut r);
        assert!(r.iter().all(|z| *z == Complex64 { re: 1.0, im: 0.0 }));
    }

    #[test]
    fn a_seed_change_keeps_the_current_values_and_glides_to_the_new_pattern() {
        let decay = (-512.0f64 / (0.03 * 48000.0)).exp();
        let mut p = Pattern::new(1025, 1);
        let tau = 0.25;
        p.advance(tau, decay);
        let before: Vec<f64> = (0..1025).map(|k| p.mask_at(k)).collect();
        p.set_seed(2, tau);
        assert!(p.is_gliding());
        p.advance(tau, decay);
        let fresh = {
            let mut q = Pattern::new(1025, 2);
            q.advance(tau, decay);
            q
        };
        // First frame after the change: one one-pole step from the old value
        // towards the new target.
        for k in (0..1025).step_by(8) {
            let want = fresh.mask_at(k) + decay * (before[k] - fresh.mask_at(k));
            assert!((p.mask_at(k) - want).abs() < 1e-12, "bin {k}");
        }
        // Later the glide is over and the pattern is exactly the new one.
        for _ in 0..200 {
            p.advance(tau, decay);
        }
        assert!(!p.is_gliding());
        for k in 0..1025 {
            assert_eq!(p.mask_at(k), fresh.mask_at(k));
            assert_eq!(p.twist_at(k), fresh.twist_at(k));
        }
        // Setting the same seed again does nothing.
        p.set_seed(2, tau);
        assert!(!p.is_gliding());
    }
}
