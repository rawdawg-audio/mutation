//! Independent reference model for the acceptance tests.
//!
//! Nothing here uses the engine, its STFT, its window table or an FFT
//! library. The transform is the textbook O(N^2) DFT sum; the streaming
//! timeline is written directly from the formulas of TDD 3.1; the operator
//! models are the formulas of TDD section 4 in their most literal form. The
//! production code is compared against this, never against itself.

#![allow(dead_code)]

use mut_core::engine::{AudioBlock, Engine, PrepareSpec};
use mut_core::events::TimedEvent;
use mut_core::params::Patch;
use std::f64::consts::PI;

pub const N: usize = 2048;
pub const H: usize = 512;
pub const K: usize = N / 2 + 1;

/// Complex number of the reference model (kept apart from the engine's).
#[derive(Clone, Copy, Debug, PartialEq, Default)]
pub struct Cx {
    pub re: f64,
    pub im: f64,
}

impl Cx {
    pub const ZERO: Cx = Cx { re: 0.0, im: 0.0 };
    pub fn new(re: f64, im: f64) -> Cx {
        Cx { re, im }
    }
    pub fn polar(r: f64, a: f64) -> Cx {
        Cx { re: r * a.cos(), im: r * a.sin() }
    }
    pub fn abs(self) -> f64 {
        (self.re * self.re + self.im * self.im).sqrt()
    }
    pub fn arg(self) -> f64 {
        self.im.atan2(self.re)
    }
    pub fn mul(self, o: Cx) -> Cx {
        Cx { re: self.re * o.re - self.im * o.im, im: self.re * o.im + self.im * o.re }
    }
    pub fn scale(self, s: f64) -> Cx {
        Cx { re: self.re * s, im: self.im * s }
    }
    pub fn add(self, o: Cx) -> Cx {
        Cx { re: self.re + o.re, im: self.im + o.im }
    }
    pub fn sub(self, o: Cx) -> Cx {
        Cx { re: self.re - o.re, im: self.im - o.im }
    }
    pub fn conj(self) -> Cx {
        Cx { re: self.re, im: -self.im }
    }
}

/// `exp(i * pi / 2 * n)` computed with trigonometry (not the engine's exact
/// table): the model's independent idea of `i^n`.
pub fn i_pow(n: i64) -> Cx {
    let r = n.rem_euclid(4);
    Cx::polar(1.0, PI / 2.0 * r as f64)
}

/// Periodic square-root Hann window, straight from the formula.
pub fn window(n: usize) -> Vec<f64> {
    (0..n).map(|m| (0.5 - 0.5 * (2.0 * PI * m as f64 / n as f64).cos()).sqrt()).collect()
}

/// Sine/cosine table for the direct DFT of length `n`.
pub struct Dft {
    n: usize,
    cos: Vec<f64>,
    sin: Vec<f64>,
}

impl Dft {
    pub fn new(n: usize) -> Dft {
        Dft {
            n,
            cos: (0..n).map(|i| (2.0 * PI * i as f64 / n as f64).cos()).collect(),
            sin: (0..n).map(|i| (2.0 * PI * i as f64 / n as f64).sin()).collect(),
        }
    }

    /// `X[k] = sum_m x[m] exp(-2 pi i k m / n)` for `k = 0..=n/2`.
    pub fn forward(&self, x: &[f64]) -> Vec<Cx> {
        let n = self.n;
        (0..=n / 2)
            .map(|k| {
                let (mut re, mut im) = (0.0, 0.0);
                for m in 0..n {
                    let idx = (k * m) % n;
                    re += x[m] * self.cos[idx];
                    im -= x[m] * self.sin[idx];
                }
                Cx { re, im }
            })
            .collect()
    }

