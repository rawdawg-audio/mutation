//! MUT-02: frequency remapping and phase continuity on the production
//! engine. Steady tones must come out where the analytic map says (within
//! `max(1 Hz, 0.2 bin)`), replicas at their ratios, nothing folded back from
//! beyond the band, identical channels identical, and a mode change must
//! fade. Sidebands and amplitude loss are measured and printed: the remap is
//! an experimental spectral effect, not a high-fidelity frequency shifter.

mod common;

use common::*;
use mut_core::analysis::{band_rms, db, dominant_tone, peak, rms, sine, spectrum};
use mut_core::engine::AudioBlock;
use mut_core::params::{ParamId as P, Patch};
use mut_core::spectral::replicate::Placement;
use mut_core::spectral::warp::{warp_hz, WarpMode};
use mut_core::spectral::{half_spectrum_norm, BINS};

const AMP: f64 = 0.25;

fn tolerance_hz(fs: f64) -> f64 {
    (0.2 * fs / N as f64).max(1.0)
}

/// Runs a steady sine and returns the settled part of the output.
fn settled(patch: &Patch, fs: f64, f_in: f64, placement: Placement) -> Vec<f32> {
    let n = (1.0 * fs) as usize;
    let x = sine(n, f_in, fs, AMP, 0.3);
    let mut e = engine(fs, 1, patch);
    e.set_lobe_placement(placement);
    let y = run_mono(&mut e, &x, 256);
    let m = e.take_meter();
    assert_eq!((m.dsp_faults, m.invalid_samples), (0, 0));
    y[n / 3..n / 3 + 16384].to_vec()
}

/// Frequency and relative amplitude of the component near `f_expected`,
/// and the strongest component outside 4 analysis bins of every expected
/// frequency, relative to that component.
fn component(seg: &[f32], fs: f64, f_expected: f64, expected: &[f64]) -> (f64, f64, f64) {
    let span = 6.0 * fs / N as f64;
    let (f, a) = dominant_tone(seg, fs, (f_expected - span).max(10.0), f_expected + span);
    let (bin_hz, mags) = spectrum(seg, fs);
    let guard = 4.0 * fs / N as f64;
    let mut spur: f64 = 0.0;
    for (k, m) in mags.iter().enumerate() {
        let fk = k as f64 * bin_hz;
        if expected.iter().all(|e| (fk - e).abs() > guard) {
            spur = spur.max(*m);
        }
    }
    (f, a / AMP, spur / a.max(1e-12))
}

fn warp_patch(mode: f64, shape: f64, pivot: f64) -> Patch {
    Patch::default()
        .with(P::WarpMode, mode)
        .with(P::WarpMix, 1.0)
        .with(P::WarpShape, shape)
        .with(P::PivotHz, pivot)
        .with(P::TransientProtect, 0.0)
}

#[test]
fn steady_tones_land_where_the_maps_say() {
    println!("MUT-02 steady-tone mapping (error Hz / amplitude re input / worst spur dB re component):");
    for fs in [44100.0, 48000.0, 96000.0] {
        let bin = fs / N as f64;
        let tol = tolerance_hz(fs);
        // Bin-centred and off-bin fixtures, well inside the band.
        for f_in in [43.0 * bin, 1009.3, 43.5 * bin, 2500.7, 437.0, 5003.1] {
            // Translate by +750 Hz.
            let p = warp_patch(1.0, 0.375, 1000.0);
            let want = warp_hz(WarpMode::Translate, 0.375, 1000.0, f_in);
            assert!((want - (f_in + 750.0)).abs() < 1e-9);
            let seg = settled(&p, fs, f_in, Placement::Instantaneous);
            let (f, a, s) = component(&seg, fs, want, &[want]);
            assert!((f - want).abs() <= tol, "{fs} Hz translate {f_in}: {f} vs {want}");
            assert!(a > 0.8 && a < 1.05, "translate amplitude {a}");
            let line = format!("translate {:+.3}/{:.3}/{:.1}", f - want, a, db(s));

            // Mirror around 3 kHz.
            let p = warp_patch(2.0, 0.6, 3000.0);
            let want = 6000.0 - f_in;
            let seg = settled(&p, fs, f_in, Placement::Instantaneous);
            let (f, a, s) = component(&seg, fs, want, &[want]);
            assert!((f - want).abs() <= tol, "{fs} Hz mirror {f_in}: {f} vs {want}");
            assert!(a > 0.8 && a < 1.05, "mirror amplitude {a}");
            let line = format!("{line} | mirror {:+.3}/{:.3}/{:.1}", f - want, a, db(s));

            // Bend with exponent 2^(2 * 0.25) around 1 kHz.
            let p = warp_patch(0.0, 0.25, 1000.0);
            let want = 1000.0 * (f_in / 1000.0f64).powf(2f64.powf(0.5));
            assert!((warp_hz(WarpMode::Bend, 0.25, 1000.0, f_in) - want).abs() < 1e-9);
            let seg = settled(&p, fs, f_in, Placement::Instantaneous);
            let (f, a, s) = component(&seg, fs, want, &[want]);
            assert!((f - want).abs() <= tol, "{fs} Hz bend {f_in}: {f} vs {want}");
            assert!(a > 0.7 && a < 1.05, "bend amplitude {a}");
            println!("  {fs:>6} Hz, {f_in:8.2} Hz: {line} | bend {:+.3}/{:.3}/{:.1}", f - want, a, db(s));
        }
    }
}

