//! MUT-06 (core part): the audio path does no heap work and its memory is
//! fixed.
//!
//! The counting allocator counts allocations **and** frees made by the
//! thread inside `guarded`. Everything an adapter calls on the audio thread
//! is exercised: `process` with the worst spectral stack under dense
//! automation, calls far longer than the prepared block, zero-frame calls,
//! rejected event sets, layout errors, invalid input, `flush`, `reset`,
//! `load_patch`, the meter, the telemetry ring (with room and full), the
//! edit queue and the restore mailbox. A second test runs those transports
//! under real concurrency.

#[path = "../../../test-support/alloc_guard.rs"]
mod alloc_guard;
mod common;

use alloc_guard::{guarded, HeapUse};
use common::*;
use mut_core::analysis::Rng;
use mut_core::engine::{AudioBlock, Engine, PrepareSpec};
use mut_core::events::MAX_EVENTS;
use mut_core::params::{ParamId as P, Patch, PARAM_COUNT};
use mut_core::rt::{
    edit_age, edit_epoch, EditAge, EditEvent, EditKind, EditQueue, RestoreMailbox, SharedMeter, SharedParams, TelemetryRing,
};
use mut_core::TimedEvent;
use std::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use std::sync::Arc;

#[global_allocator]
static ALLOCATOR: alloc_guard::Counting = alloc_guard::Counting;

#[test]
fn the_guard_itself_counts() {
    let (_, used) = guarded(|| {
        let v: Vec<u8> = Vec::with_capacity(64);
        drop(v);
    });
    assert_eq!(used, HeapUse { allocs: 1, frees: 1 }, "the allocator sees an allocation and a free on this thread");
    let (_, used) = guarded(|| std::hint::black_box(3 + 4));
    assert_eq!(used, HeapUse::NONE);
}

#[test]
fn processing_never_allocates_or_frees() {
    for (i, (fs, channels)) in [(44_100.0, 2usize), (48_000.0, 1), (192_000.0, 2)].into_iter().enumerate() {
        // Prepared for 256 frames; calls of up to 16 384 follow.
        let mut e = Engine::prepare(PrepareSpec { sample_rate: fs, channels, max_block: 256 }, &worst_stack()).unwrap();
        // Small on purpose: it overflows in the rounds that do not drain it.
        let ring = Arc::new(TelemetryRing::new(16));
        ring.set_enabled(true);
        assert!(e.set_telemetry(Some(ring.clone())).is_none());
        let meter = SharedMeter::default();
        let total = 16_384usize;
        let noise_l = lcg_noise(600 + i as u64, total, 0.9);
        let noise_r = lcg_noise(700 + i as u64, total, 0.9);
        let (mut l, mut r) = (vec![0.0f32; total], vec![0.0f32; total]);
        // Everything the guarded region needs is built before it.
        let mut rng = Rng::new(5 + i as u64);
        let sizes = [1usize, 7, 64, 256, 511, 512, 1024, 4096, 16_384, 0, 3];
        let mut event_sets: Vec<Vec<TimedEvent>> = Vec::new();
        for &n in &sizes {
            let count = (n / 3).min(MAX_EVENTS);
            let mut set: Vec<TimedEvent> = (0..count)
                .map(|_| {
                    let id = P::ALL[rng.below(PARAM_COUNT)];
                    TimedEvent::new(rng.below(n + 1) as u32, id, id.desc().to_plain(rng.unit()))
                })
                .collect();
            set.sort_by_key(|ev| ev.offset);
            event_sets.push(set);
        }
        let too_many = vec![TimedEvent::new(0, P::Mix, 0.5); MAX_EVENTS + 1];
        let flush_set = [TimedEvent::new(0, P::Feedback, 0.96), TimedEvent::new(0, P::Seed, 4242.0)];
        let other_patch = Patch::default().with(P::Erosion, 0.5).with(P::WarpMode, 2.0).with(P::WarpMix, 1.0);
        let worst = worst_stack();
        let mut drained = 0usize;

        let (_, used) = guarded(|| {
            for round in 0..6 {
                for (si, &n) in sizes.iter().enumerate() {
                    l[..n].copy_from_slice(&noise_l[..n]);
                    r[..n].copy_from_slice(&noise_r[..n]);
                    if round == 2 && n >= 64 {
                        // Invalid input is sanitized in place, not reported by allocating.
                        l[5] = f32::NAN;
                        r[9] = f32::INFINITY;
                        l[17] = 1e30;
                    }
                    let status = if channels == 2 {
                        e.process(AudioBlock::StereoInPlace { left: &mut l[..n], right: &mut r[..n] }, &event_sets[si])
                    } else {
                        e.process(AudioBlock::MonoInPlace(&mut l[..n]), &event_sets[si])
                    };
                    assert!(!status.events_rejected && status.block_error.is_none());
                    meter.publish(&e.take_meter());
                    // Drain the ring in some rounds, let it overflow in others.
                    if round % 2 == 0 {
                        while ring.pop().is_some() {
                            drained += 1;
                        }
                    }
                }
                // A rejected set, a layout error, a flush, a patch load, a reset.
                let st = if channels == 2 {
                    e.process(AudioBlock::StereoInPlace { left: &mut l[..256], right: &mut r[..256] }, &too_many)
                } else {
                    e.process(AudioBlock::MonoInPlace(&mut l[..256]), &too_many)
                };
                assert!(st.events_rejected);
                let st = if channels == 2 {
                    e.process(AudioBlock::MonoInPlace(&mut l[..64]), &[])
                } else {
                    e.process(AudioBlock::StereoInPlace { left: &mut l[..64], right: &mut r[..64] }, &[])
                };
                assert!(st.block_error.is_some());
                let _ = e.flush(&flush_set);
                e.load_patch(if round % 2 == 0 { &other_patch } else { &worst });
                if round == 3 {
                    e.reset();
                }
                let _ = (e.is_quiet(), e.is_smoothing(), e.latency_frames(), e.tail_frames(), e.patch().get(P::Mix));
            }
        });
        assert_eq!(used, HeapUse::NONE, "{fs} Hz, {channels} ch: the audio path touched the heap");
        assert!(drained > 100, "telemetry was really published ({drained} frames)");
        assert!(ring.dropped() > 0, "and really overflowed");
        let m = e.take_meter();
        assert_eq!(m.dsp_faults, 0);
        assert!(m.rejected_event_sets >= 2);
        // The meter transport does not allocate on the reading side either.
        let (reading, used) = guarded(|| meter.take());
        assert!(reading.is_some());
        assert_eq!(used, HeapUse::NONE);
    }
}

