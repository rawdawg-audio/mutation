//! Measurement helpers and reproducible synthetic stimuli.
//!
//! Used by the acceptance tests, the listening-set renderer and the
//! benchmarks. Nothing here runs on the audio thread and nothing here is
//! part of the plugin's signal path. The stimuli are original and generated
//! from formulas and a seeded generator: no recorded or third-party audio.

use realfft::num_complex::Complex64;
use realfft::RealFftPlanner;
use std::f64::consts::PI;

/// Root mean square.
pub fn rms(x: &[f32]) -> f64 {
    if x.is_empty() {
        return 0.0;
    }
    (x.iter().map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / x.len() as f64).sqrt()
}

/// Largest absolute sample.
pub fn peak(x: &[f32]) -> f64 {
    x.iter().fold(0.0f64, |m, v| m.max(v.abs() as f64))
}

/// Linear amplitude to decibels (floored at -300 dB).
pub fn db(a: f64) -> f64 {
    20.0 * a.max(1e-15).log10()
}

/// Largest absolute difference between two signals of equal length.
pub fn max_abs_diff(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    a.iter().zip(b).fold(0.0f64, |m, (x, y)| m.max((*x as f64 - *y as f64).abs()))
}

/// RMS of the difference between two signals of equal length.
pub fn rms_diff(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    if a.is_empty() {
        return 0.0;
    }
    (a.iter().zip(b).map(|(x, y)| (*x as f64 - *y as f64).powi(2)).sum::<f64>() / a.len() as f64).sqrt()
}

/// Normalized correlation at zero lag, in `[-1, 1]` (0 if either is silent).
pub fn correlation(a: &[f32], b: &[f32]) -> f64 {
    assert_eq!(a.len(), b.len());
    let (mut ab, mut aa, mut bb) = (0.0f64, 0.0f64, 0.0f64);
    for (x, y) in a.iter().zip(b) {
        let (x, y) = (*x as f64, *y as f64);
        ab += x * y;
        aa += x * x;
        bb += y * y;
    }
    if aa <= 0.0 || bb <= 0.0 {
        0.0
    } else {
        ab / (aa * bb).sqrt()
    }
}

/// Amplitude of the sinusoid at `freq_hz` in `x`, measured with a Hann
/// window by direct evaluation of the Fourier sum at that exact frequency
/// (no FFT, no bin grid).
pub fn tone_amplitude(x: &[f32], freq_hz: f64, sample_rate: f64) -> f64 {
    let n = x.len();
    if n < 2 {
        return 0.0;
    }
    let w0 = 2.0 * PI * freq_hz / sample_rate;
    let (mut re, mut im, mut wsum) = (0.0f64, 0.0f64, 0.0f64);
    for (i, v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos();
        let ph = w0 * i as f64;
        re += *v as f64 * w * ph.cos();
        im -= *v as f64 * w * ph.sin();
        wsum += w;
    }
    2.0 * (re * re + im * im).sqrt() / wsum
}

/// Hann-windowed magnitude spectrum of `x` zero-padded to a power of two:
/// `(bin_hz, amplitudes)` where a steady sine of amplitude `a` on a bin
/// reads `a`.
pub fn spectrum(x: &[f32], sample_rate: f64) -> (f64, Vec<f64>) {
    let n = x.len().max(2);
    let size = n.next_power_of_two();
    let mut planner = RealFftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(size);
    let mut time = vec![0.0f64; size];
    let mut wsum = 0.0;
    for (i, v) in x.iter().enumerate() {
        let w = 0.5 - 0.5 * (2.0 * PI * i as f64 / n as f64).cos();
        time[i] = *v as f64 * w;
        wsum += w;
    }
    let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; size / 2 + 1];
    let _ = fft.process(&mut time, &mut out);
    let scale = if wsum > 0.0 { 2.0 / wsum } else { 0.0 };
    (sample_rate / size as f64, out.iter().map(|c| c.norm() * scale).collect())
}

