//! MUT-04: the output stage and the transient blend. Aligned dry/wet/bypass
//! with exact endpoints, a linear (not equal-power) mix, the wet-only gain
//! and ceiling, input sanitizing with the documented dry bound, real
//! counters, and measured attack preservation with and without Protect.

mod common;

use common::*;
use mut_core::analysis::{correlation, db, max_abs_diff, peak, rms, rms_diff, sine, stimulus};
use mut_core::engine::{wet_ceiling, AudioBlock, WET_CEILING};
use mut_core::params::{ParamId as P, Patch};
use mut_core::TimedEvent;

const FS: f64 = 48000.0;

fn destructive() -> Patch {
    // Deep moving phase plus heavy smear: attacks are spread over the frame.
    Patch::default()
        .with(P::Phase, 1.0)
        .with(P::EvolutionHz, 2.0)
        .with(P::Diffusion, 0.8)
        .with(P::RadiusBins, 10.0)
        .with(P::TransientProtect, 0.0)
}

#[test]
fn neutral_dry_wet_and_any_mix_null_against_the_delayed_input() {
    let input = padded(&lcg_noise(101, 9 * N, 0.5), 2 * N);
    let want = delayed(&input, N);
    println!("MUT-04 neutral mix null (max error, rms out / rms in):");
    for mix in [0.0, 0.25, 0.5, 0.75, 1.0] {
        let mut e = engine(FS, 1, &Patch::default().with(P::Mix, mix));
        let out = run_mono(&mut e, &input, 256);
        let err = max_abs_diff(&out, &want);
        assert!(err <= 2e-6, "mix {mix}: {err}");
        // Correlated dry and wet sum linearly: no +3 dB at 50 %.
        let ratio = rms(&out) / rms(&want);
        assert!((ratio - 1.0).abs() < 1e-6, "mix {mix}: level changed by {:.4} dB", db(ratio));
        println!("  mix {mix:.2}: {err:.3e}, {:+.6} dB", db(ratio));
        if mix == 0.0 {
            assert_eq!(out, want, "Mix = 0 is the admitted input bit for bit, N frames late");
        }
    }
}

#[test]
fn full_bypass_is_bit_exact_and_keeps_the_latency() {
    let input = padded(&lcg_noise(103, 6 * N, 0.5), 2 * N);
    let want = delayed(&input, N);
    let mut e = engine(FS, 2, &destructive().with(P::Feedback, 0.9).with(P::Bypass, 1.0));
    let (l, r) = run_stereo(&mut e, &input, &input, 300);
    assert_eq!(l, want, "engaged bypass is the delayed input, exactly");
    assert_eq!(r, want);
    assert_eq!(e.latency_frames() as usize, N, "bypass does not change the latency");
    // Processing continued inside: the engine is not quiet-by-shortcut and
    // re-entry has a live spectral state.
    assert!(e.frames_done() > 0);
    assert!(e.output_spectrum(0).iter().any(|z| z.norm() > 0.0) || e.feedback_memory(0).iter().any(|z| z.norm() > 0.0));
}

#[test]
fn the_bypass_ramp_is_linear_five_milliseconds_and_exact_at_both_ends() {
    let input = lcg_noise(107, 12 * N, 0.4);
    let patch = destructive();
    // References: all wet, and the exact delayed dry.
    let mut wet_engine = engine(FS, 1, &patch);
    let wet = run_mono(&mut wet_engine, &input, 256);
    let dry = delayed(&input, N);
    assert!(rms_diff(&wet, &dry) > 0.01, "the fixture must change the sound");
    let on_at = 5 * N + 37;
    let off_at = 8 * N + 11;
    let mut e = engine(FS, 1, &patch);
    let out = run_mono_events(
        &mut e,
        &input,
        &[256],
        &[(on_at, TimedEvent::new(0, P::Bypass, 1.0)), (off_at, TimedEvent::new(0, P::Bypass, 0.0))],
    );
    let ramp = 240usize; // 5 ms at 48 kHz
    for i in 0..out.len() {
        // Wet share: 1 before, linear ramp down over 240 samples, 0 while
        // bypassed, linear ramp up.
        let m = if i < on_at {
            1.0
        } else if i < on_at + ramp {
            1.0 - (i - on_at + 1) as f64 / ramp as f64
        } else if i < off_at {
            0.0
        } else if i < off_at + ramp {
            (i - off_at + 1) as f64 / ramp as f64
        } else {
            1.0
        };
        let want = (1.0 - m) * dry[i] as f64 + m * wet[i] as f64;
        assert!((out[i] as f64 - want).abs() < 2e-7, "sample {i}: {} vs {want} (m = {m})", out[i]);
        if m == 0.0 {
            assert_eq!(out[i].to_bits(), dry[i].to_bits(), "sample {i}: bypassed output must be the dry sample exactly");
        }
        if m == 1.0 {
            assert_eq!(out[i].to_bits(), wet[i].to_bits(), "sample {i}: un-bypassed output must be the wet sample exactly");
        }
    }
}

