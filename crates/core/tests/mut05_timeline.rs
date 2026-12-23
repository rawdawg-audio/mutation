//! MUT-05: events and time. Sample-offset automation, per-sample smoothing,
//! spectral controls read when a frame completes, same-sample order, the
//! end-boundary offset, zero-frame flush, transactional rejection, and
//! bit-identical output for any block partition of the same stream.

mod common;

use common::*;
use mut_core::analysis::Rng;
use mut_core::engine::{AudioBlock, Engine, PrepareSpec};
use mut_core::events::MAX_EVENTS;
use mut_core::params::{ParamId as P, Patch};
use mut_core::TimedEvent;

const FS: f64 = 48000.0;

fn one_pole(start: f64, target: f64, ms: f64, steps: usize) -> f64 {
    let a = 1.0 - (-1.0 / (ms * 1e-3 * FS)).exp();
    let mut v = start;
    for _ in 0..steps {
        v += (target - v) * a;
    }
    v
}

#[test]
fn a_mix_event_starts_its_glide_at_exactly_its_sample() {
    // Wet is silenced through -36 dB... not needed: compare against the two
    // endpoint renders instead. out = (1 - m) dry + m wet with wet != dry.
    let input = lcg_noise(201, 12 * N, 0.4);
    let patch = Patch::default().with(P::Phase, 1.0).with(P::TransientProtect, 0.0);
    let mut wet_engine = engine(FS, 1, &patch);
    let wet = run_mono(&mut wet_engine, &input, 256);
    let dry = delayed(&input, N);
    let at = 4 * N + 123;
    for blocks in [vec![256usize], vec![1], vec![4096], vec![77, 1, 300]] {
        let mut e = engine(FS, 1, &patch);
        let out = run_mono_events(&mut e, &input, &blocks, &[(at, TimedEvent::new(0, P::Mix, 0.0))]);
        // Before the event: fully wet, bit for bit.
        assert_eq!(out[..at], wet[..at], "blocks {blocks:?}: the event leaked backwards");
        // From its sample on: the 10 ms one-pole, one step per sample.
        for i in at..at + 3000 {
            let m = one_pole(1.0, 0.0, 10.0, i - at + 1);
            let want = (1.0 - m) * dry[i] as f64 + m * wet[i] as f64;
            assert!((out[i] as f64 - want).abs() < 2e-7, "blocks {blocks:?} sample {i}: {} vs {want}", out[i]);
        }
        assert!(out[at] != wet[at], "the first step happens on the event's own sample");
        // It ends on the exact dry signal: the smoother snaps to its target
        // once it is within 1e-8 (about 18.4 time constants, 8842 samples).
        assert_ne!(out[at + 8000], dry[at + 8000]);
        assert_eq!(out[at + 9000..], dry[at + 9000..]);
    }
}

#[test]
fn spectral_controls_are_read_when_a_frame_completes() {
    let input = lcg_noise(203, 100 * H, 0.4);
    let mut e = engine(FS, 1, &Patch::default());
    let at = 10 * H + 200; // inside frame 10 (which completes at sample 11 * H)
    let mut buf = input.clone();
    for j in 0..100 {
        let ev =
            [TimedEvent::new(200, P::Erosion, 1.0), TimedEvent::new(200, P::PivotHz, 4000.0), TimedEvent::new(200, P::WetGainDb, -12.0)];
        let events: &[TimedEvent] = if j == 10 { &ev } else { &[] };
        e.process(AudioBlock::MonoInPlace(&mut buf[j * H..(j + 1) * H]), events);
        let c = e.last_frame_controls();
        if j < 10 {
            assert_eq!((c.erosion, c.pivot_hz), (0.0, 1000.0), "frame {j} completed before the event");
        } else {
            // Frame j completes after sample (j + 1) H - 1: that many steps
            // of the 25 ms smoother since the event's sample.
            let steps = (j + 1) * H - at;
            let want = one_pole(0.0, 1.0, 25.0, steps);
            let want = if (1.0 - want).abs() <= 1e-8 { 1.0 } else { want };
            assert!((c.erosion - want).abs() < 1e-12, "frame {j}: erosion {} vs {want}", c.erosion);
            // Pivot glides in the log domain.
            let lp = one_pole(1000f64.ln(), 4000f64.ln(), 30.0, steps);
            if (4000f64.ln() - lp).abs() > 1e-8 * 4000f64.ln().max(1.0) {
                assert!((c.pivot_hz.ln() - lp).abs() < 1e-12, "frame {j}: pivot {} vs {}", c.pivot_hz, lp.exp());
            }
        }
    }
    // Everything has snapped to the exact targets.
    assert!(!e.is_smoothing());
    assert_eq!(e.last_frame_controls().erosion, 1.0);
    assert_eq!(e.last_frame_controls().pivot_hz, 4000.0);
    assert_eq!(e.smoothed(P::Erosion), 1.0);
    assert!((e.smoothed(P::WetGainDb) + 12.0).abs() < 1e-12);
}