/// The strongest sinusoid between `lo_hz` and `hi_hz`: `(frequency,
/// amplitude)`. A coarse FFT search is refined by maximizing
/// [`tone_amplitude`] directly, so the result is not limited to a bin grid.
pub fn dominant_tone(x: &[f32], sample_rate: f64, lo_hz: f64, hi_hz: f64) -> (f64, f64) {
    let (bin_hz, mags) = spectrum(x, sample_rate);
    let lo = ((lo_hz / bin_hz).floor().max(1.0)) as usize;
    let hi = ((hi_hz / bin_hz).ceil() as usize).min(mags.len() - 1);
    if lo >= hi {
        return (lo_hz, 0.0);
    }
    let mut best = lo;
    for k in lo..=hi {
        if mags[k] > mags[best] {
            best = k;
        }
    }
    // Golden-section search on the exact Fourier sum around the best bin.
    let (mut a, mut b) = ((best as f64 - 1.0) * bin_hz, (best as f64 + 1.0) * bin_hz);
    let g = (5f64.sqrt() - 1.0) / 2.0;
    let mut c = b - g * (b - a);
    let mut d = a + g * (b - a);
    let mut fc = tone_amplitude(x, c, sample_rate);
    let mut fd = tone_amplitude(x, d, sample_rate);
    for _ in 0..48 {
        if fc > fd {
            b = d;
            d = c;
            fd = fc;
            c = b - g * (b - a);
            fc = tone_amplitude(x, c, sample_rate);
        } else {
            a = c;
            c = d;
            fc = fd;
            d = a + g * (b - a);
            fd = tone_amplitude(x, d, sample_rate);
        }
    }
    let f = 0.5 * (a + b);
    (f, tone_amplitude(x, f, sample_rate))
}

/// Power spectrum by plain (rectangular) FFT, for band energy sums:
/// `(bin_hz, power per bin)` such that the sum over all bins is the mean
/// square of `x`.
fn power_spectrum(x: &[f32], sample_rate: f64) -> (f64, Vec<f64>) {
    let n = x.len().max(2);
    let size = n.next_power_of_two();
    let mut planner = RealFftPlanner::<f64>::new();
    let fft = planner.plan_fft_forward(size);
    let mut time = vec![0.0f64; size];
    for (i, v) in x.iter().enumerate() {
        time[i] = *v as f64;
    }
    let mut out = vec![Complex64 { re: 0.0, im: 0.0 }; size / 2 + 1];
    let _ = fft.process(&mut time, &mut out);
    let norm = 1.0 / (size as f64 * n as f64);
    let last = out.len() - 1;
    let power = out.iter().enumerate().map(|(k, c)| c.norm_sqr() * norm * if k == 0 || k == last { 1.0 } else { 2.0 }).collect();
    (sample_rate / size as f64, power)
}

/// RMS of the part of `x` between `lo_hz` and `hi_hz`.
pub fn band_rms(x: &[f32], sample_rate: f64, lo_hz: f64, hi_hz: f64) -> f64 {
    let (bin_hz, power) = power_spectrum(x, sample_rate);
    power
        .iter()
        .enumerate()
        .filter(|(k, _)| (*k as f64 * bin_hz) >= lo_hz && (*k as f64 * bin_hz) < hi_hz)
        .map(|(_, p)| *p)
        .sum::<f64>()
        .sqrt()
}

/// A-weighting gain (linear) at `f` hertz, IEC 61672 analytic form.
pub fn a_weight(f: f64) -> f64 {
    let f2 = f * f;
    let num = 12194.0f64.powi(2) * f2 * f2;
    let den = (f2 + 20.6f64.powi(2)) * ((f2 + 107.7f64.powi(2)) * (f2 + 737.9f64.powi(2))).sqrt() * (f2 + 12194.0f64.powi(2));
    if den <= 0.0 {
        0.0
    } else {
        num / den * 10f64.powf(2.0 / 20.0)
    }
}