#[test]
fn rapid_bypass_toggles_retarget_from_where_they_are() {
    let input = lcg_noise(109, 6 * N, 0.4);
    let patch = destructive();
    let mut wet_engine = engine(FS, 1, &patch);
    let wet = run_mono(&mut wet_engine, &input, 256);
    let dry = delayed(&input, N);
    // Toggle every 100 samples (less than the 240-sample ramp).
    let mut events = Vec::new();
    let start = 3 * N;
    for q in 0..20 {
        events.push((start + q * 100, TimedEvent::new(0, P::Bypass, if q % 2 == 0 { 1.0 } else { 0.0 })));
    }
    let mut e = engine(FS, 1, &patch);
    let out = run_mono_events(&mut e, &input, &[64], &events);
    // Model: ramp position moves one step per sample towards the target.
    let mut pos: i64 = 0;
    let mut target = 0i64;
    let mut next = 0;
    for i in 0..out.len() {
        while next < events.len() && events[next].0 == i {
            target = if events[next].1.value >= 0.5 { 240 } else { 0 };
            next += 1;
        }
        pos += (target - pos).signum();
        let m = 1.0 - pos as f64 / 240.0;
        let want = (1.0 - m) * dry[i] as f64 + m * wet[i] as f64;
        assert!((out[i] as f64 - want).abs() < 2e-7, "sample {i}: {} vs {want}", out[i]);
    }
    // The last toggle (q = 19) was "off": the output ends fully wet.
    assert_eq!(out[out.len() - 1].to_bits(), wet[wet.len() - 1].to_bits());
    // Any block partition gives the same bits.
    let mut e2 = engine(FS, 1, &patch);
    assert_eq!(run_mono_events(&mut e2, &input, &[1, 7, 511, 3], &events), out);
}

#[test]
fn wet_gain_acts_on_the_wet_signal_only() {
    let input = padded(&lcg_noise(113, 4 * N, 0.05), 2 * N);
    let want = delayed(&input, N);
    // Mix = 0: the gain is irrelevant.
    let mut e = engine(FS, 1, &Patch::default().with(P::Mix, 0.0).with(P::WetGainDb, 12.0));
    assert_eq!(run_mono(&mut e, &input, 256), want);
    // Mix = 1: exactly the gain (signal stays below the knee).
    for gain_db in [-36.0, -6.0, 6.0, 12.0] {
        let mut e = engine(FS, 1, &Patch::default().with(P::WetGainDb, gain_db));
        let out = run_mono(&mut e, &input, 256);
        let g = 10f64.powf(gain_db / 20.0);
        let err = out.iter().zip(&want).fold(0.0f64, |m, (a, b)| m.max((*a as f64 - g * *b as f64).abs()));
        assert!(err < 1e-7 * g.max(1.0), "{gain_db} dB: {err}");
        assert_eq!(e.take_meter().protected_samples, 0);
    }
    // Mix = 0.5 at +12 dB: half dry plus half of the boosted wet.
    let mut e = engine(FS, 1, &Patch::default().with(P::Mix, 0.5).with(P::WetGainDb, 12.0));
    let out = run_mono(&mut e, &input, 256);
    let k = 0.5 + 0.5 * 10f64.powf(12.0 / 20.0);
    let err = out.iter().zip(&want).fold(0.0f64, |m, (a, b)| m.max((*a as f64 - k * *b as f64).abs()));
    assert!(err < 1e-6, "{err}");
}