#[test]
fn replication_makes_three_components_at_the_interval() {
    println!("MUT-02 replication (R = 0.8): error Hz and amplitude re input of main / up / down:");
    for fs in [44100.0, 48000.0, 96000.0] {
        let tol = tolerance_hz(fs);
        for (interval, f_in) in [(12.0, 1009.3), (12.0, 43.0 * fs / N as f64), (7.0, 2500.7), (19.0, 880.0), (1.0, 3000.0)] {
            let r = 0.8;
            let ratio = 2f64.powf(interval / 12.0);
            let p = Patch::default().with(P::Replication, r).with(P::IntervalSt, interval).with(P::TransientProtect, 0.0);
            let seg = settled(&p, fs, f_in, Placement::Instantaneous);
            let expected = [f_in, f_in * ratio, f_in / ratio];
            let (f0, a0, spur) = component(&seg, fs, f_in, &expected);
            let (f1, a1, _) = component(&seg, fs, f_in * ratio, &expected);
            let (f2, a2, _) = component(&seg, fs, f_in / ratio, &expected);
            if interval > 2.0 {
                assert!(
                    (f0 - f_in).abs() <= tol && (f1 - f_in * ratio).abs() <= tol && (f2 - f_in / ratio).abs() <= tol,
                    "{fs} {f_in}: {f0} {f1} {f2}"
                );
                // Main is the untouched spectrum times (1 - R); the copies
                // carry at most R / 2 each (interpolation can only lose).
                assert!((a0 - (1.0 - r)).abs() < 0.02, "main {a0}");
                assert!(a1 <= r / 2.0 * 1.03 && a1 >= r / 2.0 * 0.6, "up {a1}");
                assert!(a2 <= r / 2.0 * 1.03 && a2 >= r / 2.0 * 0.6, "down {a2}");
                assert!(spur < 0.05, "a fourth component at {:.1} dB", db(spur));
            }
            println!(
                "  {fs:>6} Hz, {f_in:8.2} Hz, {interval:>4} st: main {:+.3}/{a0:.3}  up {:+.3}/{a1:.3}  down {:+.3}/{a2:.3}  other {:.1} dB",
                f0 - f_in,
                f1 - f_in * ratio,
                f2 - f_in / ratio,
                db(spur)
            );
        }
    }
}

#[test]
fn zero_replication_adds_no_branches_and_warp_stays_exact_at_zero_shape() {
    let fs = 48000.0;
    let x = lcg_noise(4, 20000, 0.4);
    let mut neutral = engine(fs, 1, &Patch::default());
    let want = run_mono(&mut neutral, &x, 256);
    // Warp fully on but Shape = 0 in Bend and Translate: the direct spectrum.
    for mode in [0.0, 1.0] {
        let p = Patch::default().with(P::WarpMode, mode).with(P::WarpMix, 1.0).with(P::PivotHz, 300.0).with(P::IntervalSt, 5.0);
        assert!(p.is_spectrally_neutral());
        let mut e = engine(fs, 1, &p);
        assert_eq!(run_mono(&mut e, &x, 256), want, "mode {mode}");
    }
    // Mirror is never the identity, even at Shape = 0.
    let mut e = engine(fs, 1, &Patch::default().with(P::WarpMode, 2.0).with(P::WarpMix, 1.0));
    assert_ne!(run_mono(&mut e, &x, 256), want);
}

