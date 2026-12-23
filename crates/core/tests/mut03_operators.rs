//! MUT-03: Diffusion, Erosion, Phase Mutation and the Feedback recurrence
//! on the production engine, each against the literal formula written in
//! `tests/common`, then stacked; the half-spectrum norm bound as a property
//! of every frame under random controls; the finite tail; no sound out of
//! silence.

mod common;

use common::*;
use mut_core::analysis::{band_rms, peak, rms, sine, Rng};
use mut_core::engine::AudioBlock;
use mut_core::params::{ParamId as P, Patch};
use mut_core::spectral::{half_spectrum_norm, BINS};
use mut_core::{TimedEvent, TAIL_FRAMES};

const FS: f64 = 48000.0;
/// Engine output is `f32`: values up to 0.5 are quantized to 3e-8.
const TIME_TOL: f64 = 2e-7;

fn to_f64(x: &[f32]) -> Vec<f64> {
    x.iter().map(|v| *v as f64).collect()
}

#[test]
fn diffusion_matches_the_literal_scatter_and_spreads_an_isolated_tone() {
    let input = padded(&lcg_noise(41, 9 * H, 0.4), N + H);
    for (amount, radius) in [(1.0, 1.0), (0.6, 4.0), (0.35, 7.5), (1.0, 12.0)] {
        let p = Patch::default().with(P::Diffusion, amount).with(P::RadiusBins, radius).with(P::TransientProtect, 0.0);
        let mut e = engine(FS, 1, &p);
        let out = run_mono(&mut e, &input, 200);
        let model = reference_wola(&to_f64(&input), N, input.len(), |j, c| *c = diffusion_ref(c, amount, radius, j));
        let err = max_err(&out, &model);
        assert!(err < TIME_TOL, "D={amount} B={radius}: {err}");
    }
    // An isolated bin-centred tone: energy appears in the neighbouring bands.
    let bin = FS / N as f64;
    let f0 = 128.0 * bin;
    let x = sine(40 * H, f0, FS, 0.25, 0.0);
    let band = |y: &[f32]| band_rms(&y[20 * H..36 * H], FS, f0 + 2.5 * bin, f0 + 7.5 * bin);
    let mut dry = engine(FS, 1, &Patch::default());
    let before = band(&run_mono(&mut dry, &x, 256));
    let mut wet = engine(FS, 1, &Patch::default().with(P::Diffusion, 1.0).with(P::RadiusBins, 8.0).with(P::TransientProtect, 0.0));
    let y = run_mono(&mut wet, &x, 256);
    let after = band(&y);
    println!(
        "MUT-03 diffusion: neighbouring band (+2.5..+7.5 bins) {:.1} dB -> {:.1} dB re tone",
        20.0 * (before / 0.25).log10(),
        20.0 * (after / 0.25).log10()
    );
    assert!(after > 100.0 * before && after > 0.01 * 0.25, "diffusion must move energy into the neighbours: {before} -> {after}");
    // Zero amount: the neutral output bit for bit, whatever the radius.
    let mut a = engine(FS, 1, &Patch::default().with(P::RadiusBins, 11.0));
    let mut b = engine(FS, 1, &Patch::default());
    assert_eq!(run_mono(&mut a, &input, 200), run_mono(&mut b, &input, 200));
}