    /// `x[m] = sum over the full Hermitian spectrum of X[k] exp(+2 pi i k m / n)`
    /// (no `1/n`), from the half spectrum.
    pub fn inverse(&self, half: &[Cx]) -> Vec<f64> {
        let n = self.n;
        (0..n)
            .map(|m| {
                let mut acc = half[0].re;
                for k in 1..n / 2 {
                    let idx = (k * m) % n;
                    // X[k] e^{+i} + conj(X[k]) e^{-i} = 2 Re(X[k] e^{+i}).
                    acc += 2.0 * (half[k].re * self.cos[idx] - half[k].im * self.sin[idx]);
                }
                let idx = ((n / 2) * m) % n;
                acc += half[n / 2].re * self.cos[idx];
                acc
            })
            .collect()
    }
}

/// The centered, normalized analysis spectrum of frame `j` of `input`
/// (`x[n < 0] = 0`, and zero past the end), per TDD 3.1.
pub fn analysis_frame(dft: &Dft, w: &[f64], input: &[f64], j: usize, n: usize, h: usize) -> Vec<Cx> {
    let start = (j as i64 + 1) * h as i64 - n as i64;
    let seg: Vec<f64> = (0..n)
        .map(|m| {
            let idx = start + m as i64;
            if idx >= 0 && (idx as usize) < input.len() {
                input[idx as usize] * w[m]
            } else {
                0.0
            }
        })
        .collect();
    let x = dft.forward(&seg);
    x.iter().enumerate().map(|(k, c)| c.scale(if k % 2 == 0 { 1.0 } else { -1.0 } / n as f64)).collect()
}

/// The reference streaming WOLA: analyses every frame, lets `mutate`
/// change the centered spectrum of frame `j`, and overlap-adds the
/// reconstruction at `s_j + N + m`. Returns `out_len` output samples.
pub fn reference_wola(input: &[f64], n: usize, out_len: usize, mut mutate: impl FnMut(usize, &mut Vec<Cx>)) -> Vec<f64> {
    let h = n / 4;
    let dft = Dft::new(n);
    let w = window(n);
    let mut out = vec![0.0; out_len + 2 * n];
    let frames = out_len / h + 1;
    for j in 0..frames {
        let mut c = analysis_frame(&dft, &w, input, j, n, h);
        mutate(j, &mut c);
        // Undo the centering; DC and Nyquist are real.
        let mut x: Vec<Cx> = c.iter().enumerate().map(|(k, v)| v.scale(if k % 2 == 0 { 1.0 } else { -1.0 })).collect();
        x[0].im = 0.0;
        x[n / 2].im = 0.0;
        let y = dft.inverse(&x);
        // Frame j starts at s_j = (j + 1) h - n; its output goes to s_j + n + m.
        let at = (j + 1) * h;
        for m in 0..n {
            if at + m < out.len() {
                out[at + m] += y[m] * w[m] * 0.5;
            }
        }
    }
    out.truncate(out_len);
    out
}

/// Deterministic uniform noise in `[-amp, amp)` (its own generator).
pub fn lcg_noise(seed: u64, len: usize, amp: f64) -> Vec<f32> {
    let mut s = seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1;
    (0..len)
        .map(|_| {
            s ^= s << 13;
            s ^= s >> 7;
            s ^= s << 17;
            (((s >> 11) as f64 / (1u64 << 53) as f64) * 2.0 - 1.0) as f32 * amp as f32
        })
        .collect()
}

pub fn spec(sample_rate: f64, channels: usize) -> PrepareSpec {
    PrepareSpec { sample_rate, channels, max_block: 1024 }
}

pub fn engine(sample_rate: f64, channels: usize, patch: &Patch) -> Engine {
    Engine::prepare(spec(sample_rate, channels), patch).expect("prepare")
}

/// Runs a mono signal through the engine in blocks of `block` frames.
pub fn run_mono(e: &mut Engine, input: &[f32], block: usize) -> Vec<f32> {
    let mut out = input.to_vec();
    for chunk in out.chunks_mut(block.max(1)) {
        let st = e.process(AudioBlock::MonoInPlace(chunk), &[]);
        assert!(st.block_error.is_none() && !st.events_rejected);
    }
    out
}