#[test]
fn same_sample_events_apply_in_delivered_order() {
    let input = lcg_noise(207, 6 * N, 0.4);
    let run = |events: &[TimedEvent]| {
        let mut e = engine(FS, 1, &Patch::default());
        let mut buf = input.clone();
        let st = e.process(AudioBlock::MonoInPlace(&mut buf), events);
        assert!(!st.events_rejected);
        (buf, *e.patch())
    };
    let (a, pa) = run(&[TimedEvent::new(500, P::Erosion, 1.0), TimedEvent::new(500, P::Erosion, 0.25), TimedEvent::new(500, P::Seed, 9.0)]);
    let (b, pb) = run(&[TimedEvent::new(500, P::Erosion, 0.25), TimedEvent::new(500, P::Seed, 9.0)]);
    assert_eq!(pa.get(P::Erosion), 0.25, "the later of two same-sample events wins");
    assert_eq!(a, b);
    assert_eq!(pa, pb);
    let (c, pc) = run(&[TimedEvent::new(500, P::Erosion, 0.25), TimedEvent::new(500, P::Erosion, 1.0), TimedEvent::new(500, P::Seed, 9.0)]);
    assert_eq!(pc.get(P::Erosion), 1.0);
    assert_ne!(a, c);
}

#[test]
fn the_end_boundary_offset_is_the_first_sample_of_the_next_block() {
    let input = lcg_noise(211, 6 * N, 0.4);
    let patch = worst_stack();
    let block = 300usize;
    // Variant A: events at offset == frames of block 5.
    let mut a = engine(FS, 1, &patch);
    let mut buf_a = input.clone();
    // Variant B: the same events at offset 0 of block 6.
    let mut b = engine(FS, 1, &patch);
    let mut buf_b = input.clone();
    let events = |offset: u32| {
        [TimedEvent::new(offset, P::Mix, 0.3), TimedEvent::new(offset, P::WarpMode, 2.0), TimedEvent::new(offset, P::Feedback, 0.1)]
    };
    for (i, (ca, cb)) in buf_a.chunks_mut(block).zip(buf_b.chunks_mut(block)).enumerate() {
        let ea = events(ca.len() as u32);
        let eb = events(0);
        let sa = a.process(AudioBlock::MonoInPlace(ca), if i == 5 { &ea } else { &[] });
        let sb = b.process(AudioBlock::MonoInPlace(cb), if i == 6 { &eb } else { &[] });
        assert!(!sa.events_rejected && !sb.events_rejected);
        if i == 5 {
            // The value is visible to a query right away, the sound is not changed yet.
            assert_eq!(a.patch().get(P::Mix), 0.3);
        }
    }
    assert_eq!(buf_a, buf_b, "offset == frames must equal offset 0 of the next block");
    // One past the boundary is malformed.
    let mut e = engine(FS, 1, &patch);
    let mut buf = vec![0.1f32; 64];
    let st = e.process(AudioBlock::MonoInPlace(&mut buf), &[TimedEvent::new(65, P::Mix, 0.3)]);
    assert!(st.events_rejected);
    assert_eq!(e.patch().get(P::Mix), 1.0);
}