#[test]
fn erosion_follows_the_seeded_mask_and_evolves_with_the_clock() {
    let input = padded(&lcg_noise(43, 12 * H, 0.4), N + H);
    for (erosion, density, evo, seed) in [(1.0, 0.5, 0.2, 2026u32), (0.7, 0.2, 3.0, 7), (1.0, 0.9, 0.05, 65535)] {
        let p = Patch::default()
            .with(P::Erosion, erosion)
            .with(P::Density, density)
            .with(P::EvolutionHz, evo)
            .with(P::Seed, seed as f64)
            .with(P::TransientProtect, 0.0);
        let mut e = engine(FS, 1, &p);
        let out = run_mono(&mut e, &input, 300);
        let model = reference_wola(&to_f64(&input), N, input.len(), |j, c| {
            let tau = tau_at_frame(j, evo, FS);
            for (k, v) in c.iter_mut().enumerate() {
                let g = erosion_gain_ref(erosion, density, mask_value(seed, tau, k));
                assert!((0.0..=1.0).contains(&g));
                *v = v.scale(g);
            }
        });
        let err = max_err(&out, &model);
        assert!(err < TIME_TOL, "E={erosion} Q={density} V={evo} seed={seed}: {err}");
    }
    // The mask moves: one evolution period later it is the same again, half a
    // period later it is not.
    let m0: Vec<f64> = (0..BINS).map(|k| mask_value(5, 0.10, k)).collect();
    let m_half: Vec<f64> = (0..BINS).map(|k| mask_value(5, 0.60, k)).collect();
    let moved = m0.iter().zip(&m_half).filter(|(a, b)| (**a - **b).abs() > 0.2).count();
    assert!(moved > BINS / 3, "half a period must move most of the mask ({moved} bins)");
    assert!(m0.iter().all(|v| (0.0..=1.0).contains(v)));
    // Same seed, same bits; another seed, another result; Erosion 0 hides the mask.
    let run = |seed: f64, erosion: f64| {
        let p = Patch::default().with(P::Erosion, erosion).with(P::Seed, seed).with(P::TransientProtect, 0.0);
        let mut e = engine(FS, 1, &p);
        run_mono(&mut e, &input, 300)
    };
    assert_eq!(run(11.0, 1.0), run(11.0, 1.0));
    assert_ne!(run(11.0, 1.0), run(12.0, 1.0));
    assert_eq!(run(11.0, 0.0), run(12.0, 0.0), "the mask must not leak at Erosion 0");
    let mut neutral = engine(FS, 1, &Patch::default());
    assert_eq!(run(11.0, 0.0), run_mono(&mut neutral, &input, 300));
    // Full erosion opens real holes: wet energy drops clearly below dry.
    let wet = run(11.0, 1.0);
    let dry = run(11.0, 0.0);
    let (rw, rd) = (rms(&wet[N..]), rms(&dry[N..]));
    println!("MUT-03 erosion: E = 1, density 0.5 keeps {:.1} dB of noise", 20.0 * (rw / rd).log10());
    assert!(rw < 0.9 * rd && rw > 0.2 * rd);
}

#[test]
fn phase_mutation_rotates_without_changing_any_magnitude() {
    let input = padded(&lcg_noise(47, 10 * H, 0.4), N + H);
    for (amount, evo, seed) in [(1.0, 0.2, 2026u32), (0.4, 2.0, 99)] {
        let p = Patch::default().with(P::Phase, amount).with(P::EvolutionHz, evo).with(P::Seed, seed as f64).with(P::TransientProtect, 0.0);
        let mut e = engine(FS, 1, &p);
        // Frame by frame: every output magnitude equals the input magnitude.
        let mut buf = input.clone();
        for (j, chunk) in buf.chunks_mut(H).enumerate() {
            if chunk.len() < H {
                break;
            }
            e.process(AudioBlock::MonoInPlace(chunk), &[]);
            let (c, z) = (e.input_spectrum(0), e.output_spectrum(0));
            let tau = tau_at_frame(j, evo, FS);
            for k in 0..BINS {
                assert!((z[k].norm() - c[k].norm()).abs() < 1e-15, "frame {j} bin {k}: magnitude changed");
                if k > 0 && k < BINS - 1 && c[k].norm() > 1e-6 {
                    let want = PI_F * amount * twist_value(seed, tau, k);
                    let got = (z[k] * c[k].conj()).arg();
                    let d = (got - want + PI_F).rem_euclid(2.0 * PI_F) - PI_F;
                    assert!(d.abs() < 1e-9, "frame {j} bin {k}: rotation {got} vs {want}");
                }
            }
            // DC and Nyquist are not rotated.
            assert_eq!(z[0], c[0]);
            assert_eq!(z[BINS - 1], c[BINS - 1]);
        }
        let mut e2 = engine(FS, 1, &p);
        let out = run_mono(&mut e2, &input, 300);
        let model = reference_wola(&to_f64(&input), N, input.len(), |j, c| {
            let tau = tau_at_frame(j, evo, FS);
            for k in 1..K - 1 {
                c[k] = c[k].mul(Cx::polar(1.0, PI_F * amount * twist_value(seed, tau, k)));
            }
        });
        assert!(max_err(&out, &model) < TIME_TOL, "A={amount}: {}", max_err(&out, &model));
    }
    // Amount 0 is the identity; identical channels stay identical.
    let p = Patch::default().with(P::Phase, 1.0).with(P::Erosion, 1.0).with(P::TransientProtect, 0.0);
    let mut st = engine(FS, 2, &p);
    let (l, r) = run_stereo(&mut st, &input, &input, 256);
    assert_eq!(l, r, "the pattern is shared by both channels");
}

