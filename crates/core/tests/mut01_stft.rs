//! MUT-01: the streaming STFT/WOLA engine against an independent direct-DFT
//! overlap-add model: window sum, exact latency including start-up and
//! drain, neutral reconstruction error at every named sample rate, mono and
//! stereo, DC, Nyquist, silence, chirp and noise, in-place and separate
//! buffers, ring wrap and arbitrary block sizes, and proof that the neutral
//! wet path is the real transform and not a dry shortcut.

mod common;

use common::*;
use mut_core::analysis::{db, max_abs_diff, rms, rms_diff, sine};
use mut_core::engine::{AudioBlock, Engine};
use mut_core::params::{ParamId, Patch};
use std::f64::consts::PI;

const RATES: [f64; 7] = [32000.0, 44100.0, 48000.0, 88200.0, 96000.0, 176400.0, 192000.0];
/// The contract's neutral reconstruction bound for input in [-0.5, 0.5].
const NEUTRAL_MAX_ERROR: f64 = 2e-6;

#[test]
fn the_squared_window_overlaps_to_exactly_two() {
    let w = window(N);
    assert_eq!(w.len(), 2048);
    let mut worst: f64 = 0.0;
    for m in 0..H {
        let s: f64 = (0..4).map(|q| w[m + q * H] * w[m + q * H]).sum();
        worst = worst.max((s - 2.0).abs());
    }
    assert!(worst < 4e-15, "overlap sum deviates by {worst}");
    // The production window is this window.
    let production = mut_core::spectral::stft::sqrt_hann(N);
    let differs = w.iter().zip(&production).fold(0.0f64, |m, (a, b)| m.max((a - b).abs()));
    assert!(differs < 1e-15, "production window differs from the formula by {differs}");
    println!("MUT-01 window: max |sum w^2 - 2| = {worst:.3e}");
}

#[test]
fn the_reference_model_itself_reconstructs() {
    // The independent model must be a perfect-reconstruction system on its
    // own before it can judge the engine.
    let input: Vec<f64> = lcg_noise(11, 3000, 0.5).iter().map(|v| *v as f64).collect();
    let out = reference_wola(&input, N, 3000 + N + 600, |_, _| {});
    let mut worst: f64 = 0.0;
    for (i, v) in out.iter().enumerate() {
        let want = if i >= N && i - N < input.len() { input[i - N] } else { 0.0 };
        worst = worst.max((v - want).abs());
    }
    assert!(worst < 1e-12, "reference model error {worst}");
}

#[test]
fn production_analysis_frames_match_the_direct_dft() {
    let input = lcg_noise(3, 6 * H, 0.5);
    let input64: Vec<f64> = input.iter().map(|v| *v as f64).collect();
    let dft = Dft::new(N);
    let w = window(N);
    let mut e = engine(48000.0, 1, &Patch::default());
    let mut buf = input.clone();
    for j in 0..6 {
        e.process(AudioBlock::MonoInPlace(&mut buf[j * H..(j + 1) * H]), &[]);
        assert_eq!(e.frames_done(), j as u64 + 1);
        let want = analysis_frame(&dft, &w, &input64, j, N, H);
        let got = e.input_spectrum(0);
        let mut worst: f64 = 0.0;
        for k in 0..K {
            worst = worst.max(((got[k].re - want[k].re).powi(2) + (got[k].im - want[k].im).powi(2)).sqrt());
        }
        assert!(worst < 1e-13, "frame {j}: spectrum differs from the direct DFT by {worst}");
        // Neutral: the wet frame is the analysis frame, bit for bit.
        assert_eq!(e.output_spectrum(0), e.input_spectrum(0));
        // Real endpoints.
        assert!(got[0].im.abs() < 1e-15 && got[K - 1].im.abs() < 1e-15);
    }
}

#[test]
fn impulses_come_out_exactly_n_frames_later_from_the_first_sample_on() {
    for at in [0usize, 1, 100, 511, 512, 513, 1023, 2047, 2048, 3000] {
        let mut input = vec![0.0f32; at + 1];
        input[at] = 0.5;
        let input = padded(&input, N + 3 * H);
        let mut e = engine(48000.0, 1, &Patch::default());
        let out = run_mono(&mut e, &input, 64);
        let want = delayed(&input, N);
        let err = max_abs_diff(&out, &want);
        assert!(err <= NEUTRAL_MAX_ERROR, "impulse at {at}: error {err}");
        // Nothing audible before the latency has passed.
        let before = out[..at + N].iter().fold(0.0f64, |m, v| m.max(v.abs() as f64));
        assert!(before <= NEUTRAL_MAX_ERROR, "impulse at {at}: pre-echo {before}");
        assert!((out[at + N] - 0.5).abs() as f64 <= NEUTRAL_MAX_ERROR);
        assert_eq!(e.latency_frames() as usize, N);
    }
}