#[test]
fn a_zero_frame_flush_moves_targets_without_moving_time() {
    let input = lcg_noise(213, 5 * N, 0.4);
    let patch = Patch::default().with(P::Phase, 0.7);
    let changes = [
        TimedEvent::new(0, P::Mix, 0.5),
        TimedEvent::new(0, P::Erosion, 0.8),
        TimedEvent::new(0, P::Seed, 77.0),
        TimedEvent::new(0, P::Bypass, 1.0),
    ];
    // A: flush between two blocks.
    let mut a = engine(FS, 1, &patch);
    let mut buf_a = input.clone();
    a.process(AudioBlock::MonoInPlace(&mut buf_a[..3000]), &[]);
    let (pos, frames) = (a.position(), a.frames_done());
    let st = a.flush(&changes);
    assert!(!st.events_rejected);
    assert_eq!((a.position(), a.frames_done()), (pos, frames), "a flush must not advance time");
    assert_eq!(
        (a.patch().get(P::Mix), a.patch().get(P::Erosion), a.patch().get(P::Seed), a.patch().get(P::Bypass)),
        (0.5, 0.8, 77.0, 1.0),
        "queries see the flushed values at once"
    );
    a.process(AudioBlock::MonoInPlace(&mut buf_a[3000..]), &[]);
    // B: the same events at offset 0 of the second block.
    let mut b = engine(FS, 1, &patch);
    let mut buf_b = input.clone();
    b.process(AudioBlock::MonoInPlace(&mut buf_b[..3000]), &[]);
    b.process(AudioBlock::MonoInPlace(&mut buf_b[3000..]), &changes);
    assert_eq!(buf_a, buf_b);
    // A zero-length process call behaves the same way.
    let mut c = engine(FS, 1, &patch);
    let mut buf_c = input.clone();
    c.process(AudioBlock::MonoInPlace(&mut buf_c[..3000]), &[]);
    let mut empty: [f32; 0] = [];
    let st = c.process(AudioBlock::MonoInPlace(&mut empty), &changes);
    assert!(!st.events_rejected && st.block_error.is_none());
    assert_eq!(c.position(), 3000);
    c.process(AudioBlock::MonoInPlace(&mut buf_c[3000..]), &[]);
    assert_eq!(buf_c, buf_a);
    // A flush only takes offset 0.
    let mut d = engine(FS, 1, &patch);
    assert!(d.flush(&[TimedEvent::new(1, P::Mix, 0.5)]).events_rejected);
    assert_eq!(d.patch().get(P::Mix), 1.0);
    assert_eq!(d.take_meter().rejected_event_sets, 1);
}

#[test]
fn malformed_and_oversized_event_sets_are_rejected_as_a_whole() {
    let input = lcg_noise(217, 4 * N, 0.4);
    let patch = worst_stack();
    let mut clean = engine(FS, 2, &patch);
    let (want_l, want_r) = run_stereo(&mut clean, &input, &input, 512);
    let good = TimedEvent::new(10, P::Mix, 0.2);
    let too_many: Vec<TimedEvent> = vec![TimedEvent::new(0, P::Erosion, 0.3); MAX_EVENTS + 1];
    let bad_sets: Vec<(&str, Vec<TimedEvent>)> = vec![
        ("NaN value", vec![good, TimedEvent::new(20, P::Erosion, f64::NAN)]),
        ("infinite value", vec![good, TimedEvent::new(20, P::Erosion, f64::INFINITY)]),
        ("offset beyond the block", vec![good, TimedEvent::new(513, P::Erosion, 0.5)]),
        ("offsets going backwards", vec![TimedEvent::new(30, P::Erosion, 0.5), good]),
        ("more than 4096 events", too_many),
    ];
    for (name, set) in &bad_sets {
        let mut e = engine(FS, 2, &patch);
        let (mut l, mut r) = (input.clone(), input.clone());
        let mut rejected = 0;
        let mut at = 0;
        while at < l.len() {
            let end = (at + 512).min(l.len());
            // Every block carries the bad set.
            let st = e.process(AudioBlock::StereoInPlace { left: &mut l[at..end], right: &mut r[at..end] }, set);
            assert!(st.events_rejected, "{name} was admitted");
            assert!(st.block_error.is_none());
            rejected += 1;
            at = end;
        }
        assert_eq!(
            e.patch(),
            &mut_core::state::canonical(&patch),
            "{name}: a rejected set must not change the patch, not even its valid part"
        );
        assert_eq!(l, want_l, "{name}: audio must continue with the previous patch");
        assert_eq!(r, want_r);
        assert_eq!(e.take_meter().rejected_event_sets, rejected);
    }
    // Exactly at the cap is admitted.
    let at_cap: Vec<TimedEvent> = (0..MAX_EVENTS).map(|i| TimedEvent::new((i / 8) as u32, P::Mix, (i % 100) as f64 / 100.0)).collect();
    let mut e = engine(FS, 1, &patch);
    let mut buf = input[..512].to_vec();
    assert!(!e.process(AudioBlock::MonoInPlace(&mut buf), &at_cap).events_rejected);
    assert_eq!(e.patch().get(P::Mix), ((MAX_EVENTS - 1) % 100) as f64 / 100.0);
    // Unknown parameter IDs are well-formed: ignored and counted, the rest applies.
    let mut e = engine(FS, 1, &patch);
    let mut buf = input[..512].to_vec();
    let st = e.process(
        AudioBlock::MonoInPlace(&mut buf),
        &[TimedEvent { offset: 3, id: 99, value: 1.0 }, good, TimedEvent { offset: 11, id: 4_000_000_000, value: 0.5 }],
    );
    assert!(!st.events_rejected);
    assert_eq!(e.patch().get(P::Mix), 0.2);
    let m = e.take_meter();
    assert_eq!((m.ignored_events, m.rejected_event_sets), (2, 0));
    // Finite out-of-range values are clamped; stepped values are rounded.
    let mut e = engine(FS, 1, &patch);
    let mut buf = input[..64].to_vec();
    e.process(
        AudioBlock::MonoInPlace(&mut buf),
        &[
            TimedEvent::new(0, P::Feedback, 5.0),
            TimedEvent::new(0, P::Seed, 70000.4),
            TimedEvent::new(0, P::WarpMode, 1.6),
            TimedEvent::new(0, P::DriftBins, -1e9),
        ],
    );
    assert_eq!(
        (e.patch().get(P::Feedback), e.patch().get(P::Seed), e.patch().get(P::WarpMode), e.patch().get(P::DriftBins)),
        (0.96, 65535.0, 2.0, -8.0)
    );
}