/// Runs a stereo signal through the engine in blocks of `block` frames.
pub fn run_stereo(e: &mut Engine, left: &[f32], right: &[f32], block: usize) -> (Vec<f32>, Vec<f32>) {
    let mut l = left.to_vec();
    let mut r = right.to_vec();
    let mut at = 0;
    while at < l.len() {
        let end = (at + block.max(1)).min(l.len());
        let st = e.process(AudioBlock::StereoInPlace { left: &mut l[at..end], right: &mut r[at..end] }, &[]);
        assert!(st.block_error.is_none() && !st.events_rejected);
        at = end;
    }
    (l, r)
}

/// Runs a mono signal with absolute-time events, cut into the given block
/// sizes (cycled). Event offsets are made relative to each block.
pub fn run_mono_events(e: &mut Engine, input: &[f32], blocks: &[usize], events: &[(usize, TimedEvent)]) -> Vec<f32> {
    let mut out = input.to_vec();
    let mut at = 0;
    let mut bi = 0;
    let mut next = 0;
    let mut scratch: Vec<TimedEvent> = Vec::with_capacity(events.len());
    while at < out.len() {
        let len = blocks[bi % blocks.len()].max(1).min(out.len() - at);
        bi += 1;
        scratch.clear();
        while next < events.len() && events[next].0 < at + len {
            let (t, ev) = events[next];
            scratch.push(TimedEvent { offset: (t - at) as u32, ..ev });
            next += 1;
        }
        let st = e.process(AudioBlock::MonoInPlace(&mut out[at..at + len]), &scratch);
        assert!(st.block_error.is_none() && !st.events_rejected);
        at += len;
    }
    out
}

/// `input` delayed by `delay` samples, same length.
pub fn delayed(input: &[f32], delay: usize) -> Vec<f32> {
    let mut out = vec![0.0f32; input.len()];
    if delay < input.len() {
        out[delay..].copy_from_slice(&input[..input.len() - delay]);
    }
    out
}

/// Pads with `extra` zeros.
pub fn padded(input: &[f32], extra: usize) -> Vec<f32> {
    let mut v = input.to_vec();
    v.resize(input.len() + extra, 0.0);
    v
}

// ---------------------------------------------------------------------
// Literal operator models (TDD section 4), independent of the engine code.
// ---------------------------------------------------------------------

/// SplitMix64, written from its published definition.
pub fn splitmix64(x: u64) -> u64 {
    let mut z = x.wrapping_add(0x9E3779B97F4A7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58476D1CE4E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D049BB133111EB);
    z ^ (z >> 31)
}

/// The documented pattern hash (ADR 0004): the high 53 bits of
/// `SplitMix64(seed << 40 ^ stream << 32 ^ group)` as a number in `[0, 1)`.
pub fn pattern_unit(seed: u32, group: u32, stream: u32) -> f64 {
    let key = ((seed as u64) << 40) ^ ((stream as u64) << 32) ^ group as u64;
    (splitmix64(key) >> 11) as f64 / 9007199254740992.0
}

/// Pattern clock when frame `j` completes, for a constant evolution rate.
pub fn tau_at_frame(j: usize, evolution_hz: f64, fs: f64) -> f64 {
    (((j + 1) * H) as f64 * evolution_hz / fs).fract()
}

/// Erosion mask value of bin `k` (steady seed): linear interpolation of the
/// two neighbouring group values `0.5 + 0.5 sin(2 pi tau + 2 pi u_g)`.
pub fn mask_value(seed: u32, tau: f64, k: usize) -> f64 {
    let g = k / 8;
    let f = (k % 8) as f64 / 8.0;
    let v = |g: usize| 0.5 + 0.5 * (2.0 * PI * tau + 2.0 * PI * pattern_unit(seed, g as u32, 0)).sin();
    v(g) * (1.0 - f) + v(g + 1) * f
}