#[test]
fn content_mapped_out_of_the_band_disappears_instead_of_folding() {
    let fs = 48000.0;
    // Up past Nyquist: 22.5 kHz + 2 kHz = 24.5 kHz. A fold would land on 23.5 kHz.
    let seg = settled(&warp_patch(1.0, 1.0, 1000.0), fs, 22500.0, Placement::Instantaneous);
    assert!(rms(&seg) < 1e-4 * AMP, "energy survived a shift out of the band: {}", rms(&seg));
    // Down past DC: 500 Hz - 2 kHz = -1.5 kHz. A fold would land on 1.5 kHz.
    let seg = settled(&warp_patch(1.0, -1.0, 1000.0), fs, 500.0, Placement::Instantaneous);
    assert!(rms(&seg) < 1e-4 * AMP, "energy survived a shift below DC: {}", rms(&seg));
    // Mirror below DC: 2 * 200 - 3000 < 0.
    let seg = settled(&warp_patch(2.0, 0.0, 200.0), fs, 3000.0, Placement::Instantaneous);
    assert!(rms(&seg) < 1e-4 * AMP);
    // Octave-up replica of 15 kHz would be 30 kHz (fold: 18 kHz): dropped,
    // while the main branch and the lower replica stay.
    let p = Patch::default().with(P::Replication, 0.8).with(P::IntervalSt, 12.0).with(P::TransientProtect, 0.0);
    let seg = settled(&p, fs, 15000.0, Placement::Instantaneous);
    assert!(band_rms(&seg, fs, 17000.0, 19000.0) < 1e-4 * AMP, "folded replica");
    assert!(band_rms(&seg, fs, 14800.0, 15200.0) > 0.1 * AMP);
    assert!(band_rms(&seg, fs, 7300.0, 7700.0) > 0.1 * AMP);
    // No automatic gain boost for the lost replica: main stays (1 - R).
    let (_, a0, _) = component(&seg, fs, 15000.0, &[15000.0, 7500.0]);
    assert!((a0 - 0.2).abs() < 0.02, "main branch {a0}");
    // Bend far out of the band.
    let seg = settled(&warp_patch(0.0, 1.0, 1000.0), fs, 5003.1, Placement::Instantaneous);
    assert!(rms(&seg) < 1e-4 * AMP);
}

#[test]
fn broad_noise_stays_finite_and_never_grows_the_frame_norm() {
    let fs = 48000.0;
    let x = lcg_noise(21, 60 * H, 0.5);
    let mut worst_ratio: f64 = 0.0;
    for (mode, shape) in [(0.0, 0.6), (0.0, -0.8), (1.0, 0.13), (1.0, -0.4), (2.0, 0.0)] {
        let p = warp_patch(mode, shape, 1700.0).with(P::WarpMix, 0.9).with(P::Replication, 0.8).with(P::IntervalSt, 7.3);
        let mut e = engine(fs, 1, &p);
        let mut buf = x.clone();
        for chunk in buf.chunks_mut(H) {
            e.process(AudioBlock::MonoInPlace(chunk), &[]);
            let b_in = half_spectrum_norm(e.input_spectrum(0));
            let b_out = half_spectrum_norm(e.output_spectrum(0));
            assert!(b_out <= b_in * (1.0 + 1e-12) + 1e-15, "mode {mode} shape {shape}: B grew from {b_in} to {b_out}");
            worst_ratio = worst_ratio.max(b_out / b_in.max(1e-30));
            // Endpoints stay real.
            assert_eq!(e.output_spectrum(0)[0].im, 0.0);
            assert_eq!(e.output_spectrum(0)[BINS - 1].im, 0.0);
        }
        assert!(buf.iter().all(|v| v.is_finite() && v.abs() <= 0.99));
        assert_eq!(e.take_meter().dsp_faults, 0);
    }
    println!("MUT-02 broad noise: largest B(out) / B(in) over all frames = {worst_ratio:.4}");
}

#[test]
fn mono_equals_stereo_left_and_identical_channels_stay_identical() {
    let fs = 48000.0;
    let a = lcg_noise(31, 30000, 0.4);
    let b = lcg_noise(32, 30000, 0.4);
    let p = warp_patch(0.0, 0.4, 900.0).with(P::Replication, 0.5).with(P::IntervalSt, 9.0).with(P::TransientProtect, 0.5);
    let mut st = engine(fs, 2, &p);
    let (l, r) = run_stereo(&mut st, &a, &a, 300);
    assert_eq!(l, r, "identical inputs must give identical channels");
    // With different right input, the left channel of a stereo engine still
    // matches a mono engine when the linked detector is out of the picture.
    let q = p.with(P::TransientProtect, 0.0);
    let mut st = engine(fs, 2, &q);
    let (l2, _) = run_stereo(&mut st, &a, &b, 300);
    let mut mono = engine(fs, 1, &q);
    assert_eq!(run_mono(&mut mono, &a, 300), l2, "per-channel remap must not look at the other channel");
}

