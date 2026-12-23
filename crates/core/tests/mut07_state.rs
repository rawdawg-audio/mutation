//! MUT-07: identity and state. The golden identities, strict atomic
//! validation as seen by an engine, loading on a running engine (history
//! continues, one coherent set), reset semantics, portability and replay.

mod common;

use common::*;
use mut_core::analysis::Rng;
use mut_core::engine::AudioBlock;
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::presets::FACTORY;
use mut_core::rt::{edit_age, edit_epoch, EditAge, EditEvent, EditKind, EditQueue, RestoreMailbox, SharedParams};
use mut_core::state::{
    canonical, state_from_bytes, state_to_bytes, Preset, StateError, MAX_STATE_BYTES, PRESET_EXTENSION, PRESET_KIND, STATE_KIND,
    STATE_VERSION,
};
use mut_core::TimedEvent;

const FS: f64 = 48000.0;

#[test]
fn golden_identities() {
    assert_eq!(mut_core::PRODUCT_NAME, "Mutation");
    assert_eq!(mut_core::CLAP_ID, "com.leo-aa88.mutation");
    assert_eq!(mut_core::VENDOR, "leo-aa88");
    assert_eq!(mut_core::VST3_PROCESSOR_CID, [0xCEEB768E, 0x753BEF14, 0x55CB6EBB, 0xE98DEA0F]);
    assert_eq!(mut_core::VST3_CONTROLLER_CID, [0x0C88D8EB, 0xC26B04EE, 0x3300AAF0, 0xF40AC3E6]);
    assert_ne!(mut_core::VST3_PROCESSOR_CID, mut_core::VST3_CONTROLLER_CID);
    assert_eq!((STATE_KIND, PRESET_KIND, STATE_VERSION, PRESET_EXTENSION), ("mutation-state", "mutation-preset", 1, "mutationpreset"));
    assert_eq!(MAX_STATE_BYTES, 64 * 1024);
    assert_eq!((mut_core::LATENCY_FRAMES, mut_core::TAIL_FRAMES), (2048, 512 * 512 + 3 * 2048));
    assert_eq!(PARAM_COUNT, 19);
    // The schema as one line per parameter: id, key, range, default.
    let schema: Vec<String> = DESCRIPTORS.iter().map(|d| format!("{} {} {} {} {}", d.id.id(), d.key, d.min, d.max, d.default)).collect();
    let golden = [
        "100 warp_mode 0 2 0",
        "101 warp_mix 0 1 0",
        "102 warp_shape -1 1 0",
        "103 pivot_hz 80 8000 1000",
        "104 replication 0 0.8 0",
        "105 interval_st 1 24 12",
        "106 diffusion 0 1 0",
        "107 radius_bins 1 12 4",
        "108 erosion 0 1 0",
        "109 density 0.05 0.95 0.5",
        "110 phase 0 1 0",
        "111 evolution_hz 0.02 4 0.2",
        "112 seed 0 65535 2026",
        "113 feedback 0 0.96 0",
        "114 drift_bins -8 8 0",
        "115 transient_protect 0 1 0.35",
        "116 mix 0 1 1",
        "117 wet_gain_db -36 12 0",
        "118 bypass 0 1 0",
    ];
    assert_eq!(schema, golden);
}

/// What an adapter does with a state document: parse completely, and only
/// then touch the engine.
fn try_load(e: &mut mut_core::Engine, bytes: &[u8]) -> Result<(), StateError> {
    let patch = state_from_bytes(bytes)?;
    e.load_patch(&patch);
    Ok(())
}