const PI_F: f64 = std::f64::consts::PI;

#[test]
fn feedback_matches_the_recurrence_and_its_closed_form() {
    let input = padded(&lcg_noise(53, 6 * H, 0.4), 40 * H);
    for (g, drift) in [(0.9, 0.0), (0.96, 1.5), (0.5, -3.25), (0.8, 8.0), (0.3, -8.0), (0.7, 0.5)] {
        let p = Patch::default().with(P::Feedback, g).with(P::DriftBins, drift).with(P::TransientProtect, 0.0);
        let mut e = engine(FS, 1, &p);
        let out = run_mono(&mut e, &input, 256);
        let mut memory = vec![Cx::ZERO; K];
        let model = reference_wola(&to_f64(&input), N, input.len(), |_, c| {
            let y = feedback_ref(c, &memory, g, drift);
            memory = y.clone();
            *c = y;
        });
        let err = max_err(&out, &model);
        assert!(err < TIME_TOL, "G={g} J={drift}: {err}");
    }
    // Closed form for one steady bin and zero drift: with constant M,
    // y_j = (1 - g) M sum_(q = 0..j) (g i^k)^q, bounded by |M|.
    let k0 = 200usize;
    let x = sine(60 * H, k0 as f64 * FS / N as f64, FS, 0.25, 0.0);
    let g = 0.9;
    let mut e = engine(FS, 1, &Patch::default().with(P::Feedback, g).with(P::TransientProtect, 0.0));
    let mut buf = x.clone();
    let mut model = Cx::ZERO;
    for (j, chunk) in buf.chunks_mut(H).enumerate() {
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        let m = e.input_spectrum(0)[k0];
        let m = Cx::new(m.re, m.im);
        model = m.scale(1.0 - g).add(model.mul(i_pow(k0 as i64)).scale(g));
        let y = e.output_spectrum(0)[k0];
        assert!((Cx::new(y.re, y.im).sub(model)).abs() < 1e-12, "frame {j}");
        if j > 8 {
            assert!(Cx::new(y.re, y.im).abs() <= m.abs() * (1.0 + 1e-9), "the recurrence cannot exceed its input");
        }
    }
}

#[test]
fn zero_feedback_leaves_nothing_behind() {
    let burst = lcg_noise(59, 3 * H, 0.4);
    let input = padded(&burst, 12 * H);
    let p = Patch::default().with(P::DriftBins, 4.0).with(P::TransientProtect, 0.0); // drift set, G = 0
    let mut e = engine(FS, 1, &p);
    let mut neutral = engine(FS, 1, &Patch::default());
    assert_eq!(run_mono(&mut e, &input, 256), run_mono(&mut neutral, &input, 256), "G = 0 is the current frame exactly");
    assert!(e.is_quiet(), "no latent sustain");
    // The memory follows the output: raising G later does not replay old audio.
    let mut e = engine(FS, 1, &p);
    let _ = run_mono(&mut e, &input, 256);
    e.set_param(P::Feedback, 0.96);
    let after = run_mono(&mut e, &vec![0.0f32; 20 * H], 256);
    assert!(after.iter().all(|v| v.to_bits() == 0), "feedback switched on over silence must stay silent");
}

/// Draws a random legal patch (every operator possibly active).
fn random_patch(r: &mut Rng) -> Patch {
    let mut p = Patch::default();
    for id in P::ALL {
        let d = id.desc();
        p.set(id, d.to_plain(r.unit()));
    }
    p.with(P::Mix, 1.0).with(P::Bypass, 0.0).with(P::WetGainDb, 0.0)
}