#[test]
fn the_wet_signal_never_exceeds_the_ceiling_and_the_counters_are_real() {
    // Full-scale noise at +12 dB through the neutral path: far above the knee.
    let input = padded(&lcg_noise(127, 4 * N, 1.0), 2 * N);
    let mut e = engine(FS, 2, &Patch::default().with(P::WetGainDb, 12.0));
    let (l, r) = run_stereo(&mut e, &input, &input, 256);
    let m = e.take_meter();
    assert!(peak(&l) <= WET_CEILING + 1e-7 && peak(&r) <= WET_CEILING + 1e-7, "wet peak {}", peak(&l));
    assert!(peak(&l) > 0.98, "the ceiling is reached, not undershot");
    assert!(m.protected_samples > 1000, "the ceiling worked and must say so");
    assert!(m.wet_pre_peak > 3.0 && (m.wet_post_peak as f64) <= WET_CEILING + 1e-7 && m.wet_post_peak > 0.98);
    assert!((m.input_peak[0] - peak(&input) as f32).abs() < 1e-6 && m.input_peak[1] == m.input_peak[0]);
    assert!((m.output_peak[0] as f64 - peak(&l)).abs() < 1e-6);
    assert_eq!((m.invalid_samples, m.dsp_faults), (0, 0));
    // The shape of the ceiling on real output: below the knee nothing changes.
    let want = delayed(&input, N);
    for i in 0..l.len() {
        let pre = 10f64.powf(12.0 / 20.0) * want[i] as f64;
        assert!((l[i] as f64 - wet_ceiling(pre)).abs() < 2e-6, "sample {i}");
    }
    // A quiet signal at 0 dB engages nothing.
    let mut e = engine(FS, 1, &Patch::default());
    let _ = run_mono(&mut e, &lcg_noise(1, 4 * N, 0.8), 256);
    assert_eq!(e.take_meter().protected_samples, 0);
    // Peaks are per window: a second read after silence shows silence.
    let _ = run_mono(&mut e, &vec![0.0f32; 4 * N], 256);
    let _ = e.take_meter();
    let _ = run_mono(&mut e, &vec![0.0f32; 256], 256);
    let quiet = e.take_meter();
    assert_eq!((quiet.input_peak[0], quiet.output_peak[0], quiet.wet_post_peak), (0.0, 0.0, 0.0));
}

