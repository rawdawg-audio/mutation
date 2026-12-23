//! MUT-12 (core part, short form): randomized abuse of the production
//! engine. The 30-minute runs are `cargo xtask soak`; this is the same
//! kind of scenario at a length a test suite can afford, plus adversarial
//! spectra, events on frame boundaries, starved telemetry, repeated
//! construction and exact replay.

mod common;

use common::*;
use mut_core::analysis::{peak, Rng};
use mut_core::engine::{AudioBlock, Engine, PrepareSpec};
use mut_core::params::ParamId as P;
use mut_core::presets::FACTORY;
use mut_core::rt::TelemetryRing;
use mut_core::{TimedEvent, TAIL_FRAMES};
use std::sync::Arc;

/// One randomized scenario; returns the output and the final meter.
fn scenario(seed: u64, fs: f64, channels: usize, seconds: f64) -> (Vec<f32>, Vec<f32>, mut_core::Meter) {
    let mut r = Rng::new(seed);
    let len = (seconds * fs) as usize;
    let mut e = Engine::prepare(PrepareSpec { sample_rate: fs, channels, max_block: 128 }, &worst_stack()).unwrap();
    // Telemetry nobody reads: the ring fills and must not matter.
    let ring = Arc::new(TelemetryRing::new(8));
    ring.set_enabled(true);
    e.set_telemetry(Some(ring));
    let (mut l, mut rt) = (vec![0.0f32; len], vec![0.0f32; len]);
    // Input: stretches of loud noise, extreme legal levels, tones on awkward
    // bins, impulses at the hop rate, subnormals, silence, and bad samples.
    let mut i = 0;
    let mut invalid = 0u64;
    while i < len {
        let stretch = (r.range(0.02, 0.4) * fs) as usize;
        let end = (i + stretch).min(len);
        let kind = r.below(9);
        for s in i..end {
            let t = s as f64;
            let (a, b) = match kind {
                0 => (r.bipolar(), r.bipolar()),
                1 => (8.0 * r.bipolar(), 8.0 * r.bipolar()),        // +18 dBFS, legal
                2 => ((std::f64::consts::PI * t).cos() * 0.9, 0.9), // Nyquist left, DC right
                3 => {
                    let v = if s % H == 0 { 1.0 } else { 0.0 }; // an impulse per hop
                    (v, -v)
                }
                4 => (1e-40, -3e-39), // f32 subnormals
                5 => (0.0, 0.0),
                6 => (
                    (2.0 * std::f64::consts::PI * t * (fs / N as f64) / fs).sin(),
                    (2.0 * std::f64::consts::PI * t * 1022.0 * (fs / N as f64) / fs).sin(),
                ), // bins 1 and K - 3
                7 => (if s % 2 == 0 { 0.99 } else { -0.99 }, r.bipolar() * 1e-6),
                _ => (0.5 * (t * 0.37).sin() * (t * 0.0003).sin(), 0.5 * (t * 0.11).cos()),
            };
            l[s] = a as f32;
            rt[s] = b as f32;
        }
        // Bad samples in every loud stretch and, so that no seed is spared,
        // in the very first stretch whatever it is.
        if (kind == 1 || i == 0) && end - i > 10 {
            for (q, bad) in [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30].into_iter().enumerate() {
                l[i + q] = bad;
                invalid += 1;
                if channels == 2 {
                    rt[i + q + 5] = bad;
                    invalid += 1;
                }
            }
        }
        i = end;
    }
    let events = random_timeline(seed ^ 0xABCD, len, 200);
    let mut next = 0;
    let mut at = 0;
    let mut scratch: Vec<TimedEvent> = Vec::with_capacity(4096);
    let mut loads = 0;
    while at < len {
        let n = [1usize, 16, 64, 128, 256, 512, 513, 1024, 3000][r.below(9)].min(len - at);
        scratch.clear();
        while next < events.len() && events[next].0 < at + n {
            let (t, ev) = events[next];
            scratch.push(TimedEvent { offset: (t - at) as u32, ..ev });
            next += 1;
        }
        // Events exactly on and around frame boundaries.
        if r.below(4) == 0 && n >= H {
            let boundary = (H - (at % H)) % H;
            for off in [boundary.saturating_sub(1), boundary, (boundary + 1).min(n)] {
                scratch.push(TimedEvent::new(off as u32, P::Feedback, if r.below(2) == 0 { 0.96 } else { 0.0 }));
            }
            scratch.sort_by_key(|ev| ev.offset);
        }
        // State loads between blocks: factory presets and the worst stack.
        if r.below(40) == 0 {
            let patch = if r.below(3) == 0 { worst_stack() } else { FACTORY[r.below(FACTORY.len())].patch() };
            e.load_patch(&patch.with(P::Mix, 1.0).with(P::Bypass, 0.0));
            loads += 1;
        }
        let st = if channels == 2 {
            e.process(AudioBlock::StereoInPlace { left: &mut l[at..at + n], right: &mut rt[at..at + n] }, &scratch)
        } else {
            e.process(AudioBlock::MonoInPlace(&mut l[at..at + n]), &scratch)
        };
        assert!(st.block_error.is_none() && !st.events_rejected);
        at += n;
    }
    assert!(loads > 0);
    let m = e.take_meter();
    // (With one channel the right-hand bad samples were never fed or counted.)
    assert_eq!(m.invalid_samples, invalid);
    // Drain: silence until quiet, within the reported tail.
    e.load_patch(&worst_stack());
    let mut drained = 0usize;
    let mut quiet_at = None;
    while drained < TAIL_FRAMES as usize + 4 * N {
        let (mut zl, mut zr) = (vec![0.0f32; 512], vec![0.0f32; 512]);
        let st = if channels == 2 {
            e.process(AudioBlock::StereoInPlace { left: &mut zl, right: &mut zr }, &[])
        } else {
            e.process(AudioBlock::MonoInPlace(&mut zl), &[])
        };
        drained += 512;
        if st.quiet {
            quiet_at = Some(drained);
            break;
        }
    }
    let quiet_at = quiet_at.expect("the engine never went quiet");
    assert!(quiet_at <= TAIL_FRAMES as usize + 512, "quiet after {quiet_at} frames, reported tail {TAIL_FRAMES}");
    let (mut zl, mut zr) = (vec![0.0f32; 4096], vec![0.0f32; 4096]);
    if channels == 2 {
        e.process(AudioBlock::StereoInPlace { left: &mut zl, right: &mut zr }, &[]);
    } else {
        e.process(AudioBlock::MonoInPlace(&mut zl), &[]);
    }
    assert!(zl.iter().chain(&zr).all(|v| v.to_bits() == 0), "once quiet, the output is exact zero");
    (l, rt, m)
}