#[test]
fn neutral_reconstruction_nulls_at_every_rate_mono_and_stereo() {
    println!("MUT-01 neutral null (input in [-0.5, 0.5], bound {NEUTRAL_MAX_ERROR:e}):");
    for fs in RATES {
        let len = 5 * N + 777;
        let a = padded(&lcg_noise(fs as u64, len, 0.5), N + 2 * H);
        let b = padded(&lcg_noise(fs as u64 + 1, len, 0.5), N + 2 * H);
        // Mono.
        let mut e = engine(fs, 1, &Patch::default());
        let out = run_mono(&mut e, &a, 256);
        let want = delayed(&a, N);
        let (mx, rm) = (max_abs_diff(&out, &want), rms_diff(&out, &want));
        assert!(mx <= NEUTRAL_MAX_ERROR, "{fs} Hz mono: {mx}");
        // Stereo: the channels do not leak into each other.
        let mut e = engine(fs, 2, &Patch::default());
        let (l, r) = run_stereo(&mut e, &a, &b, 256);
        let (ml, mr) = (max_abs_diff(&l, &want), max_abs_diff(&r, &delayed(&b, N)));
        assert!(ml <= NEUTRAL_MAX_ERROR && mr <= NEUTRAL_MAX_ERROR, "{fs} Hz stereo: {ml} {mr}");
        assert_eq!(l, out, "left of a stereo engine equals the mono engine on the same input");
        println!("  {fs:>8} Hz: max {mx:.3e}, rms {rm:.3e} (input rms {:.3}, {:.1} dBFS)", rms(&a), db(rms(&a)));
        let m = e.take_meter();
        assert_eq!((m.dsp_faults, m.invalid_samples, m.protected_samples), (0, 0, 0));
    }
}

#[test]
fn dc_nyquist_chirp_and_silence() {
    let fs = 48000.0;
    let len = 4 * N;
    let dc = vec![0.5f32; len];
    let nyquist: Vec<f32> = (0..len).map(|i| if i % 2 == 0 { 0.5 } else { -0.5 }).collect();
    let chirp: Vec<f32> = (0..len)
        .map(|i| {
            let t = i as f64 / fs;
            (0.5 * (2.0 * PI * (20.0 * t + 0.5 * 140000.0 * t * t)).sin()) as f32
        })
        .collect();
    let tone = sine(len, 1009.3, fs, 0.5, 0.2);
    for (name, sig) in [("dc", dc), ("nyquist", nyquist), ("chirp", chirp), ("off-bin tone", tone)] {
        let input = padded(&sig, N + 2 * H);
        let mut e = engine(fs, 1, &Patch::default());
        let out = run_mono(&mut e, &input, 512);
        let err = max_abs_diff(&out, &delayed(&input, N));
        assert!(err <= NEUTRAL_MAX_ERROR, "{name}: {err}");
        println!("MUT-01 {name}: max error {err:.3e}");
    }
    // Silence in, exact silence out, and the engine knows it is quiet.
    let mut e = engine(fs, 2, &Patch::default());
    let zeros = vec![0.0f32; 3 * N];
    let (l, r) = run_stereo(&mut e, &zeros, &zeros, 300);
    assert!(l.iter().chain(&r).all(|v| v.to_bits() == 0), "silence must stay bit-exact zero");
    assert!(e.is_quiet());
}

#[test]
fn the_neutral_wet_path_is_the_transform_not_a_dry_shortcut() {
    // (1) It matches the independent overlap-add model to rounding error.
    let fs = 48000.0;
    let len = 3 * N + 300;
    let input = padded(&lcg_noise(77, len, 0.5), N + H);
    let input64: Vec<f64> = input.iter().map(|v| *v as f64).collect();
    let reference = reference_wola(&input64, N, input.len(), |_, _| {});
    let mut e = engine(fs, 1, &Patch::default());
    let out = run_mono(&mut e, &input, 128);
    let mut worst: f64 = 0.0;
    for i in 0..out.len() {
        worst = worst.max((out[i] as f64 - reference[i]).abs());
    }
    // f32 output quantization of values up to 0.5 is 3e-8.
    assert!(worst < 4e-8, "engine vs direct-DFT model: {worst}");

    // (2) It is not the dry path: the dry path (Mix = 0) is bit-exact, the
    // wet path carries the transform's rounding error.
    let mut dry_engine = engine(fs, 1, &Patch::default().with(ParamId::Mix, 0.0));
    let dry = run_mono(&mut dry_engine, &input, 128);
    assert_eq!(dry, delayed(&input, N), "Mix = 0 is the exact delayed input");
    let differing = out.iter().zip(&dry).filter(|(a, b)| a.to_bits() != b.to_bits()).count();
    assert!(
        differing > out.len() / 20,
        "the wet path is bit-identical to the dry path in all but {differing} samples: it is being bypassed"
    );
    assert!(max_abs_diff(&out, &dry) <= NEUTRAL_MAX_ERROR);

    // (3) A change to the spectrum is heard: halving every coefficient in
    // the model halves the engine's output when Wet Gain is -6.0206 dB.
    let gain_db = 20.0 * 0.5f64.log10();
    let mut half_engine = engine(fs, 1, &Patch::default().with(ParamId::WetGainDb, gain_db));
    let half = run_mono(&mut half_engine, &input, 128);
    let half_reference = reference_wola(&input64, N, input.len(), |_, c| {
        for v in c.iter_mut() {
            *v = v.scale(0.5);
        }
    });
    let mut worst: f64 = 0.0;
    for i in 0..half.len() {
        worst = worst.max((half[i] as f64 - half_reference[i]).abs());
    }
    assert!(worst < 4e-8, "scaled spectrum: {worst}");
}