#[test]
fn legal_headroom_passes_dry_and_invalid_input_is_sanitized_and_counted() {
    // Finite samples up to +18 dBFS (8.0) are legal: the dry path keeps them.
    let hot: Vec<f32> = lcg_noise(131, 4 * N, 1.0).iter().map(|v| v * 6.0).collect();
    let input = padded(&hot, 2 * N);
    let mut e = engine(FS, 1, &Patch::default().with(P::Mix, 0.0));
    let out = run_mono(&mut e, &input, 256);
    assert_eq!(out, delayed(&input, N), "above-full-scale dry audio must not be touched");
    assert_eq!(e.take_meter().invalid_samples, 0);
    // The same through the wet path is limited: the mix is bounded by the
    // delayed dry peak and the ceiling, never by a blanket 0.99.
    for mix in [0.3, 0.7, 1.0] {
        let mut e = engine(FS, 1, &Patch::default().with(P::Mix, mix));
        let out = run_mono(&mut e, &input, 256);
        let dry = delayed(&input, N);
        for i in 0..out.len() {
            let bound = (dry[i].abs() as f64).max(WET_CEILING) + 1e-6;
            assert!((out[i].abs() as f64) <= bound, "mix {mix} sample {i}: {} > {bound}", out[i]);
            assert!(out[i].abs() <= 8.0);
        }
        if mix == 1.0 {
            assert!(peak(&out) <= WET_CEILING + 1e-7);
        }
    }
    // NaN, infinities and out-of-range samples.
    let mut bad = lcg_noise(137, 4 * N, 0.3);
    bad[100] = f32::NAN;
    bad[101] = f32::INFINITY;
    bad[102] = f32::NEG_INFINITY;
    bad[103] = 1e30;
    bad[104] = -100.0;
    bad[105] = 8.0; // exactly the limit: legal
    let mut sanitized = bad.clone();
    sanitized[100] = 0.0;
    sanitized[101] = 0.0;
    sanitized[102] = 0.0;
    sanitized[103] = 8.0;
    sanitized[104] = -8.0;
    let input = padded(&bad, 2 * N);
    let mut e = engine(FS, 1, &Patch::default().with(P::Mix, 0.0));
    let out = run_mono(&mut e, &input, 256);
    assert_eq!(out, delayed(&padded(&sanitized, 2 * N), N), "the dry path carries the sanitized samples");
    assert_eq!(e.take_meter().invalid_samples, 5);
    // Through every operator: finite, bounded, no DSP fault.
    let mut e = engine(
        FS,
        2,
        &destructive()
            .with(P::Feedback, 0.96)
            .with(P::Erosion, 1.0)
            .with(P::WarpMix, 1.0)
            .with(P::WarpShape, 0.5)
            .with(P::Replication, 0.8)
            .with(P::WetGainDb, 12.0),
    );
    let (l, r) = run_stereo(&mut e, &input, &input, 100);
    assert!(l.iter().chain(&r).all(|v| v.is_finite() && v.abs() <= 0.99));
    let m = e.take_meter();
    assert_eq!((m.invalid_samples, m.dsp_faults), (10, 0), "invalid input is counted per channel and is not a DSP fault");
    // A block of nothing but NaN.
    let mut e = engine(FS, 1, &Patch::default());
    let mut nan = vec![f32::NAN; 3 * N];
    e.process(AudioBlock::MonoInPlace(&mut nan), &[]);
    assert!(nan.iter().all(|v| v.to_bits() == 0), "NaN in, exact silence out");
    assert!(e.is_quiet());
}

/// Mean correlation between dry and aligned wet over the first 8 ms after
/// each onset in `onsets`.
fn attack_correlation(dry: &[f32], wet_aligned: &[f32], onsets: &[usize]) -> f64 {
    let win = (0.008 * FS) as usize;
    let mut sum = 0.0;
    let mut n = 0;
    for &o in onsets {
        if o + win <= dry.len() {
            sum += correlation(&dry[o..o + win], &wet_aligned[o..o + win]);
            n += 1;
        }
    }
    sum / n.max(1) as f64
}