#[test]
fn the_frame_norm_never_exceeds_the_bound_under_random_controls() {
    // B(Y_j) <= (1 - G) B(M_j) + G B(Y_(j-1)) and B(M_j) <= B(C_j) imply
    // B(memory_j) <= max(B(C_j), B(memory_(j-1))) for every frame, and the
    // transient blend (convex) keeps B(Z_j) <= max(B(Y_j), B(C_j)).
    let mut r = Rng::new(0xB0B);
    let mut worst: f64 = 0.0;
    for trial in 0..24 {
        let channels = 1 + trial % 2;
        let mut e = engine(if trial % 3 == 0 { 44100.0 } else { FS }, channels, &random_patch(&mut r));
        let frames = 120;
        let a = lcg_noise(1000 + trial as u64, frames * H, 0.5);
        let b = lcg_noise(2000 + trial as u64, frames * H, 0.5);
        let (mut l, mut rt) = (a.clone(), b.clone());
        let mut prev_memory = vec![0.0f64; channels];
        let mut running_input = vec![0.0f64; channels];
        for j in 0..frames {
            // New random targets every few frames, extremes included.
            if j % 5 == 0 {
                let p = random_patch(&mut r);
                for id in P::ALL {
                    e.set_param(id, p.get(id));
                }
                if j % 15 == 0 {
                    e.set_param(P::Feedback, 0.96);
                    e.set_param(P::DriftBins, if j % 30 == 0 { 8.0 } else { -8.0 });
                }
            }
            // Bursts and gaps.
            let gain = match (j / 12) % 3 {
                0 => 1.0,
                1 => 0.0,
                _ => 0.05,
            };
            for s in 0..H {
                l[j * H + s] *= gain;
                rt[j * H + s] *= gain;
            }
            let range = j * H..(j + 1) * H;
            if channels == 2 {
                e.process(AudioBlock::StereoInPlace { left: &mut l[range.clone()], right: &mut rt[range] }, &[]);
            } else {
                e.process(AudioBlock::MonoInPlace(&mut l[range]), &[]);
            }
            for ch in 0..channels {
                let b_c = half_spectrum_norm(e.input_spectrum(ch));
                let b_mem = half_spectrum_norm(e.feedback_memory(ch));
                let b_z = half_spectrum_norm(e.output_spectrum(ch));
                let bound = b_c.max(prev_memory[ch]);
                assert!(b_mem <= bound * (1.0 + 1e-12) + 1e-15, "trial {trial} frame {j} ch {ch}: B(Y) = {b_mem} > {bound}");
                assert!(b_z <= b_mem.max(b_c) * (1.0 + 1e-12) + 1e-15, "trial {trial} frame {j}: blend grew the norm");
                running_input[ch] = running_input[ch].max(b_c);
                assert!(b_mem <= running_input[ch] * (1.0 + 1e-12) + 1e-15, "the memory exceeds every input frame so far");
                if bound > 0.0 {
                    worst = worst.max(b_mem / bound);
                }
                prev_memory[ch] = b_mem;
                // Endpoints stay real through the whole stack.
                assert_eq!(e.output_spectrum(ch)[0].im, 0.0);
                assert_eq!(e.output_spectrum(ch)[BINS - 1].im, 0.0);
                assert_eq!(e.feedback_memory(ch)[0].im, 0.0);
                assert_eq!(e.feedback_memory(ch)[BINS - 1].im, 0.0);
            }
        }
        assert!(l.iter().chain(&rt).all(|v| v.is_finite() && v.abs() <= 0.99), "trial {trial}: wet output left the ceiling");
        assert_eq!(e.take_meter().dsp_faults, 0);
    }
    println!("MUT-03 norm bound: largest B(Y_j) / max(B(C_j), B(Y_(j-1))) over all frames = {worst:.6}");
}