#[test]
fn separate_buffers_in_place_and_any_block_size_give_the_same_bits() {
    let fs = 44100.0;
    let len = 7 * N + 123; // several ring wraps
    let a = lcg_noise(5, len, 0.5);
    let b = lcg_noise(6, len, 0.5);
    let mut e = engine(fs, 2, &Patch::default());
    let (ref_l, ref_r) = run_stereo(&mut e, &a, &b, len);
    for block in [1usize, 7, 64, 127, 256, 511, 512, 513, 1024, 2048, 5000] {
        let mut e = engine(fs, 2, &Patch::default());
        let (l, r) = run_stereo(&mut e, &a, &b, block);
        assert_eq!(l, ref_l, "block {block}");
        assert_eq!(r, ref_r, "block {block}");
    }
    // Separate input and output buffers.
    let mut e = engine(fs, 2, &Patch::default());
    let (mut out_l, mut out_r) = (vec![9.0f32; len], vec![9.0f32; len]);
    let mut at = 0;
    while at < len {
        let end = (at + 333).min(len);
        let st = e.process(
            AudioBlock::Stereo {
                in_left: &a[at..end],
                in_right: &b[at..end],
                out_left: &mut out_l[at..end],
                out_right: &mut out_r[at..end],
            },
            &[],
        );
        assert!(st.block_error.is_none());
        at = end;
    }
    assert_eq!(out_l, ref_l);
    assert_eq!(out_r, ref_r);
    // Mono, separate.
    let mut e1 = engine(fs, 1, &Patch::default());
    let want = run_mono(&mut e1, &a, 4096);
    let mut e2 = engine(fs, 1, &Patch::default());
    let mut out = vec![0.0f32; len];
    e2.process(AudioBlock::Mono { input: &a, output: &mut out }, &[]);
    assert_eq!(out, want);
    assert_eq!(want, ref_l, "mono equals the left channel of stereo");
}

#[test]
fn the_tail_drains_to_exact_zero_and_reset_restarts_the_timeline() {
    let fs = 48000.0;
    let burst = lcg_noise(9, 1000, 0.5);
    let input = padded(&burst, 4 * N);
    let mut e = engine(fs, 1, &Patch::default());
    let out = run_mono(&mut e, &input, 100);
    // The last input sample (999) comes out at 999 + N. The frames that
    // still contain it reconstruct rounding-level residue (1e-16) for up to
    // one more window; after that the output is exact zero.
    let residue = out[1000 + N..1000 + 2 * N].iter().fold(0.0f64, |m, v| m.max(v.abs() as f64));
    assert!(residue < 1e-12, "residue after the signal: {residue}");
    assert!(out[1000 + 2 * N..].iter().all(|v| v.to_bits() == 0), "drain must end in exact zeros");
    assert!(e.is_quiet());
    assert_eq!(e.take_meter().tail_frames_left, 0);
    // Reset in the middle of a signal: the next output is as from a fresh engine.
    let mut fresh = engine(fs, 1, &Patch::default());
    let want = run_mono(&mut fresh, &input, 100);
    let mut e = engine(fs, 1, &Patch::default());
    let _ = run_mono(&mut e, &lcg_noise(1, 1234, 0.5), 100);
    assert!(!e.is_quiet());
    e.reset();
    assert!(e.is_quiet());
    assert_eq!((e.position(), e.frames_done()), (0, 0));
    assert_eq!(run_mono(&mut e, &input, 100), want);
}

#[test]
fn prepare_refuses_unsupported_rates_and_layouts() {
    for fs in RATES {
        for ch in [1, 2] {
            assert!(Engine::prepare(spec(fs, ch), &Patch::default()).is_ok());
        }
    }
    assert!(Engine::prepare(spec(22050.0, 2), &Patch::default()).is_err());
    assert!(Engine::prepare(spec(384000.0, 2), &Patch::default()).is_err());
    assert!(Engine::prepare(spec(48000.0, 3), &Patch::default()).is_err());
}