#[test]
fn any_block_partition_of_the_same_stream_gives_the_same_bits() {
    let len = 48 * H + 321;
    let a = lcg_noise(301, len, 0.5);
    let b = lcg_noise(302, len, 0.5);
    for (scenario, fs, spacing) in [(0u64, 48000.0, 40usize), (1, 44100.0, 400), (2, 96000.0, 4)] {
        let timeline = random_timeline(900 + scenario, len, spacing);
        assert!(timeline.len() > 100);
        let start = if scenario == 0 { worst_stack() } else { Patch::default() };
        // (The reference is cut into 1024-frame blocks: one call takes at
        // most 4096 events, and the densest timeline has more than that.)
        let mut e = engine(fs, 2, &start);
        let (ref_l, ref_r) = run_stereo_events(&mut e, &a, &b, &[1024], &timeline);
        let ref_patch = *e.patch();
        let ref_clock = e.pattern_clock();
        assert!(ref_l.iter().chain(&ref_r).all(|v| v.is_finite()));
        let mut r = Rng::new(scenario);
        let random_sizes: Vec<usize> = (0..97).map(|_| 1 + r.below(700)).collect();
        let partitions: Vec<Vec<usize>> =
            vec![vec![1], vec![7], vec![64], vec![127], vec![256], vec![511], vec![512], vec![2048], vec![4096, 1, 3], random_sizes];
        for sizes in &partitions {
            // Prepared for 64 frames, driven with whatever comes.
            let mut e = Engine::prepare(PrepareSpec { sample_rate: fs, channels: 2, max_block: 64 }, &start).unwrap();
            let (l, rt) = run_stereo_events(&mut e, &a, &b, sizes, &timeline);
            assert!(l == ref_l && rt == ref_r, "scenario {scenario}: partition {:?}... changed the output", &sizes[..sizes.len().min(4)]);
            assert_eq!(e.patch(), &ref_patch);
            assert_eq!(e.pattern_clock().to_bits(), ref_clock.to_bits(), "the pattern clock must be sample-accurate");
        }
        // Mono too.
        let mut m1 = engine(fs, 1, &start);
        let want = run_mono_events(&mut m1, &a, &[1024], &timeline);
        for sizes in [vec![1usize], vec![333, 5], vec![2048]] {
            let mut m2 = engine(fs, 1, &start);
            assert_eq!(run_mono_events(&mut m2, &a, &sizes, &timeline), want);
        }
    }
}