/// A-weighted RMS of `x`.
pub fn a_weighted_rms(x: &[f32], sample_rate: f64) -> f64 {
    let (bin_hz, power) = power_spectrum(x, sample_rate);
    power.iter().enumerate().map(|(k, p)| p * a_weight(k as f64 * bin_hz).powi(2)).sum::<f64>().sqrt()
}

/// Spectral centroid of `x` in hertz (0 for silence).
pub fn centroid_hz(x: &[f32], sample_rate: f64) -> f64 {
    let (bin_hz, power) = power_spectrum(x, sample_rate);
    let total: f64 = power.iter().sum();
    if total <= 0.0 {
        return 0.0;
    }
    power.iter().enumerate().map(|(k, p)| k as f64 * bin_hz * p).sum::<f64>() / total
}

/// Small deterministic generator (SplitMix64) for stimuli and test noise.
#[derive(Clone, Debug)]
pub struct Rng(u64);

impl Rng {
    pub fn new(seed: u64) -> Rng {
        Rng(seed)
    }

    pub fn next_u64(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Uniform in `[0, 1)`.
    pub fn unit(&mut self) -> f64 {
        (self.next_u64() >> 11) as f64 / (1u64 << 53) as f64
    }

    /// Uniform in `[-1, 1)`.
    pub fn bipolar(&mut self) -> f64 {
        self.unit() * 2.0 - 1.0
    }

    /// Uniform in `[lo, hi)`.
    pub fn range(&mut self, lo: f64, hi: f64) -> f64 {
        lo + (hi - lo) * self.unit()
    }

    /// Uniform integer in `0..n`.
    pub fn below(&mut self, n: usize) -> usize {
        (self.next_u64() % n.max(1) as u64) as usize
    }
}

/// Uniform white noise in `[-amplitude, amplitude)`.
pub fn noise(seed: u64, n: usize, amplitude: f64) -> Vec<f32> {
    let mut r = Rng::new(seed);
    (0..n).map(|_| (r.bipolar() * amplitude) as f32).collect()
}

/// A sine of `amplitude` at `freq_hz` with phase `phase` radians.
pub fn sine(n: usize, freq_hz: f64, sample_rate: f64, amplitude: f64, phase: f64) -> Vec<f32> {
    (0..n).map(|i| (amplitude * (2.0 * PI * freq_hz * i as f64 / sample_rate + phase).sin()) as f32).collect()
}

/// Names of the built-in stimuli, in the order the listening set uses.
pub const STIMULI: [&str; 12] =
    ["sine", "offbin", "stack", "chord", "impulses", "chirp", "noise", "drums", "guitar", "voice", "attractor", "fractal"];

/// What a stimulus is, for manifests.
pub fn stimulus_description(name: &str) -> Option<&'static str> {
    Some(match name {
        "sine" => "440 Hz sine with slow fades",
        "offbin" => "sine at 1009.3 Hz (between FFT bins) with slow fades",
        "stack" => "sawtooth-like harmonic stack on 110 Hz, 24 partials at 1/k",
        "chord" => "A minor ninth chord of decaying harmonic tones, re-struck every 3 s, slightly different left and right",
        "impulses" => "single-sample impulses and short clicks at irregular intervals",
        "chirp" => "logarithmic sine sweep 40 Hz to 16 kHz, repeating",
        "noise" => "band-limited noise bursts (200 Hz to 6 kHz) with gaps",
        "drums" => "synthetic kick, snare and hat pattern at 120 BPM",
        "guitar" => "plucked-string melody (Karplus-Strong strings, original phrase)",
        "voice" => "voice-like vowel glides: pulse train through three moving formants with vibrato",
        "attractor" => "audio-rate Lorenz system, x and y to left and right",
        "fractal" => "harmonic tone whose partial amplitudes follow an iterated quadratic map, slowly evolving",
        _ => return None,
    })
}

fn fade(i: usize, n: usize, ramp: usize) -> f64 {
    let ramp = ramp.max(1).min(n / 2 + 1);
    let a = (i as f64 / ramp as f64).min(1.0);
    let b = ((n - 1 - i) as f64 / ramp as f64).min(1.0);
    let raised = |t: f64| 0.5 - 0.5 * (PI * t).cos();
    raised(a) * raised(b)
}