/// Phase pattern value of bin `k` (steady seed), in `[-1, 1]`.
pub fn twist_value(seed: u32, tau: f64, k: usize) -> f64 {
    let g = k / 8;
    let f = (k % 8) as f64 / 8.0;
    let v = |g: usize| (2.0 * PI * tau + 2.0 * PI * pattern_unit(seed, g as u32, 1)).sin();
    v(g) * (1.0 - f) + v(g + 1) * f
}

fn smoothstep_ref(e0: f64, e1: f64, x: f64) -> f64 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

/// Erosion gain `(1 - E) + E * smoothstep(q_cut - 0.08, q_cut + 0.08, m)`.
pub fn erosion_gain_ref(erosion: f64, density: f64, m: f64) -> f64 {
    let cut = 1.0 - density;
    (1.0 - erosion) + erosion * smoothstep_ref(cut - 0.08, cut + 0.08, m)
}

/// Diffusion, source by source: each interior bin keeps `1 - D` and sends
/// `D * w(m)` to each of `k - m` and `k + m`, rotated by
/// `exp(i 2 pi offset j H / N)`. Endpoints keep `1 - D` and send nothing;
/// nothing lands on an endpoint or outside.
pub fn diffusion_ref(c: &[Cx], amount: f64, radius: f64, j: usize) -> Vec<Cx> {
    let bins = c.len();
    let b0 = radius.floor() as usize;
    let f = radius - b0 as f64;
    let tri = |b: usize, m: usize| if m <= b && b > 0 { (b + 1 - m) as f64 / (b * (b + 1)) as f64 } else { 0.0 };
    let mut out: Vec<Cx> = c.iter().map(|v| v.scale(1.0 - amount)).collect();
    for k in 1..bins - 1 {
        for m in 1..=12usize {
            let w = amount * ((1.0 - f) * tri(b0, m) + f * tri((b0 + 1).min(12), m));
            if w == 0.0 {
                continue;
            }
            for sign in [-1i64, 1] {
                let offset = sign * m as i64;
                let d = k as i64 + offset;
                if d >= 1 && d <= bins as i64 - 2 {
                    let angle = 2.0 * PI * (offset as f64) * (j as f64) * (H as f64) / (N as f64);
                    out[d as usize] = out[d as usize].add(c[k].mul(Cx::polar(w, angle)));
                }
            }
        }
    }
    out
}

/// `T_J`: the drift scatter of the feedback memory.
pub fn drift_ref(prev: &[Cx], drift: f64) -> Vec<Cx> {
    let bins = prev.len();
    let mut out = vec![Cx::ZERO; bins];
    for k in 0..bins {
        if drift == 0.0 {
            // Stays in place, advanced by the nominal phase of its own bin.
            out[k] = out[k].add(prev[k].mul(Cx::polar(1.0, 2.0 * PI * k as f64 * H as f64 / N as f64)));
            continue;
        }
        let pos = k as f64 + drift;
        let d0 = pos.floor();
        let frac = pos - d0;
        for (d, w) in [(d0 as i64, 1.0 - frac), (d0 as i64 + 1, frac)] {
            if w > 0.0 && d >= 1 && d <= bins as i64 - 2 {
                let rot = Cx::polar(w, 2.0 * PI * d as f64 * H as f64 / N as f64);
                out[d as usize] = out[d as usize].add(prev[k].mul(rot));
            }
        }
    }
    out
}

/// `Y_j = (1 - G) M_j + G T_J(Y_(j-1))`.
pub fn feedback_ref(m: &[Cx], memory: &[Cx], g: f64, drift: f64) -> Vec<Cx> {
    let t = drift_ref(memory, drift);
    (0..m.len()).map(|k| m[k].scale(1.0 - g).add(t[k].scale(g))).collect()
}