#[test]
fn rapid_mode_and_seed_automation_is_deterministic_and_bounded() {
    let len = 60 * H;
    let input = lcg_noise(311, len, 0.5);
    // A mode or seed change every 64 samples.
    let mut timeline = Vec::new();
    for q in 0..len / 64 {
        let t = q * 64;
        timeline.push((t, TimedEvent::new(0, P::WarpMode, (q % 3) as f64)));
        timeline.push((t, TimedEvent::new(0, P::Seed, (q * 7919 % 65536) as f64)));
        if q % 5 == 0 {
            timeline.push((t, TimedEvent::new(0, P::Bypass, ((q / 5) % 2) as f64)));
        }
    }
    let patch = worst_stack().with(P::WetGainDb, 12.0);
    let mut e = engine(FS, 1, &patch);
    let out = run_mono_events(&mut e, &input, &[256], &timeline);
    assert!(out.iter().all(|v| v.is_finite()));
    assert_eq!(e.take_meter().dsp_faults, 0);
    let mut e2 = engine(FS, 1, &patch);
    assert_eq!(run_mono_events(&mut e2, &input, &[33, 1000], &timeline), out);
}

#[test]
fn at_rest_waits_for_the_mode_fade_the_seed_glide_and_the_smoothers() {
    // Quiet is about sound; at rest is also about motion. A mode or seed
    // change made over silence still has frames to run, and a host that
    // stopped calling now would hear them on the first audio afterwards.
    let mut e = engine(FS, 1, &worst_stack());
    assert!(e.is_quiet() && e.is_at_rest());
    let mut silence = vec![0.0f32; H];
    for (id, value) in [(P::WarpMode, 2.0), (P::Seed, 9.0), (P::Erosion, 0.25)] {
        e.set_param(id, value);
        assert!(e.is_quiet(), "no sound was made");
        assert!(!e.is_at_rest(), "{} changed: something is still in motion", id.desc().key);
        let mut frames = 0;
        while !e.is_at_rest() {
            e.process(AudioBlock::MonoInPlace(&mut silence), &[]);
            assert!(silence.iter().all(|v| v.to_bits() == 0));
            frames += 1;
            assert!(frames < 200, "{} never came to rest", id.desc().key);
        }
        assert!(frames >= 2, "{}: at rest after {frames} frames", id.desc().key);
    }
    // At rest, a later burst sounds exactly as on an engine that was given
    // the same patch from the start and the same amount of silence.
    let patch = *e.patch();
    let waited = e.position() as usize;
    let burst = lcg_noise(5, 6 * H, 0.4);
    let mut fresh = engine(FS, 1, &patch);
    let _ = run_mono(&mut fresh, &vec![0.0f32; waited], 512);
    // (The pattern clock ran in both; only the histories could differ.)
    assert_eq!(run_mono(&mut e, &burst, 256), run_mono(&mut fresh, &burst, 256));
}

#[test]
fn returning_every_control_to_neutral_returns_to_the_exact_neutral_path() {
    // Run a heavy patch, then load the default patch: once the smoothers
    // have snapped, the feedback memory has drained and one window has
    // passed, the output is the neutral reconstruction of the input again.
    let input = lcg_noise(331, 120 * H, 0.4);
    let mut e = engine(FS, 1, &worst_stack().with(P::Feedback, 0.5));
    let mut buf = input.clone();
    e.process(AudioBlock::MonoInPlace(&mut buf[..20 * H]), &[]);
    e.load_patch(&Patch::default());
    assert_eq!(e.patch(), &Patch::default());
    e.process(AudioBlock::MonoInPlace(&mut buf[20 * H..]), &[]);
    assert!(!e.is_smoothing(), "every smoother must end on its exact target");
    for id in P::ALL {
        assert_eq!(e.smoothed(id), Patch::default().get(id), "{}", id.desc().key);
    }
    let want = delayed(&input, N);
    let tail = 100 * H..120 * H;
    let err = buf[tail.clone()].iter().zip(&want[tail]).fold(0.0f64, |m, (a, b)| m.max((*a as f64 - *b as f64).abs()));
    assert!(err <= 2e-6, "back to neutral: {err}");
    assert_eq!(e.output_spectrum(0), e.input_spectrum(0), "the wet frame is the analysis frame again");
}