#[test]
fn a_rejected_document_changes_nothing_in_a_running_engine() {
    let current = worst_stack().with(P::Seed, 31337.0);
    let good = state_to_bytes(&Patch::default().with(P::Erosion, 0.4));
    let text = String::from_utf8(good.clone()).unwrap();
    let bad_documents: Vec<Vec<u8>> = vec![
        b"".to_vec(),
        b"{".to_vec(),
        text.as_bytes()[..text.len() / 2].to_vec(),
        format!("{text}trailing").into_bytes(),
        text.replace("mutation-state", "event-horizon-state").into_bytes(),
        text.replace("\"version\": 1", "\"version\": 2").into_bytes(),
        text.replace("\"erosion\": 0.4", "\"erosion\": 1.5").into_bytes(),
        text.replace("\"erosion\": 0.4", "\"erosion\": \"0.4\"").into_bytes(),
        text.replace("\"erosion\": 0.4,", "").into_bytes(),
        text.replace("\"erosion\": 0.4,", "\"erosion\": 0.4, \"erosion\": 0.5,").into_bytes(),
        text.replace("\"erosion\": 0.4,", "\"erosion\": 0.4, \"mystery\": 1,").into_bytes(),
        text.replace("\"seed\": 2026", "\"seed\": 2026.25").into_bytes(),
        text.replace("\"warp_mode\": 0", "\"warp_mode\": 7").into_bytes(),
        // A valid document padded past the limit: only its size is wrong.
        {
            let mut padded = good.clone();
            padded.resize(MAX_STATE_BYTES + 1, b' ');
            padded
        },
        vec![0xff; 100],
        Preset::new("A preset", "is not a state", &Patch::default()).unwrap().to_bytes(),
    ];
    let input = lcg_noise(401, 20 * H, 0.4);
    let mut reference = engine(FS, 1, &current);
    let want = run_mono(&mut reference, &input, 256);
    let mut e = engine(FS, 1, &current);
    let mut out = input.clone();
    for (i, chunk) in out.chunks_mut(256).enumerate() {
        // A bad document arrives before every block.
        let doc = &bad_documents[i % bad_documents.len()];
        assert!(try_load(&mut e, doc).is_err(), "document {} was accepted", i % bad_documents.len());
        assert_eq!(e.patch(), &canonical(&current));
        e.process(AudioBlock::MonoInPlace(chunk), &[]);
    }
    assert_eq!(out, want, "rejected documents must not disturb the audio either");
    // A good one is taken.
    assert!(try_load(&mut e, &good).is_ok());
    assert_eq!(e.patch().get(P::Erosion), 0.4);
}

#[test]
fn loading_on_a_running_engine_keeps_the_history_and_applies_one_coherent_set() {
    let input = lcg_noise(403, 60 * H, 0.4);
    let before = Patch::default().with(P::Feedback, 0.9).with(P::Phase, 0.5);
    let after = FACTORY.iter().find(|p| p.name == "Alien Orchestra").unwrap().patch();
    let at = 20 * H + 256; // a block boundary in the middle of a frame
                           // A: load_patch at the boundary.
    let mut a = engine(FS, 2, &before);
    let (mut la, mut ra) = (input.clone(), input.clone());
    a.process(AudioBlock::StereoInPlace { left: &mut la[..at], right: &mut ra[..at] }, &[]);
    let (pos, frames) = (a.position(), a.frames_done());
    a.load_patch(&after);
    assert_eq!((a.position(), a.frames_done()), (pos, frames), "a load is not a reset");
    assert_eq!(a.patch(), &after, "the whole patch is visible to queries at once");
    a.process(AudioBlock::StereoInPlace { left: &mut la[at..], right: &mut ra[at..] }, &[]);
    // B: the same 19 values as events at offset 0 of that block.
    let events: Vec<TimedEvent> = P::ALL.iter().map(|id| TimedEvent::new(0, *id, after.get(*id))).collect();
    let mut b = engine(FS, 2, &before);
    let (mut lb, mut rb) = (input.clone(), input.clone());
    b.process(AudioBlock::StereoInPlace { left: &mut lb[..at], right: &mut rb[..at] }, &[]);
    b.process(AudioBlock::StereoInPlace { left: &mut lb[at..], right: &mut rb[at..] }, &events);
    assert_eq!(la, lb);
    assert_eq!(ra, rb);
    // The delay line kept running: the output right after the load still
    // contains the input from before it (Mix glides, it does not jump).
    let dry = delayed(&input, N);
    let jump = (la[at] - la[at - 1]).abs();
    assert!(jump < 0.9, "no reset click at the load");
    assert!(la[at..at + 64].iter().zip(&dry[at..at + 64]).any(|(o, d)| o != d));
    // And it differs from a fresh engine started on the new patch.
    let mut fresh = engine(FS, 2, &after);
    let (lf, _) = run_stereo(&mut fresh, &input, &input, 512);
    assert_ne!(la[at..at + 4 * H], lf[at..at + 4 * H]);
}