#[test]
fn memory_is_fixed_and_does_not_depend_on_the_block_size() {
    let small = Engine::prepare(PrepareSpec { sample_rate: 48_000.0, channels: 2, max_block: 1 }, &Patch::default()).unwrap();
    let large = Engine::prepare(PrepareSpec { sample_rate: 192_000.0, channels: 2, max_block: 1 << 20 }, &worst_stack()).unwrap();
    assert_eq!(small.memory_bytes(), large.memory_bytes(), "the engine's memory is fixed by N, not by the host's block or rate");
    assert!(large.memory_bytes() < 1_500_000, "{} bytes", large.memory_bytes());
    println!("MUT-06 engine memory: {} bytes (stereo, FFT plans excluded)", large.memory_bytes());
    // Preparing is the only place that allocates: a second engine costs
    // allocations, running it does not.
    let (_, used) =
        guarded(|| Engine::prepare(PrepareSpec { sample_rate: 48_000.0, channels: 2, max_block: 256 }, &Patch::default()).unwrap());
    assert!(used.allocs > 10);
}

#[test]
fn the_transports_do_not_allocate_on_the_audio_side() {
    let queue = EditQueue::new(256);
    let mailbox = RestoreMailbox::default();
    let params = SharedParams::default();
    let mut seen = 0u32;
    for i in 0..200 {
        assert!(queue.push(EditEvent { kind: EditKind::Value, id: P::Mix, value: i as f64 / 200.0, epoch: 0 }));
    }
    mailbox.post(&worst_stack(), 1);
    let mut e = engine(48_000.0, 1, &Patch::default());
    let (_, used) = guarded(|| {
        if let Some((patch, tag)) = mailbox.take(&mut seen) {
            e.load_patch(&patch);
            params.set_all(&patch);
            assert_eq!(tag, 1);
        }
        while let Some(ev) = queue.pop() {
            if edit_age(ev.epoch, edit_epoch(0)) == EditAge::Current {
                e.set_param(ev.id, ev.value);
                params.set(ev.id, ev.value);
            }
        }
        let _ = params.snapshot();
    });
    assert_eq!(used, HeapUse::NONE);
    assert_eq!(e.patch().get(P::Mix), 199.0 / 200.0);
}