#[test]
fn protect_restores_attacks_measurably_and_leaves_steady_tones_alone() {
    // Fixture 1: the synthetic drum pattern (a hit every 0.5 s).
    let (drums, _) = stimulus("drums", FS, 6.0, 2026).unwrap();
    let onsets: Vec<usize> = (0..11).map(|b| b * (0.5 * FS) as usize).collect();
    // Fixture 2: isolated clicks.
    let mut clicks = vec![0.0f32; 6 * FS as usize];
    let click_at: Vec<usize> = (0..10).map(|q| 5000 + q * 26000).collect();
    for &c in &click_at {
        for m in 0..48 {
            clicks[c + m] = 0.5 * (1.0 - m as f32 / 48.0) * if m % 2 == 0 { 1.0 } else { -1.0 };
        }
    }
    println!("MUT-04 attack correlation dry vs aligned wet, first 8 ms after each onset (patch: Phase 1, Diffusion 0.8 / 10 bins):");
    for (name, sig, on) in [("drums", &drums, &onsets), ("clicks", &clicks, &click_at)] {
        let input = padded(sig, N);
        let run = |protect: f64| {
            let mut e = engine(FS, 1, &destructive().with(P::TransientProtect, protect));
            let out = run_mono(&mut e, &input, 256);
            let m = e.take_meter();
            (out[N..].to_vec(), m.transient)
        };
        let (off, t_off) = run(0.0);
        let (half, _) = run(0.5);
        let (full, t_full) = run(1.0);
        let dry = &input[..input.len() - N];
        let (c0, c1, c2) = (attack_correlation(dry, &off, on), attack_correlation(dry, &half, on), attack_correlation(dry, &full, on));
        println!("  {name:>6}: Protect 0 -> {c0:.3}, 0.5 -> {c1:.3}, 1 -> {c2:.3}");
        assert!(c2 > c0 + 0.3, "{name}: Protect must restore attacks: {c0:.3} -> {c2:.3}");
        assert!(c1 > c0 + 0.1 && c2 > c1, "{name}: more Protect, more attack: {c0:.3} {c1:.3} {c2:.3}");
        assert!(c2 > 0.8, "{name}: at full Protect the attack is essentially the original: {c2:.3}");
        assert_eq!(t_off, 0.0, "Protect 0 must report no blend");
        assert!(t_full > 0.9, "the meter shows the blend that happened: {t_full}");
    }
    // Steady tone: after the onset has passed, Protect changes nothing.
    let tone = sine(3 * FS as usize, 880.0, FS, 0.3, 0.0);
    let run = |protect: f64| {
        let mut e = engine(FS, 1, &destructive().with(P::TransientProtect, protect));
        let out = run_mono(&mut e, &tone, 256);
        (out, e.last_protect())
    };
    let (off, _) = run(0.0);
    let (full, t_end) = run(1.0);
    let steady = FS as usize..3 * FS as usize;
    let diff = rms_diff(&off[steady.clone()], &full[steady.clone()]);
    println!(
        "  steady 880 Hz tone: rms difference Protect 0 vs 1 after 1 s = {:.1} dB re tone; blend at the end {t_end:.2e}",
        db(diff / 0.3)
    );
    assert!(diff < 1e-4 * 0.3, "Protect must not touch a steady tone: {diff}");
    assert_eq!(t_end, 0.0);
    // ...and it does act on the onset of that tone.
    assert!(rms_diff(&off[N..N + 2048], &full[N..N + 2048]) > 1e-3);
}

#[test]
fn the_detector_is_linked_and_zero_protect_leaks_nothing() {
    // A hit on the left only; a steady tone on the right. With Protect on,
    // the right channel is blended towards its own original during the
    // left's attack, by the same amount.
    // (The tone's own onset at sample 0 triggers too; the hit comes 60
    // frames later, when that has decayed.)
    let n = 80 * H;
    let mut left = vec![0.0f32; n];
    for (m, v) in lcg_noise(3, 600, 0.5).iter().enumerate() {
        left[60 * H + 100 + m] = *v;
    }
    let right = sine(n, 1200.0, FS, 0.2, 0.0);
    let patch = destructive().with(P::TransientProtect, 1.0);
    let mut e = engine(FS, 2, &patch);
    let (mut l, mut r) = (left.clone(), right.clone());
    let mut hit_blend: f64 = 0.0;
    for j in 0..80 {
        let range = j * H..(j + 1) * H;
        e.process(AudioBlock::StereoInPlace { left: &mut l[range.clone()], right: &mut r[range] }, &[]);
        if (60..=62).contains(&j) {
            hit_blend = hit_blend.max(e.last_protect());
            if e.last_protect() > 0.99 {
                // Fully protected frame: the right channel's wet frame is its input frame.
                let (c, z) = (e.input_spectrum(1), e.output_spectrum(1));
                let err = (0..mut_core::BINS).fold(0.0f64, |m, k| m.max((z[k] - c[k]).norm()));
                assert!(err < 1e-12, "linked protection must act on the right channel too: {err}");
            }
        }
        if j == 55 {
            assert!(e.last_protect() < 1e-3, "the steady right-hand tone alone does not trigger: {}", e.last_protect());
        }
    }
    assert!(hit_blend > 0.99, "the left-hand hit must trigger the linked detector: {hit_blend}");
    // Protect = 0: the detector runs but nothing of the original gets in.
    let mut a = engine(FS, 2, &destructive());
    let (la, ra) = run_stereo(&mut a, &left, &right, 256);
    // The right channel then does not depend on the left at all.
    let mut b = engine(FS, 2, &destructive());
    let (_, rb) = run_stereo(&mut b, &vec![0.0f32; n], &right, 256);
    assert_eq!(ra, rb, "with Protect at 0 the other channel's transients must not leak in");
    assert!(la.iter().any(|v| *v != 0.0));
}