#[test]
fn a_restore_supersedes_older_edits_and_later_automation_wins() {
    // The ordering rule the adapters implement with the core transports:
    // edits carry the restore generation they were made in.
    let queue = EditQueue::new(64);
    let mailbox = RestoreMailbox::default();
    let params = SharedParams::new(&Patch::default());
    let mut e = engine(FS, 1, &Patch::default());
    let mut seen = 0u32;
    let mut generation = 0u32;
    // An editor edit made before the restore...
    queue.push(EditEvent { kind: EditKind::Value, id: P::Erosion, value: 0.9, epoch: edit_epoch(generation) });
    // ...then the host loads a state (generation 1)...
    let restored = Patch::default().with(P::Erosion, 0.2).with(P::Feedback, 0.5).with(P::Seed, 5.0);
    generation += 1;
    params.set_all(&restored);
    mailbox.post(&restored, generation);
    // ...and an edit made after it.
    queue.push(EditEvent { kind: EditKind::Value, id: P::Feedback, value: 0.7, epoch: edit_epoch(generation) });
    // A save or a query between the load and the next block sees the restored patch.
    assert_eq!(state_from_bytes(&state_to_bytes(&params.snapshot())).unwrap(), restored);
    // The audio thread's block start.
    let mut current = edit_epoch(0);
    if let Some((patch, tag)) = mailbox.take(&mut seen) {
        e.load_patch(&patch);
        current = edit_epoch(tag);
    }
    let mut applied = Vec::new();
    while let Some(ev) = queue.pop() {
        match edit_age(ev.epoch, current) {
            EditAge::Current => {
                e.set_param(ev.id, ev.value);
                params.set(ev.id, ev.value);
                applied.push(ev.id);
            }
            EditAge::Stale => {}
            EditAge::Ahead => unreachable!(),
        }
    }
    assert_eq!(applied, vec![P::Feedback], "the edit from before the restore is dropped");
    // Host automation in the block comes last and wins.
    let mut buf = vec![0.1f32; 256];
    e.process(AudioBlock::MonoInPlace(&mut buf), &[TimedEvent::new(10, P::Erosion, 0.6)]);
    params.set(P::Erosion, 0.6);
    assert_eq!((e.patch().get(P::Erosion), e.patch().get(P::Feedback), e.patch().get(P::Seed)), (0.6, 0.7, 5.0));
    assert_eq!(params.snapshot(), *e.patch(), "what the host reads back is what the engine plays");
}

#[test]
fn reset_clears_every_history_and_keeps_the_patch() {
    let patch = worst_stack().with(P::Seed, 99.0).with(P::WarpMode, 2.0);
    let input = lcg_noise(407, 30 * H + 77, 0.5);
    let mut fresh = engine(FS, 2, &patch);
    let (want_l, want_r) = run_stereo(&mut fresh, &input, &input, 300);
    let mut e = engine(FS, 2, &patch);
    // Dirty every history: audio, automation, a mode fade in flight, a seed
    // glide, a bypass ramp, meters.
    let junk = lcg_noise(1, 7 * H + 13, 0.9);
    let events = [
        TimedEvent::new(100, P::Seed, 1.0),
        TimedEvent::new(200, P::WarpMode, 0.0),
        TimedEvent::new(300, P::Bypass, 1.0),
        TimedEvent::new(400, P::EvolutionHz, 4.0),
    ];
    let (mut l, mut r) = (junk.clone(), junk.clone());
    e.process(AudioBlock::StereoInPlace { left: &mut l, right: &mut r }, &events);
    // Put the patch back (reset keeps whatever the patch is) and reset.
    e.load_patch(&patch);
    e.reset();
    assert_eq!(e.patch(), &canonical(&patch), "reset does not change the patch");
    assert_eq!((e.position(), e.frames_done(), e.pattern_clock()), (0, 0, 0.0));
    assert!(e.is_quiet() && !e.is_smoothing());
    let m = e.take_meter();
    assert_eq!((m.invalid_samples, m.protected_samples, m.rejected_event_sets, m.input_peak), (0, 0, 0, [0.0, 0.0]));
    let (l, r) = run_stereo(&mut e, &input, &input, 300);
    assert_eq!(l, want_l, "after reset the engine replays exactly like a fresh one");
    assert_eq!(r, want_r);
    // Reset while a different patch is loaded keeps that one.
    e.load_patch(&Patch::default());
    e.reset();
    assert_eq!(e.patch(), &Patch::default());
}