#[test]
fn edits_restores_queries_and_telemetry_stay_coherent_under_real_concurrency() {
    // One "audio" thread owns the engine and uses the transports the way an
    // adapter does; a "main" thread posts whole-patch restores and reads
    // snapshots; an "editor" thread pushes edits and drains telemetry.
    // Ends by handshake, not by a fixed block count, so it means the same on
    // one core as on sixteen.
    let queue = Arc::new(EditQueue::new(1024));
    let mailbox = Arc::new(RestoreMailbox::default());
    let params = Arc::new(SharedParams::default());
    let meter = Arc::new(SharedMeter::default());
    let ring = Arc::new(TelemetryRing::new(64));
    ring.set_enabled(true);
    let done = Arc::new(AtomicBool::new(false));
    let restores_posted = Arc::new(AtomicU32::new(0));
    let restore_taken = Arc::new(AtomicU32::new(0));
    const RESTORES: u32 = 400;
    const EDITS: usize = 20_000;

    // Restores are "uniform" patches: every parameter at the same normalized
    // position, so a torn set is recognisable.
    let uniform = |n: f64| {
        let mut p = Patch::default();
        for id in P::ALL {
            p.set(id, id.desc().to_plain(n));
        }
        p
    };

    let audio = {
        let (queue, mailbox, params, meter, ring, done) =
            (queue.clone(), mailbox.clone(), params.clone(), meter.clone(), ring.clone(), done.clone());
        let restore_taken = restore_taken.clone();
        std::thread::spawn(move || {
            let mut e = engine(48_000.0, 2, &Patch::default());
            e.set_telemetry(Some(ring));
            let mut seen = 0u32;
            let mut epoch = 0u16;
            let (mut l, mut r) = (vec![0.0f32; 256], vec![0.0f32; 256]);
            let noise = lcg_noise(1, 256, 0.5);
            let mut blocks = 0u64;
            let mut restores_taken = 0u32;
            let mut stale = 0u64;
            while !done.load(Ordering::Acquire) || !queue.is_empty() {
                if let Some((patch, tag)) = mailbox.take(&mut seen) {
                    e.load_patch(&patch);
                    params.set_all(&patch);
                    epoch = edit_epoch(tag);
                    restores_taken += 1;
                    // The patch taken is one whole post, never a mixture.
                    let n0 = patch.normalized(P::Erosion);
                    assert!(P::ALL.iter().all(|id| (patch.normalized(*id) - n0).abs() < 1e-9 || id.desc().is_stepped()), "torn restore");
                    restore_taken.store(tag, Ordering::Release);
                }
                while let Some(ev) = queue.peek() {
                    match edit_age(ev.epoch, epoch) {
                        EditAge::Ahead => break, // its restore has not arrived yet
                        EditAge::Stale => stale += 1,
                        EditAge::Current => {
                            if ev.kind == EditKind::Value {
                                e.set_param(ev.id, ev.value);
                            }
                        }
                    }
                    queue.pop();
                }
                l.copy_from_slice(&noise);
                r.copy_from_slice(&noise);
                let st = e.process(AudioBlock::StereoInPlace { left: &mut l, right: &mut r }, &[]);
                assert!(st.block_error.is_none());
                assert!(l.iter().chain(r.iter()).all(|v| v.is_finite() && v.abs() <= 8.0));
                meter.publish(&e.take_meter());
                blocks += 1;
            }
            (blocks, restores_taken, stale, *e.patch())
        })
    };

    let main = {
        let (mailbox, params, restores_posted) = (mailbox.clone(), params.clone(), restores_posted.clone());
        let restore_taken = restore_taken.clone();
        std::thread::spawn(move || {
            for i in 1..=RESTORES {
                let p = uniform((i % 11) as f64 / 10.0);
                // The main thread publishes the restored patch and posts it.
                mailbox.post(&p, i);
                restores_posted.store(i, Ordering::Release);
                // Queries never see NaN or out-of-range values.
                let snap = params.snapshot();
                for id in P::ALL {
                    let v = snap.get(id);
                    assert!(v.is_finite() && v >= id.desc().min && v <= id.desc().max);
                }
                // Every tenth restore waits (bounded) until the audio thread
                // has caught up, so restores land between blocks throughout
                // the run instead of all before the first one.
                if i % 10 == 0 {
                    let mut waited = 0u32;
                    while restore_taken.load(Ordering::Acquire) < i && waited < 2_000_000 {
                        std::thread::yield_now();
                        waited += 1;
                    }
                }
            }
        })
    };

    let editor = {
        let (queue, ring, meter, restores_posted) = (queue.clone(), ring.clone(), meter.clone(), restores_posted.clone());
        std::thread::spawn(move || {
            let mut last_frame = None;
            let mut frames = 0u64;
            let mut pushed = 0usize;
            let mut spins = 0u64;
            while pushed < EDITS {
                let epoch = edit_epoch(restores_posted.load(Ordering::Acquire));
                let ev = EditEvent {
                    kind: EditKind::Value,
                    id: P::ALL[pushed % PARAM_COUNT],
                    value: P::ALL[pushed % PARAM_COUNT].desc().default,
                    epoch,
                };
                if queue.push(ev) {
                    pushed += 1;
                } else {
                    std::thread::yield_now();
                }
                while let Some(f) = ring.pop() {
                    if let Some(prev) = last_frame {
                        assert!(f.frame_index > prev, "telemetry frames must go forward");
                    }
                    assert!(f.input.iter().chain(&f.output).all(|v| v.is_finite() && *v >= 0.0));
                    last_frame = Some(f.frame_index);
                    frames += 1;
                }
                let _ = meter.take();
                spins += 1;
                assert!(spins < 50_000_000, "the editor thread is not making progress");
            }
            frames
        })
    };

    main.join().unwrap();
    let frames = editor.join().unwrap();
    done.store(true, Ordering::Release);
    let (blocks, restores_taken, stale, final_patch) = audio.join().unwrap();
    assert!(blocks > 0 && restores_taken >= 20, "the audio thread ran ({blocks} blocks, {restores_taken} restores)");
    assert!(final_patch.is_canonical());
    println!("MUT-06 concurrency: {blocks} blocks, {restores_taken}/{RESTORES} restores taken (the rest superseded), {stale} stale edits dropped, {frames} telemetry frames read, {} dropped", ring.dropped());
}