#[test]
fn below_the_peak_floor_only_the_identity_branch_plays() {
    let fs = 48000.0;
    // -160 dBFS sine: coefficients are below the peak floor.
    let x = sine(20000, 1009.3, fs, 1e-8, 0.0);
    let half = warp_patch(1.0, 0.375, 1000.0).with(P::WarpMix, 0.5);
    let mut e = engine(fs, 1, &half);
    let y = run_mono(&mut e, &x, 256);
    let mut dry = engine(fs, 1, &Patch::default().with(P::WetGainDb, 20.0 * 0.5f64.log10()));
    let want = run_mono(&mut dry, &x, 256);
    let err = y.iter().zip(&want).fold(0.0f64, |m, (a, b)| m.max((*a as f64 - *b as f64).abs()));
    assert!(err < 1e-13, "sub-floor input: {err}");
    // Silence: nothing is invented.
    let mut e = engine(fs, 1, &warp_patch(2.0, 0.0, 1000.0).with(P::Replication, 0.8));
    let y = run_mono(&mut e, &vec![0.0f32; 20000], 256);
    assert!(y.iter().all(|v| v.to_bits() == 0));
}

#[test]
fn a_mode_change_fades_out_switches_and_fades_in() {
    let fs = 48000.0;
    let x = sine(64 * H, 1500.0, fs, AMP, 0.0);
    let p = warp_patch(1.0, 0.375, 1000.0); // Translate, fully warped: the direct route is silent
    let mut e = engine(fs, 1, &p);
    let mut buf = x.clone();
    let mut norms = Vec::new();
    for (j, chunk) in buf.chunks_mut(H).enumerate() {
        if j == 20 {
            e.set_param(P::WarpMode, 2.0); // to Mirror
            e.set_param(P::PivotHz, 3000.0);
        }
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        norms.push(half_spectrum_norm(e.output_spectrum(0)));
    }
    let full = norms[15];
    assert!(full > 0.01);
    // Frame 20 is at half, 21 is the silent switch, 22 is at half, 23 is full.
    // (Warp is at 1, so the direct route carries nothing and the frame norm
    // is the warped contribution alone.)
    assert!((norms[19] / full - 1.0).abs() < 0.03);
    assert!((norms[20] / full - 0.5).abs() < 0.03, "first fade frame {}", norms[20] / full);
    assert!(norms[21] / full < 1e-9, "the switch frame must be silent, got {}", norms[21] / full);
    assert!((norms[22] / full - 0.5).abs() < 0.2, "first fade-in frame {}", norms[22] / full);
    assert!(norms[23] / full > 0.7);
    // After the switch the tone is where Mirror puts it (pivot has glided).
    let seg = &buf[40 * H..40 * H + 8192];
    let (f, a) = dominant_tone(seg, fs, 4000.0, 5000.0);
    assert!((f - 4500.0).abs() <= tolerance_hz(fs), "after the switch: {f}");
    assert!(a > 0.7 * AMP);
    assert!(peak(&buf) <= 0.99);
}

#[test]
fn rapid_toggles_follow_the_latest_request_without_faults() {
    let fs = 48000.0;
    let x = sine(80 * H, 1500.0, fs, AMP, 0.0);
    let mut e = engine(fs, 1, &warp_patch(1.0, 0.375, 3000.0));
    let mut buf = x.clone();
    let mut norms = Vec::new();
    for (j, chunk) in buf.chunks_mut(H).enumerate() {
        if (10..40).contains(&j) {
            // A different mode every frame.
            e.set_param(P::WarpMode, (j % 3) as f64);
        }
        if j == 40 {
            e.set_param(P::WarpMode, 2.0);
        }
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        norms.push(half_spectrum_norm(e.output_spectrum(0)));
    }
    let full = norms[8];
    // While the request keeps changing the warped route never gets past half.
    for j in 12..40 {
        assert!(norms[j] <= 0.5 * full * 1.2 + 1e-12, "frame {j}: {}", norms[j] / full);
    }
    assert!(buf.iter().all(|v| v.is_finite()));
    assert_eq!(e.take_meter().dsp_faults, 0);
    // The last request (Mirror around 3 kHz) wins.
    let seg = &buf[60 * H..60 * H + 8192];
    let (f, a) = dominant_tone(seg, fs, 4000.0, 5000.0);
    assert!((f - 4500.0).abs() <= tolerance_hz(fs), "{f}");
    assert!(a > 0.7 * AMP);
    // The same sequence again gives the same bits.
    let mut e2 = engine(fs, 1, &warp_patch(1.0, 0.375, 3000.0));
    let mut buf2 = x.clone();
    for (j, chunk) in buf2.chunks_mut(H).enumerate() {
        if (10..40).contains(&j) {
            e2.set_param(P::WarpMode, (j % 3) as f64);
        }
        if j == 40 {
            e2.set_param(P::WarpMode, 2.0);
        }
        e2.process(AudioBlock::MonoInPlace(chunk), &[]);
    }
    assert_eq!(buf, buf2);
}