#[test]
fn documents_are_portable_and_every_factory_preset_round_trips() {
    for p in FACTORY.iter() {
        let patch = p.patch();
        // State bytes are a pure function of the patch (no host, OS or
        // format in them) and reload to the same patch.
        let bytes = state_to_bytes(&patch);
        assert_eq!(bytes, state_to_bytes(&patch));
        assert!(bytes.is_ascii() && !bytes.contains(&b'\r'), "{}: LF-only ASCII", p.name);
        assert_eq!(state_from_bytes(&bytes).unwrap(), patch, "{}", p.name);
        let preset = Preset::new(p.name, p.description, &patch).unwrap();
        assert_eq!(Preset::from_bytes(&preset.to_bytes()).unwrap(), preset);
        // An engine prepared from the reloaded patch plays the same bits.
        let input = lcg_noise(11, 8 * H, 0.4);
        let mut a = engine(FS, 1, &patch);
        let mut b = engine(FS, 1, &state_from_bytes(&bytes).unwrap());
        assert_eq!(run_mono(&mut a, &input, 256), run_mono(&mut b, &input, 256), "{}", p.name);
    }
    // Random patches too, every float bit for bit.
    let mut r = Rng::new(77);
    for _ in 0..500 {
        let mut patch = Patch::default();
        for id in P::ALL {
            patch.set(id, id.desc().to_plain(r.unit()));
        }
        let back = state_from_bytes(&state_to_bytes(&patch)).unwrap();
        for i in 0..PARAM_COUNT {
            assert_eq!(back.0[i].to_bits(), patch.0[i].to_bits());
        }
    }
    // The document carries the patch and nothing else.
    let text = String::from_utf8(state_to_bytes(&Patch::default())).unwrap();
    for word in ["sample_rate", "latency", "clock", "memory", "window", "path", "meter"] {
        assert!(!text.contains(word), "the state must not contain `{word}`");
    }
}

#[test]
fn instances_are_isolated() {
    let a_in = lcg_noise(501, 30 * H, 0.5);
    let b_in = lcg_noise(502, 30 * H, 0.5);
    let pa = worst_stack();
    let pb = FACTORY[4].patch();
    let mut solo_a = engine(FS, 1, &pa);
    let want_a = run_mono(&mut solo_a, &a_in, 256);
    let mut solo_b = engine(44100.0, 1, &pb);
    let want_b = run_mono(&mut solo_b, &b_in, 100);
    // Interleaved, with resets, loads and automation on one of them.
    let mut a = engine(FS, 1, &pa);
    let mut b = engine(44100.0, 1, &pb);
    let mut third = engine(96000.0, 2, &Patch::default());
    let (mut oa, mut ob) = (a_in.clone(), b_in.clone());
    let (mut ia, mut ib) = (0usize, 0usize);
    let mut k = 0;
    while ia < oa.len() || ib < ob.len() {
        if ia < oa.len() {
            let end = (ia + 256).min(oa.len());
            a.process(AudioBlock::MonoInPlace(&mut oa[ia..end]), &[]);
            ia = end;
        }
        if ib < ob.len() {
            let end = (ib + 100).min(ob.len());
            b.process(AudioBlock::MonoInPlace(&mut ob[ib..end]), &[]);
            ib = end;
        }
        let (mut l, mut r) = (vec![0.7f32; 64], vec![-0.7f32; 64]);
        third.process(AudioBlock::StereoInPlace { left: &mut l, right: &mut r }, &[TimedEvent::new(0, P::Seed, (k % 100) as f64)]);
        if k % 7 == 0 {
            third.reset();
            third.load_patch(&worst_stack());
        }
        k += 1;
    }
    assert_eq!(oa, want_a);
    assert_eq!(ob, want_b);
}