#[test]
fn each_operator_alone_keeps_its_own_tight_bound() {
    // The randomized test above always has several operators losing norm at
    // once, so a single operator that gained a little would hide behind the
    // others. Here each one acts alone, on noise (incoherent, so a weight
    // above one cannot cancel), and is held to its own inequality.
    let frames = 60;
    let noise = lcg_noise(4242, frames * H, 0.5);
    let neutral = Patch::default().with(P::TransientProtect, 0.0);
    let alone: Vec<(&str, Patch)> = vec![
        ("diffusion, radius 1", neutral.with(P::Diffusion, 1.0).with(P::RadiusBins, 1.0)),
        ("diffusion, radius 12", neutral.with(P::Diffusion, 1.0).with(P::RadiusBins, 12.0)),
        ("diffusion, half", neutral.with(P::Diffusion, 0.5).with(P::RadiusBins, 6.5)),
        ("erosion", neutral.with(P::Erosion, 1.0).with(P::EvolutionHz, 4.0)),
        ("phase", neutral.with(P::Phase, 1.0).with(P::EvolutionHz, 4.0)),
        ("bend", neutral.with(P::WarpMix, 1.0).with(P::WarpShape, 0.2)),
        ("translate", neutral.with(P::WarpMode, 1.0).with(P::WarpMix, 1.0).with(P::WarpShape, 0.05)),
        ("mirror", neutral.with(P::WarpMode, 2.0).with(P::WarpMix, 1.0).with(P::PivotHz, 8000.0)),
        ("replication", neutral.with(P::Replication, 0.8).with(P::IntervalSt, 1.0)),
    ];
    for (name, patch) in &alone {
        let mut e = engine(FS, 1, patch);
        let mut buf = noise.clone();
        for (j, chunk) in buf.chunks_mut(H).enumerate() {
            e.process(AudioBlock::MonoInPlace(chunk), &[]);
            let b_c = half_spectrum_norm(e.input_spectrum(0));
            let b_y = half_spectrum_norm(e.output_spectrum(0));
            assert!(b_y <= b_c * (1.0 + 1e-12), "{name}, frame {j}: B(M) = {b_y} > B(C) = {b_c}");
            if *name == "phase" {
                assert!((b_y - b_c).abs() <= b_c * 1e-12, "phase rotation must keep the norm exactly");
            }
        }
    }
    // Feedback alone: M is C, so the recurrence's own inequality can be
    // checked with nothing in between, for every G and drift.
    for (g, drift) in [(0.96, 0.0), (0.96, 1.0), (0.5, -2.5), (0.9, 8.0), (0.2, 0.0)] {
        let mut e = engine(FS, 1, &neutral.with(P::Feedback, g).with(P::DriftBins, drift));
        let mut buf = noise.clone();
        let mut prev = 0.0f64;
        let mut tightest: f64 = 0.0;
        for (j, chunk) in buf.chunks_mut(H).enumerate() {
            // Bursts and gaps, so the memory is sometimes larger than the input.
            if (j / 7) % 2 == 1 {
                chunk.fill(0.0);
            }
            e.process(AudioBlock::MonoInPlace(chunk), &[]);
            let b_c = half_spectrum_norm(e.input_spectrum(0));
            let b_y = half_spectrum_norm(e.feedback_memory(0));
            let bound = (1.0 - g) * b_c + g * prev;
            assert!(
                b_y <= bound * (1.0 + 1e-12) + 1e-15,
                "G = {g}, J = {drift}, frame {j}: B(Y) = {b_y} > (1 - G) B(C) + G B(Y') = {bound}"
            );
            if bound > 0.0 {
                tightest = tightest.max(b_y / bound);
            }
            prev = b_y;
        }
        if drift == 0.0 {
            // With no drift nothing is lost to interpolation: the bound is nearly met.
            assert!(tightest > 0.6, "G = {g}: the inequality was never close ({tightest}); the test is not tight");
        }
    }
}