#[test]
fn lobe_placement_evidence_for_adr_0003() {
    // TDD 3.2 places a moved lobe by mapping the peak *bin*. For a map with
    // slope s, a tone that sits d bins off its peak bin then lands (s - 1) d
    // bins away from the frequency its phase advances at, and the two
    // disagree inside every frame. Centring the lobe on the mapped
    // instantaneous frequency removes the disagreement. Both rules give the
    // same frequency; they differ in how much of the tone survives.
    let fs = 48000.0;
    println!("MUT-02 lobe placement, Bend exponent 2 around 1 kHz (amplitude re input):");
    let p = warp_patch(0.0, 0.5, 1000.0);
    let mut worst_literal: f64 = 1.0;
    let mut worst_inst: f64 = 1.0;
    for f_in in [1009.3, 1500.0, 2011.7, 2500.7, 3002.9] {
        let want = 1000.0 * (f_in / 1000.0f64).powi(2);
        let slope = 2.0 * f_in / 1000.0;
        let (fa, aa, _) = component(&settled(&p, fs, f_in, Placement::PeakBin), fs, want, &[want]);
        let (fb, ab, _) = component(&settled(&p, fs, f_in, Placement::Instantaneous), fs, want, &[want]);
        assert!((fa - want).abs() <= tolerance_hz(fs) && (fb - want).abs() <= tolerance_hz(fs), "both rules keep the frequency");
        println!("  {f_in:7.1} Hz -> {want:7.1} Hz (slope {slope:.1}): peak-bin rule {aa:.3}, instantaneous rule {ab:.3}");
        worst_literal = worst_literal.min(aa);
        worst_inst = worst_inst.min(ab);
    }
    println!(
        "  worst case: peak-bin rule {worst_literal:.3} ({:.1} dB), instantaneous rule {worst_inst:.3} ({:.1} dB)",
        db(worst_literal),
        db(worst_inst)
    );
    assert!(worst_inst > 0.8, "instantaneous placement keeps the tone: {worst_inst}");
    assert!(worst_inst > worst_literal + 0.2, "the measured advantage that ADR 0003 records no longer holds");
}

#[test]
fn during_a_mode_change_the_unwarped_part_keeps_playing() {
    // Warp at 0.5: half of the spectrum is the direct route. A mode change
    // must not touch that half while the warped half fades.
    let fs = 48000.0;
    let x = sine(40 * H, 1500.0, fs, AMP, 0.0);
    let p = warp_patch(1.0, 0.375, 3000.0).with(P::WarpMix, 0.5);
    let mut e = engine(fs, 1, &p);
    let mut buf = x.clone();
    for (j, chunk) in buf.chunks_mut(H).enumerate() {
        if j == 20 {
            e.set_param(P::WarpMode, 2.0);
        }
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        if j == 21 {
            // The silent switch frame: exactly half of the input spectrum.
            let (c, z) = (e.input_spectrum(0), e.output_spectrum(0));
            for k in 0..BINS {
                assert!((z[k] - c[k] * 0.5).norm() < 1e-15, "bin {k}");
            }
        }
    }
    // The direct half of the 1.5 kHz tone is there throughout.
    for start in [16 * H, 22 * H, 30 * H] {
        let (f, a) = dominant_tone(&buf[start..start + 4096], fs, 1400.0, 1600.0);
        assert!((f - 1500.0).abs() < 2.0 && (a / AMP - 0.5).abs() < 0.03, "at {start}: {f} Hz, {a}");
    }
}