struct OnePole {
    a: f64,
    z: f64,
}

impl OnePole {
    fn lowpass(cut_hz: f64, fs: f64) -> OnePole {
        OnePole { a: 1.0 - (-2.0 * PI * cut_hz / fs).exp(), z: 0.0 }
    }
    fn run(&mut self, x: f64) -> f64 {
        self.z += self.a * (x - self.z);
        self.z
    }
}

/// Two-pole resonator (formant).
struct Resonator {
    b0: f64,
    a1: f64,
    a2: f64,
    y1: f64,
    y2: f64,
}

impl Resonator {
    fn new() -> Resonator {
        Resonator { b0: 0.0, a1: 0.0, a2: 0.0, y1: 0.0, y2: 0.0 }
    }
    fn tune(&mut self, f: f64, bw: f64, fs: f64) {
        let r = (-PI * bw / fs).exp();
        self.a1 = 2.0 * r * (2.0 * PI * f / fs).cos();
        self.a2 = -r * r;
        self.b0 = (1.0 - r) * (1.0 + r * r - 2.0 * r * (4.0 * PI * f / fs).cos()).max(0.0).sqrt();
    }
    fn run(&mut self, x: f64) -> f64 {
        let y = self.b0 * x + self.a1 * self.y1 + self.a2 * self.y2;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

fn karplus(freq: f64, fs: f64, n: usize, seed: u64, damping: f64) -> Vec<f64> {
    let period = (fs / freq).max(2.0);
    let len = period.floor() as usize;
    let frac = period - len as f64;
    let mut r = Rng::new(seed);
    let mut line: Vec<f64> = (0..len + 1).map(|_| r.bipolar()).collect();
    // Soften the pick.
    let mut lp = OnePole::lowpass(3500.0, fs);
    for v in line.iter_mut() {
        *v = lp.run(*v);
    }
    let mut out = Vec::with_capacity(n);
    let mut idx = 0usize;
    let mut prev = 0.0;
    for _ in 0..n {
        let a = line[idx];
        let b = line[(idx + 1) % (len + 1)];
        let y = a + frac * (b - a);
        out.push(y);
        let fed = damping * 0.5 * (y + prev);
        prev = y;
        line[idx] = fed;
        idx = (idx + 1) % (len + 1);
    }
    out
}

/// Generates a built-in stimulus as `(left, right)`. Peak level is at most
/// about 0.5; nothing is normalized afterwards.
pub fn stimulus(name: &str, sample_rate: f64, seconds: f64, seed: u64) -> Option<(Vec<f32>, Vec<f32>)> {
    let fs = sample_rate;
    let n = (seconds * fs).round().max(1.0) as usize;
    let ramp = (0.02 * fs) as usize;
    let mut l = vec![0.0f64; n];
    let mut r = vec![0.0f64; n];
    match name {
        "sine" | "offbin" => {
            let f = if name == "sine" { 440.0 } else { 1009.3 };
            for i in 0..n {
                let v = 0.4 * (2.0 * PI * f * i as f64 / fs).sin() * fade(i, n, ramp);
                l[i] = v;
                r[i] = v;
            }
        }
        "stack" => {
            for i in 0..n {
                let t = i as f64 / fs;
                let mut v = 0.0;
                for k in 1..=24 {
                    let f = 110.0 * k as f64;
                    if f < 0.45 * fs {
                        v += (2.0 * PI * f * t).sin() / k as f64;
                    }
                }
                let v = 0.2 * v * fade(i, n, ramp);
                l[i] = v;
                r[i] = v;
            }
        }
        "chord" => {
            // A2 C4 E4 G4 B4, struck every 3 seconds.
            let notes = [110.0, 261.63, 329.63, 392.0, 493.88];
            let strike = (3.0 * fs) as usize;
            for i in 0..n {
                let since = (i % strike) as f64 / fs;
                let env = (-since / 1.6).exp() * (since / 0.004).min(1.0);
                let t = i as f64 / fs;
                let (mut a, mut b) = (0.0, 0.0);
                for (q, f) in notes.iter().enumerate() {
                    for k in 1..=6 {
                        let fk = f * k as f64;
                        let amp = 1.0 / (k as f64).powf(1.5);
                        a += amp * (2.0 * PI * fk * t).sin();
                        // The right channel is detuned by a few cents per note.
                        b += amp * (2.0 * PI * fk * (1.0 + 0.0015 * (q as f64 - 2.0)) * t + 0.3 * q as f64).sin();
                    }
                }
                l[i] = 0.07 * a * env * fade(i, n, ramp);
                r[i] = 0.07 * b * env * fade(i, n, ramp);
            }
        }
        "impulses" => {
            let mut g = Rng::new(seed ^ 0x51);
            let mut i = (0.1 * fs) as usize;
            let mut k = 0;
            while i + 64 < n {
                if k % 3 == 2 {
                    // A 1 ms click of decaying noise.
                    let len = (0.001 * fs) as usize;
                    for m in 0..len {
                        let v = 0.5 * g.bipolar() * (1.0 - m as f64 / len as f64);
                        l[i + m] = v;
                        r[i + m] = v;
                    }
                } else {
                    let v = if k % 2 == 0 { 0.5 } else { -0.5 };
                    l[i] = v;
                    r[i] = v;
                }
                i += (g.range(0.23, 0.61) * fs) as usize;
                k += 1;
            }
        }
        "chirp" => {
            let sweep = 4.0;
            let (f0, f1) = (40.0f64, 16000.0f64.min(0.45 * fs));
            let rate = (f1 / f0).ln() / sweep;
            let period = (sweep * fs) as usize;
            for i in 0..n {
                let t = (i % period) as f64 / fs;
                let phase = 2.0 * PI * f0 * ((rate * t).exp() - 1.0) / rate;
                let v = 0.35 * phase.sin() * fade(i % period, period, ramp);
                l[i] = v;
                r[i] = v;
            }
        }
        "noise" => {
            let mut g = Rng::new(seed ^ 0x77);
            let mut lp = [OnePole::lowpass(6000.0, fs), OnePole::lowpass(6000.0, fs)];
            let mut hp = [OnePole::lowpass(200.0, fs), OnePole::lowpass(200.0, fs)];
            let burst = (0.7 * fs) as usize;
            let cycle = (1.0 * fs) as usize;
            for i in 0..n {
                let within = i % cycle;
                let env = if within < burst { fade(within, burst, ramp) } else { 0.0 };
                for (ch, out) in [&mut l, &mut r].into_iter().enumerate() {
                    let x = g.bipolar();
                    let y = lp[ch].run(x);
                    let y = y - hp[ch].run(y);
                    out[i] = 0.5 * y * env;
                }
            }
        }
        "drums" => {
            let mut g = Rng::new(seed ^ 0xD5);
            let beat = (0.5 * fs) as usize; // 120 BPM
            let mut hat_lp = OnePole::lowpass(7000.0, fs);
            let mut snare_lp = OnePole::lowpass(1800.0, fs);
            let mut kick_phase = 0.0f64;
            for i in 0..n {
                let b = i / beat;
                let t = (i % beat) as f64 / fs;
                let eighth = (i % (beat / 2)) as f64 / fs;
                let mut v = 0.0;
                if b % 2 == 0 {
                    let f = 45.0 + 110.0 * (-t / 0.03).exp();
                    kick_phase += 2.0 * PI * f / fs;
                    v += 0.45 * kick_phase.sin() * (-t / 0.18).exp();
                } else {
                    kick_phase = 0.0;
                    let nz = g.bipolar();
                    let body = nz - snare_lp.run(nz) * 0.6;
                    v += 0.28 * body * (-t / 0.09).exp() + 0.12 * (2.0 * PI * 185.0 * t).sin() * (-t / 0.05).exp();
                }
                let nz = g.bipolar();
                let hat = nz - hat_lp.run(nz);
                let hv = 0.12 * hat * (-eighth / 0.025).exp();
                l[i] = v + 0.8 * hv;
                r[i] = v + 1.0 * hv;
            }
        }
        "guitar" => {
            // E minor pentatonic phrase, one note every 0.4 s, overlapping.
            let notes = [164.81, 196.0, 220.0, 246.94, 293.66, 246.94, 220.0, 329.63, 293.66, 196.0, 164.81, 146.83];
            let step = (0.4 * fs) as usize;
            let ring = (1.6 * fs) as usize;
            let mut k = 0;
            let mut start = 0usize;
            while start < n {
                let f = notes[k % notes.len()];
                let s = karplus(f, fs, ring.min(n - start), seed.wrapping_add(k as u64 * 977), 0.996);
                let pan = 0.35 + 0.3 * ((k * 5) % 7) as f64 / 6.0;
                for (m, v) in s.iter().enumerate() {
                    let env = 1.0 - (m as f64 / ring as f64).powi(2);
                    l[start + m] += 0.3 * v * env * (1.0 - pan);
                    r[start + m] += 0.3 * v * env * pan;
                }
                start += step;
                k += 1;
            }
        }
        "voice" => {
            // Vowel targets (F1, F2, F3) for a, e, i, o, u.
            let vowels =
                [[730.0, 1090.0, 2440.0], [530.0, 1840.0, 2480.0], [270.0, 2290.0, 3010.0], [570.0, 840.0, 2410.0], [300.0, 870.0, 2240.0]];
            let mut res = [Resonator::new(), Resonator::new(), Resonator::new()];
            let glide = 0.8 * fs;
            let mut phase = 0.0f64;
            let mut g = Rng::new(seed ^ 0xA1);
            let mut breath = OnePole::lowpass(2500.0, fs);
            for i in 0..n {
                let pos = i as f64 / glide;
                let a = pos.floor() as usize % vowels.len();
                let b = (a + 1) % vowels.len();
                let x = pos.fract();
                let x = x * x * (3.0 - 2.0 * x);
                if i % 16 == 0 {
                    for (q, rz) in res.iter_mut().enumerate() {
                        let f = vowels[a][q] + (vowels[b][q] - vowels[a][q]) * x;
                        rz.tune(f.min(0.45 * fs), 70.0 + 40.0 * q as f64, fs);
                    }
                }
                let t = i as f64 / fs;
                let phrase = (t / 2.4).floor();
                let f0 = 130.0 * 2f64.powf(((phrase as i64 * 3) % 7) as f64 / 12.0) * (1.0 + 0.012 * (2.0 * PI * 5.3 * t).sin());
                phase += f0 / fs;
                if phase >= 1.0 {
                    phase -= 1.0;
                }
                // Band-limited-ish glottal pulse: a skewed raised cosine.
                let pulse = if phase < 0.4 { 0.5 - 0.5 * (2.0 * PI * phase / 0.4).cos() } else { 0.0 } - 0.2;
                let src = pulse + 0.03 * breath.run(g.bipolar());
                let v = res[0].run(src) + 0.6 * res[1].run(src) + 0.3 * res[2].run(src);
                let within = (t % 2.4) / 2.4;
                let env = (within / 0.05).min(1.0) * ((1.0 - within) / 0.15).min(1.0);
                let v = 0.9 * v * env * fade(i, n, ramp);
                l[i] = v;
                r[i] = v;
            }
        }
        "attractor" => {
            // Lorenz system integrated with RK4 at audio rate.
            let (sigma, rho, beta) = (10.0, 28.0, 8.0 / 3.0);
            let speed = 180.0; // system time units per second
            let h = speed / fs;
            let mut s = [0.1 + (seed % 97) as f64 * 1e-3, 0.0, 20.0];
            let f = |s: [f64; 3]| [sigma * (s[1] - s[0]), s[0] * (rho - s[2]) - s[1], s[0] * s[1] - beta * s[2]];
            let mut dc = [OnePole::lowpass(20.0, fs), OnePole::lowpass(20.0, fs)];
            for i in 0..n {
                let k1 = f(s);
                let k2 = f([s[0] + 0.5 * h * k1[0], s[1] + 0.5 * h * k1[1], s[2] + 0.5 * h * k1[2]]);
                let k3 = f([s[0] + 0.5 * h * k2[0], s[1] + 0.5 * h * k2[1], s[2] + 0.5 * h * k2[2]]);
                let k4 = f([s[0] + h * k3[0], s[1] + h * k3[1], s[2] + h * k3[2]]);
                for q in 0..3 {
                    s[q] += h / 6.0 * (k1[q] + 2.0 * k2[q] + 2.0 * k3[q] + k4[q]);
                }
                let (a, b) = (s[0] / 45.0, s[1] / 60.0);
                l[i] = (a - dc[0].run(a)) * fade(i, n, ramp);
                r[i] = (b - dc[1].run(b)) * fade(i, n, ramp);
            }
        }
        "fractal" => {
            // Partial amplitudes from the orbit of z -> z^2 + c with c moving
            // slowly along a path inside the Mandelbrot set's main cardioid.
            let partials = 20;
            let mut amps = vec![0.0f64; partials];
            let mut target = vec![0.0f64; partials];
            let mut phases = vec![0.0f64; partials];
            let base = 82.41;
            for i in 0..n {
                let t = i as f64 / fs;
                if i % 256 == 0 {
                    let ang = 2.0 * PI * t / 9.0;
                    let rad = 0.22 + 0.02 * (2.0 * PI * t / 2.3).sin();
                    let (cr, ci) = (rad * ang.cos() - 0.1, rad * ang.sin());
                    let (mut zr, mut zi) = (0.0f64, 0.0f64);
                    for (k, tg) in target.iter_mut().enumerate() {
                        let nr = zr * zr - zi * zi + cr;
                        zi = 2.0 * zr * zi + ci;
                        zr = nr;
                        *tg = (zr * zr + zi * zi).sqrt().min(2.0) / (1.0 + 0.35 * k as f64);
                    }
                }
                let (mut a, mut b) = (0.0, 0.0);
                for k in 0..partials {
                    amps[k] += 0.002 * (target[k] - amps[k]);
                    let f = base * (k + 1) as f64;
                    if f >= 0.45 * fs {
                        continue;
                    }
                    phases[k] += f / fs;
                    if phases[k] >= 1.0 {
                        phases[k] -= 1.0;
                    }
                    let s = (2.0 * PI * phases[k]).sin();
                    a += amps[k] * s;
                    b += amps[k] * (2.0 * PI * phases[k] + 0.4 * k as f64).sin();
                    let _ = s;
                }
                l[i] = 0.3 * a * fade(i, n, ramp);
                r[i] = 0.3 * b * fade(i, n, ramp);
            }
        }
        _ => return None,
    }
    let clip = |v: f64| v.max(-0.98).min(0.98) as f32;
    Some((l.into_iter().map(clip).collect(), r.into_iter().map(clip).collect()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tone_measurements_find_an_off_grid_sine() {
        let fs = 48000.0;
        let x = sine(16384, 1009.3, fs, 0.25, 0.4);
        assert!((tone_amplitude(&x, 1009.3, fs) - 0.25).abs() < 1e-3);
        let (f, a) = dominant_tone(&x, fs, 100.0, 5000.0);
        assert!((f - 1009.3).abs() < 0.05, "{f}");
        assert!((a - 0.25).abs() < 1e-3);
        assert!((rms(&x) - 0.25 / 2f64.sqrt()).abs() < 1e-3);
        assert!((peak(&x) - 0.25).abs() < 1e-4);
        assert!((db(0.1) + 20.0).abs() < 1e-12);
    }

    #[test]
    fn band_and_weighted_levels_add_up() {
        let fs = 48000.0;
        let lo = sine(32768, 100.0, fs, 0.2, 0.0);
        let hi = sine(32768, 3000.0, fs, 0.1, 0.0);
        let x: Vec<f32> = lo.iter().zip(&hi).map(|(a, b)| a + b).collect();
        assert!((band_rms(&x, fs, 50.0, 200.0) - 0.2 / 2f64.sqrt()).abs() < 2e-3);
        assert!((band_rms(&x, fs, 2000.0, 4000.0) - 0.1 / 2f64.sqrt()).abs() < 2e-3);
        assert!((band_rms(&x, fs, 0.0, fs) - rms(&x)).abs() < 1e-6);
        // A-weighting: about 0 dB at 1 kHz, about -19.1 dB at 100 Hz, +1.2 dB at 3 kHz.
        assert!(db(a_weight(1000.0)).abs() < 0.05);
        assert!((db(a_weight(100.0)) + 19.1).abs() < 0.2);
        assert!((db(a_weight(3000.0)) - 1.2).abs() < 0.2);
        let aw = a_weighted_rms(&x, fs);
        let want = ((0.2 / 2f64.sqrt() * a_weight(100.0)).powi(2) + (0.1 / 2f64.sqrt() * a_weight(3000.0)).powi(2)).sqrt();
        assert!((aw - want).abs() < 2e-3, "{aw} vs {want}");
        assert!((centroid_hz(&hi, fs) - 3000.0).abs() < 5.0);
    }

    #[test]
    fn difference_and_correlation_helpers() {
        let a = [0.5f32, -0.25, 0.0, 1.0];
        let b = [0.5f32, -0.20, 0.0, 0.5];
        assert!((max_abs_diff(&a, &b) - 0.5).abs() < 1e-9);
        assert!((rms_diff(&a, &a)).abs() < 1e-15);
        assert!((correlation(&a, &a) - 1.0).abs() < 1e-12);
        let neg: Vec<f32> = a.iter().map(|v| -v).collect();
        assert!((correlation(&a, &neg) + 1.0).abs() < 1e-12);
        assert_eq!(correlation(&a, &[0.0; 4]), 0.0);
    }

    #[test]
    fn stimuli_are_reproducible_bounded_and_audible() {
        for name in STIMULI {
            assert!(stimulus_description(name).is_some());
            let (l, r) = stimulus(name, 48000.0, 3.0, 2026).unwrap();
            let (l2, r2) = stimulus(name, 48000.0, 3.0, 2026).unwrap();
            assert_eq!(l, l2, "{name} is not reproducible");
            assert_eq!(r, r2);
            assert_eq!(l.len(), 144000);
            assert!(l.iter().chain(&r).all(|v| v.is_finite() && v.abs() <= 0.98), "{name}");
            assert!(peak(&l) > 0.02 && peak(&l) < 0.98, "{name} peak {}", peak(&l));
            assert!(rms(&l) > 0.002, "{name} rms {}", rms(&l));
            assert!(a_weighted_rms(&l, 48000.0) > 0.0005, "{name} is not in the audible band");
        }
        assert!(stimulus("nope", 48000.0, 1.0, 0).is_none());
        // Other sample rates work and keep the pitch.
        let (l, _) = stimulus("sine", 96000.0, 1.0, 0).unwrap();
        let (f, _) = dominant_tone(&l[24000..72000], 96000.0, 100.0, 2000.0);
        assert!((f - 440.0).abs() < 0.5);
    }

    #[test]
    fn rng_is_deterministic_and_in_range() {
        let mut a = Rng::new(5);
        let mut b = Rng::new(5);
        for _ in 0..1000 {
            let u = a.unit();
            assert_eq!(u, b.unit());
            assert!((0.0..1.0).contains(&u));
        }
        assert!(Rng::new(1).below(10) < 10);
        let x = noise(3, 1000, 0.5);
        assert!(x.iter().all(|v| v.abs() <= 0.5));
        assert_eq!(x, noise(3, 1000, 0.5));
    }
}