#[test]
fn the_tail_is_real_finite_and_within_the_reported_bound() {
    // Maximum feedback, no drift: the longest possible tail.
    let p = Patch::default().with(P::Feedback, 0.96).with(P::TransientProtect, 0.0);
    for channels in [1usize, 2] {
        let mut e = engine(FS, channels, &p);
        let burst = lcg_noise(61, 3000, 0.5);
        let total = 3000 + TAIL_FRAMES as usize + 4 * N;
        let input = padded(&burst, total - 3000);
        let out = if channels == 1 { run_mono(&mut e, &input, 512) } else { run_stereo(&mut e, &input, &input, 512).0 };
        let last_nonzero = out.iter().rposition(|v| v.to_bits() != 0).unwrap();
        let last_input = 2999usize;
        let tail = last_nonzero - last_input;
        println!(
            "MUT-03 tail ({channels} ch): last non-zero output {tail} frames after the last input sample; reported bound {TAIL_FRAMES}"
        );
        assert!(tail as u32 <= TAIL_FRAMES, "the reported tail is not conservative: {tail}");
        // The tail is real: it is still sounding 500 frames of hop into the silence.
        let late = &out[last_input + 500 * H..last_input + 500 * H + 4 * H];
        assert!(peak(late) > 0.0, "the feedback tail ended before the 512-frame clear");
        // And it decays: 0.96 per frame.
        let early = rms(&out[last_input + N + 10 * H..last_input + N + 14 * H]);
        let later = rms(&out[last_input + N + 110 * H..last_input + N + 114 * H]);
        let ratio = later / early;
        assert!((ratio.ln() / 100.0 - 0.96f64.ln()).abs() < 0.01, "decay per frame {:.4}", (ratio.ln() / 100.0).exp());
        assert!(e.is_quiet());
        assert!(e.feedback_memory(0).iter().all(|z| z.re == 0.0 && z.im == 0.0));
        let m = e.take_meter();
        assert_eq!((m.tail_frames_left, m.quiet, m.dsp_faults), (0, true, 0));
    }
}

#[test]
fn the_memory_is_cleared_after_exactly_512_silent_frames() {
    // Zero drift: nothing is lost to interpolation, so the memory decays by
    // exactly 0.96 per frame and is still far above zero when it is cleared.
    let p = Patch::default().with(P::Feedback, 0.96).with(P::TransientProtect, 0.0);
    let mut e = engine(FS, 1, &p);
    // Exactly 2 * H samples of signal (0..1023). Frame j covers samples
    // (j + 1) H - N .. (j + 1) H, so it still holds signal while
    // (j + 1) H - N <= 1023, that is for j <= 4. Frame 5 is the first
    // completely silent one and frame 5 + 511 = 516 is the 512th.
    let mut buf = padded(&lcg_noise(67, 2 * H, 0.5), 600 * H);
    let mut cleared_at = None;
    for (j, chunk) in buf.chunks_mut(H).enumerate() {
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        let live = e.feedback_memory(0).iter().any(|z| z.re != 0.0 || z.im != 0.0);
        if !live && j > 2 && cleared_at.is_none() {
            cleared_at = Some(j);
        }
        if j == 515 {
            assert!(live, "cleared one frame early");
            // Still far above the noise floor: the cut-off is deliberate.
            let b = half_spectrum_norm(e.feedback_memory(0));
            assert!(b > 1e-12 && b < 1e-6, "memory norm before the clear: {b}");
        }
    }
    assert_eq!(cleared_at, Some(516), "512 completely silent frames, then exact zero");
    assert!(e.is_quiet());
    // Repeated excitation restarts the count.
    let mut e = engine(FS, 1, &p);
    let mut sig = Vec::new();
    for _ in 0..4 {
        sig.extend(lcg_noise(3, H, 0.5));
        sig.extend(vec![0.0f32; 300 * H]);
    }
    let mut live_at_end_of_gap = Vec::new();
    for (j, chunk) in sig.chunks_mut(H).enumerate() {
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
        if j % 301 == 300 {
            live_at_end_of_gap.push(e.feedback_memory(0).iter().any(|z| z.re != 0.0));
        }
    }
    assert_eq!(live_at_end_of_gap, vec![true; 4], "300 silent frames are not enough to clear");
}