/// Normalized positive spectral flux.
pub fn flux_ref(mag: &[f64], prev: &[f64]) -> f64 {
    let rise: f64 = mag.iter().zip(prev).map(|(a, b)| (a - b).max(0.0)).sum();
    let total: f64 = mag.iter().sum();
    (rise / total.max(1e-8)).clamp(0.0, 1.0)
}

/// Detector envelope update: instant attack, 45 ms decay per hop.
pub fn envelope_ref(prev: f64, flux: f64, fs: f64) -> f64 {
    let hit = smoothstep_ref(0.12, 0.55, flux);
    hit.max(prev * (-(H as f64) / (0.045 * fs)).exp())
}

/// `B(C)`: sum of absolute values of a half spectrum.
pub fn norm_ref(c: &[Cx]) -> f64 {
    c.iter().map(|v| v.abs()).sum()
}

/// Largest absolute difference between engine output and a model output.
pub fn max_err(out: &[f32], model: &[f64]) -> f64 {
    out.iter().zip(model).fold(0.0f64, |m, (a, b)| m.max((*a as f64 - *b).abs()))
}

/// Runs a stereo signal with absolute-time events, cut into the given block
/// sizes (cycled). Event offsets are made relative to each block.
pub fn run_stereo_events(
    e: &mut Engine,
    left: &[f32],
    right: &[f32],
    blocks: &[usize],
    events: &[(usize, TimedEvent)],
) -> (Vec<f32>, Vec<f32>) {
    let mut l = left.to_vec();
    let mut r = right.to_vec();
    let mut at = 0;
    let mut bi = 0;
    let mut next = 0;
    let mut scratch: Vec<TimedEvent> = Vec::with_capacity(events.len());
    while at < l.len() {
        let len = blocks[bi % blocks.len()].max(1).min(l.len() - at);
        bi += 1;
        scratch.clear();
        while next < events.len() && events[next].0 < at + len {
            let (t, ev) = events[next];
            scratch.push(TimedEvent { offset: (t - at) as u32, ..ev });
            next += 1;
        }
        let st = e.process(AudioBlock::StereoInPlace { left: &mut l[at..at + len], right: &mut r[at..at + len] }, &scratch);
        assert!(st.block_error.is_none() && !st.events_rejected);
        at += len;
    }
    (l, r)
}

/// The worst legal spectral stack (every operator at or near its extreme).
pub fn worst_stack() -> Patch {
    use mut_core::params::ParamId as P;
    Patch::default()
        .with(P::WarpMode, 0.0)
        .with(P::WarpMix, 1.0)
        .with(P::WarpShape, 0.5)
        .with(P::Replication, 0.8)
        .with(P::Diffusion, 1.0)
        .with(P::RadiusBins, 12.0)
        .with(P::Erosion, 1.0)
        .with(P::Phase, 1.0)
        .with(P::Feedback, 0.96)
        .with(P::DriftBins, 3.0)
        .with(P::TransientProtect, 0.5)
}

/// A dense, seeded automation timeline over `len` samples: about one event
/// every `spacing` samples, touching every parameter, with bursts of
/// same-sample events, extremes, mode and seed changes.
pub fn random_timeline(seed: u64, len: usize, spacing: usize) -> Vec<(usize, TimedEvent)> {
    use mut_core::params::ParamId as P;
    let mut r = mut_core::analysis::Rng::new(seed);
    let mut out = Vec::new();
    let mut t = 0usize;
    while t < len {
        let burst = 1 + r.below(4);
        for _ in 0..burst {
            let id = P::ALL[r.below(P::ALL.len())];
            let d = id.desc();
            let value = match r.below(6) {
                0 => d.min,
                1 => d.max,
                2 => d.default,
                _ => d.to_plain(r.unit()),
            };
            out.push((t, TimedEvent::new(0, id, value)));
        }
        t += 1 + r.below(2 * spacing);
    }
    out
}