#[test]
fn randomized_abuse_stays_finite_bounded_and_fault_free() {
    for (seed, fs, channels) in [(1u64, 48000.0, 2usize), (2, 44100.0, 1), (3, 96000.0, 2), (4, 192000.0, 1), (5, 32000.0, 2)] {
        let (l, r, m) = scenario(seed, fs, channels, 8.0);
        assert!(l.iter().chain(&r).all(|v| v.is_finite()), "seed {seed}: non-finite output");
        // Mix is automated: the bound is the legal dry bound (8), and the
        // wet part alone never passes the ceiling.
        assert!(peak(&l) <= 8.0 && peak(&r) <= 8.0);
        assert_eq!(m.dsp_faults, 0, "seed {seed}: a DSP fault on legal input");
        assert_eq!(m.rejected_event_sets, 0);
        assert!(m.invalid_samples > 0, "seed {seed}: the scenario must contain invalid samples");
        assert!(m.wet_post_peak <= 0.99 + 1e-6);
    }
}

#[test]
fn the_same_scenario_replays_bit_for_bit() {
    let (l1, r1, m1) = scenario(42, 48000.0, 2, 4.0);
    let (l2, r2, m2) = scenario(42, 48000.0, 2, 4.0);
    assert!(l1 == l2 && r1 == r2, "the same seed must give the same output");
    assert_eq!(m1, m2);
    let (l3, _, _) = scenario(43, 48000.0, 2, 4.0);
    assert!(l1 != l3);
}

#[test]
fn wet_only_output_never_passes_the_ceiling_under_abuse() {
    // Mix pinned at 1 and Bypass off: every output sample is wet.
    let mut r = Rng::new(9);
    for trial in 0..6 {
        let mut e = engine(48000.0, 2, &worst_stack().with(P::WetGainDb, 12.0));
        let len = 60 * H;
        let (mut l, mut rt) = (lcg_noise(trial, len, 8.0), lcg_noise(trial + 50, len, 8.0));
        let mut at = 0;
        while at < len {
            let n = (1 + r.below(900)).min(len - at);
            let mut events = Vec::new();
            for _ in 0..r.below(6) {
                let id = P::ALL[r.below(P::ALL.len())];
                if id != P::Mix && id != P::Bypass {
                    events.push(TimedEvent::new(r.below(n + 1) as u32, id, id.desc().to_plain(r.unit())));
                }
            }
            events.sort_by_key(|ev| ev.offset);
            e.process(AudioBlock::StereoInPlace { left: &mut l[at..at + n], right: &mut rt[at..at + n] }, &events);
            at += n;
        }
        assert!(peak(&l) <= 0.99 + 1e-7 && peak(&rt) <= 0.99 + 1e-7, "trial {trial}: {}", peak(&l));
        assert_eq!(e.take_meter().dsp_faults, 0);
    }
}

#[test]
fn engines_can_be_created_and_destroyed_repeatedly() {
    let input = lcg_noise(3, 3 * H, 0.5);
    let mut first: Option<Vec<f32>> = None;
    for i in 0..200 {
        let fs = [32000.0, 44100.0, 48000.0, 88200.0, 96000.0, 176400.0, 192000.0][i % 7];
        let mut e = Engine::prepare(
            PrepareSpec { sample_rate: fs, channels: 1 + i % 2, max_block: 1 + i * 37 % 4096 },
            &FACTORY[i % FACTORY.len()].patch(),
        )
        .unwrap();
        if i % 7 == 2 && i % 2 == 0 {
            let out = run_mono(&mut e, &input, 256);
            match (&first, i % FACTORY.len()) {
                (None, _) => first = Some(out),
                _ => assert!(out.iter().all(|v| v.is_finite())),
            }
        }
        drop(e);
    }
    assert!(first.is_some());
}

#[test]
fn every_factory_preset_survives_every_stimulus_without_faults() {
    use mut_core::analysis::{stimulus, STIMULI};
    for p in FACTORY.iter() {
        for name in STIMULI {
            let (l, r) = stimulus(name, 48000.0, 1.5, 2026).unwrap();
            let mut e = engine(48000.0, 2, &p.patch());
            let (ol, or) = run_stereo(&mut e, &l, &r, 512);
            let m = e.take_meter();
            assert!(ol.iter().chain(&or).all(|v| v.is_finite()), "{} on {name}", p.name);
            assert_eq!((m.dsp_faults, m.invalid_samples), (0, 0), "{} on {name}", p.name);
        }
    }
}