#[test]
fn nothing_comes_out_of_silence_for_any_patch() {
    let mut r = Rng::new(77);
    let zeros = vec![0.0f32; 30 * H];
    for trial in 0..40 {
        let p = random_patch(&mut r).with(P::WetGainDb, 12.0);
        let mut e = engine(FS, 2, &p);
        let (mut l, mut rt) = (zeros.clone(), zeros.clone());
        // Automation on top, including seed and mode changes.
        let events = [
            TimedEvent::new(100, P::Seed, (trial * 37 % 65536) as f64),
            TimedEvent::new(700, P::WarpMode, (trial % 3) as f64),
            TimedEvent::new(1500, P::Feedback, 0.96),
            TimedEvent::new(4000, P::Erosion, 1.0),
        ];
        e.process(AudioBlock::StereoInPlace { left: &mut l, right: &mut rt }, &events);
        assert!(l.iter().chain(&rt).all(|v| v.to_bits() == 0), "trial {trial}: sound out of silence");
        assert!(e.is_quiet());
    }
}

#[test]
fn subnormal_input_and_reset() {
    let p = Patch::default().with(P::Feedback, 0.96).with(P::Diffusion, 1.0).with(P::Phase, 1.0).with(P::Erosion, 0.5);
    let mut e = engine(FS, 1, &p);
    // f32 subnormals and tiny normals.
    let tiny: Vec<f32> = (0..20 * H).map(|i| if i % 3 == 0 { 1e-40 } else { -3e-39 }).collect();
    let input = padded(&tiny, TAIL_FRAMES as usize + N);
    let out = run_mono(&mut e, &input, 512);
    assert!(out.iter().all(|v| v.is_finite() && v.abs() < 1e-30));
    assert!(e.is_quiet(), "subnormal input still ends in exact silence");
    let m = e.take_meter();
    assert_eq!((m.dsp_faults, m.invalid_samples), (0, 0), "subnormals are legal input");
    // Reset clears the memory at once and keeps the patch.
    let mut e = engine(FS, 1, &p);
    let _ = run_mono(&mut e, &lcg_noise(5, 8 * H, 0.5), 512);
    assert!(!e.is_quiet());
    e.reset();
    assert!(e.is_quiet());
    assert_eq!(e.patch(), &mut_core::state::canonical(&p));
    let after = run_mono(&mut e, &vec![0.0f32; 8 * H], 512);
    assert!(after.iter().all(|v| v.to_bits() == 0));
}

#[test]
fn the_stack_composes_in_the_documented_order() {
    // Diffusion -> Erosion -> Phase -> Feedback -> transient blend, with the
    // linked detector, against the literal models composed in that order.
    let (d, radius, er, dens, ph, evo, seed, g, drift, protect) = (0.5, 3.5, 0.8, 0.45, 0.7, 0.9, 321u32, 0.6, -1.25, 0.6);
    let p = Patch::default()
        .with(P::Diffusion, d)
        .with(P::RadiusBins, radius)
        .with(P::Erosion, er)
        .with(P::Density, dens)
        .with(P::Phase, ph)
        .with(P::EvolutionHz, evo)
        .with(P::Seed, seed as f64)
        .with(P::Feedback, g)
        .with(P::DriftBins, drift)
        .with(P::TransientProtect, protect);
    // Bursts, so the detector fires and decays.
    let mut sig = Vec::new();
    for q in 0..5 {
        sig.extend(lcg_noise(80 + q, 3 * H + 17, 0.4));
        sig.extend(vec![0.0f32; 5 * H]);
    }
    let input = padded(&sig, N + H);
    let mut e = engine(FS, 1, &p);
    let out = run_mono(&mut e, &input, 333);
    let mut memory = vec![Cx::ZERO; K];
    let mut prev_mag = vec![0.0f64; K];
    let mut envelope = 0.0f64;
    let mut fired = 0;
    let model = reference_wola(&to_f64(&input), N, input.len(), |j, c| {
        let original = c.clone();
        let mag: Vec<f64> = original.iter().map(|v| v.abs()).collect();
        envelope = envelope_ref(envelope, flux_ref(&mag, &prev_mag), FS);
        prev_mag = mag;
        let t = protect * envelope;
        if t > 0.3 {
            fired += 1;
        }
        let tau = tau_at_frame(j, evo, FS);
        let mut m = diffusion_ref(c, d, radius, j);
        for (k, v) in m.iter_mut().enumerate() {
            *v = v.scale(erosion_gain_ref(er, dens, mask_value(seed, tau, k)));
        }
        for k in 1..K - 1 {
            m[k] = m[k].mul(Cx::polar(1.0, PI_F * ph * twist_value(seed, tau, k)));
        }
        let y = feedback_ref(&m, &memory, g, drift);
        memory = y.clone();
        *c = (0..K).map(|k| y[k].scale(1.0 - t).add(original[k].scale(t))).collect();
    });
    assert!(fired >= 5, "the fixture must exercise the transient blend ({fired} frames)");
    let err = max_err(&out, &model);
    assert!(err < TIME_TOL, "stack vs composed models: {err}");
    // A different order is a different sound: the same models with Erosion
    // applied after Feedback do not match.
    let mut memory = vec![Cx::ZERO; K];
    let wrong = reference_wola(&to_f64(&input), N, input.len(), |j, c| {
        let tau = tau_at_frame(j, evo, FS);
        let m = diffusion_ref(c, d, radius, j);
        let mut y = feedback_ref(&m, &memory, g, drift);
        memory = y.clone();
        for (k, v) in y.iter_mut().enumerate() {
            *v = v.scale(erosion_gain_ref(er, dens, mask_value(seed, tau, k)));
        }
        *c = y;
    });
    assert!(max_err(&out, &wrong) > 1e-3, "the test cannot tell the operator order apart");
}

#[test]
fn a_seed_change_glides_instead_of_jumping() {
    // Steady noise through full erosion; the seed changes mid-stream. The
    // per-frame change of every band's gain stays below what a 30 ms glide
    // allows, and after the glide the output equals a run that had the new
    // seed from the start (same clock).
    let input = lcg_noise(91, 140 * H, 0.4);
    let base = Patch::default().with(P::Erosion, 1.0).with(P::EvolutionHz, 0.02).with(P::TransientProtect, 0.0);
    let mut e = engine(FS, 1, &base.with(P::Seed, 1.0));
    let mut fresh = engine(FS, 1, &base.with(P::Seed, 2.0));
    let (mut a, mut b) = (input.clone(), input.clone());
    let decay = (-(H as f64) / (0.03 * FS)).exp();
    let mut prev_gain: Vec<f64> = Vec::new();
    let mut worst_step: f64 = 0.0;
    // (`gain` below is the mask value itself, in [0, 1].)
    for j in 0..140 {
        if j == 40 {
            e.set_param(P::Seed, 2.0);
        }
        e.process(AudioBlock::MonoInPlace(&mut a[j * H..(j + 1) * H]), &[]);
        fresh.process(AudioBlock::MonoInPlace(&mut b[j * H..(j + 1) * H]), &[]);
        let gain: Vec<f64> = (0..BINS).map(|k| e.pattern().mask_at(k)).collect();
        if (40..60).contains(&j) && !prev_gain.is_empty() {
            for k in 0..BINS {
                worst_step = worst_step.max((gain[k] - prev_gain[k]).abs());
            }
        }
        if j == 40 {
            // First frame after the change: one glide step from the mask
            // that was applied in the frame before (old seed, previous
            // clock) towards the new seed's mask at the current clock.
            let tau = e.pattern_clock();
            assert!((tau - tau_at_frame(40, 0.02, FS)).abs() < 1e-12);
            for k in (0..BINS).step_by(8) {
                let old = mask_value(1, tau_at_frame(39, 0.02, FS), k);
                let new = mask_value(2, tau, k);
                let want = new + decay * (old - new);
                assert!((e.pattern().mask_at(k) - want).abs() < 1e-9, "bin {k}: {} vs {want}", e.pattern().mask_at(k));
            }
        }
        prev_gain = gain;
    }
    // An instant switch would move some band's mask by nearly 1 in one
    // frame; the glide moves it by at most (1 - decay) of the difference.
    println!("MUT-03 seed glide: largest per-frame mask step {worst_step:.3} (one-pole step {:.3})", 1.0 - decay);
    assert!(worst_step <= (1.0 - decay) + 0.01, "a mask band jumped by {worst_step} in one frame");
    assert!(worst_step > 0.1, "the seed change must be visible in the mask");
    assert!(!e.pattern().is_gliding());
    assert_eq!(a[125 * H..], b[125 * H..], "after the glide the pattern is exactly the new seed's");
    assert_ne!(a[45 * H..50 * H], b[45 * H..50 * H]);
}
