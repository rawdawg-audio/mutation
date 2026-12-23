//! MUT-07 / MUT-09 (concurrency) at the CLAP adapter: editor edits, editor
//! patch loads, host automation and state restores racing each other.
//!
//! The first group drives the adapter's own production functions
//! (`editor_port`, `drain_editor`, `Core::post_restore`, `apply_restore`)
//! with a real engine and real CLAP output event buffers. The second group
//! plays the editor port of an instance against the real `process` and
//! `flush` callbacks of the plugin's C function table (the statically
//! linked adapter, so the instance's core can be reached; see `common`).
//!
//! The rules under test (TDD sections 6 to 8): a patch load is newer than
//! every edit made before it; every gesture the host saw begin also ends; a
//! full queue is bounded, visible and never breaks a gesture; an editor edit
//! is not part of the host's transaction and survives a rejected set; a
//! patch the editor loads reaches the engine as one set at one block
//! boundary and the host is told on its main thread; a saved state is never
//! a mixture of two patches; whatever needs audio time while the plugin may
//! be asleep asks the host for it.
#![allow(clippy::unnecessary_mut_passed)] // host extension wrappers differ in which calls take `&mut`

mod common;

use clack_extensions::params::PluginParams;
use clack_host::events::io::{EventBuffer, OutputEventBuffer, TryPushError};
use clack_host::events::spaces::CoreEventSpace;
use clack_host::events::UnknownEvent;
use clack_host::prelude::{InputEvents, OutputEvents, ProcessStatus};
use common::*;
use mut_core::params::{ParamId as P, Patch, PARAM_COUNT};
use mut_core::presets::FACTORY;
use mut_core::state::{state_from_bytes, state_to_bytes};
use mut_core::Engine;
use mutation_clap::{
    apply_restore, drain_editor, editor_port, gather, main_thread_flush, publish_automation, settle_restore, Core, EventList, GIVE_UP_AFTER,
};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;

/// What the host received from one drain, in order.
#[derive(Debug, PartialEq, Clone, Copy)]
enum Out {
    Begin(P),
    Value(P, f64),
    End(P),
}

struct Rig {
    core: Arc<Core>,
    engine: Engine,
    seen: u32,
    generation: u32,
    renotify: [bool; PARAM_COUNT],
}

impl Rig {
    fn new() -> Rig {
        let core = Arc::new(Core::detached());
        let engine = engine_at(48_000.0, 2, &core.params.snapshot());
        Rig { core, engine, seen: 0, generation: 0, renotify: [false; PARAM_COUNT] }
    }

    /// One audio block's worth of the adapter's bookkeeping.
    fn block(&mut self) -> Vec<Out> {
        self.block_with(&mut EventBuffer::new())
    }

    fn block_with(&mut self, buffer: &mut EventBuffer) -> Vec<Out> {
        // The plugin's main-thread timer moves backlog entries into the
        // lock-free queue as room appears; here it runs once per block.
        self.core.pump_backlog();
        apply_restore(&self.core, &mut self.engine, &mut self.seen, &mut self.generation);
        drain_editor(&self.core, &mut self.engine, self.generation, &mut self.renotify, &mut OutputEvents::from_buffer(buffer));
        buffer
            .iter()
            .filter_map(|e| match e.as_core_event() {
                Some(CoreEventSpace::ParamGestureBegin(g)) => Some(Out::Begin(P::from_id(g.param_id().unwrap().get()).unwrap())),
                Some(CoreEventSpace::ParamGestureEnd(g)) => Some(Out::End(P::from_id(g.param_id().unwrap().get()).unwrap())),
                Some(CoreEventSpace::ParamValue(v)) => Some(Out::Value(P::from_id(v.param_id().unwrap().get()).unwrap(), v.value())),
                _ => None,
            })
            .collect()
    }

    fn engine_value(&self, id: P) -> f64 {
        self.engine.patch().get(id)
    }
}

fn well_formed(events: &[Out]) -> bool {
    let mut open: Option<P> = None;
    for e in events {
        match (*e, open) {
            (Out::Begin(id), None) => open = Some(id),
            (Out::Value(id, _), Some(o)) if id == o => {}
            (Out::End(id), Some(o)) if id == o => open = None,
            _ => return false,
        }
    }
    open.is_none()
}

#[test]
fn an_editor_gesture_reaches_the_engine_and_the_host_exactly_once() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.25);
    port.set(P::Mix, 0.5);
    port.end(P::Mix);
    // Visible to the host's `get_value` and to a state save at once, before any audio block.
    assert_eq!(rig.core.params.get(P::Mix), 0.5);
    assert_eq!(rig.engine_value(P::Mix), 1.0, "the engine has not run yet");
    let out = rig.block();
    assert_eq!(out, vec![Out::Begin(P::Mix), Out::Value(P::Mix, 0.25), Out::Value(P::Mix, 0.5), Out::End(P::Mix)]);
    assert_eq!(rig.engine_value(P::Mix), 0.5);
    assert!(rig.block().is_empty(), "delivered once, not again");
    // Values are exact plain values, and out-of-range ones are clamped on the way in.
    assert!(port.begin(P::PivotHz));
    port.set(P::PivotHz, 123.456_789_012_345);
    port.set(P::PivotHz, 99_999.0);
    port.set(P::PivotHz, f64::NAN);
    port.end(P::PivotHz);
    let out = rig.block();
    assert_eq!(
        out,
        vec![Out::Begin(P::PivotHz), Out::Value(P::PivotHz, 123.456_789_012_345), Out::Value(P::PivotHz, 8_000.0), Out::End(P::PivotHz)]
    );
    assert_eq!(rig.core.params.get(P::PivotHz), 8_000.0);
    // A choice edited from the editor arrives as a whole step, in the store, the engine and the report alike.
    assert!(port.begin(P::WarpMode));
    port.set(P::WarpMode, 1.6);
    port.end(P::WarpMode);
    assert_eq!(rig.core.params.get(P::WarpMode), 2.0);
    assert_eq!(rig.block(), vec![Out::Begin(P::WarpMode), Out::Value(P::WarpMode, 2.0), Out::End(P::WarpMode)]);
    assert_eq!(rig.engine_value(P::WarpMode), 2.0);
}

#[test]
fn an_edit_queued_before_a_restore_cannot_override_it() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    // The editor is in the middle of a drag; its values are still queued.
    assert!(port.begin(P::Diffusion));
    port.set(P::Diffusion, 0.80);
    port.set(P::Diffusion, 0.85);
    // The host restores a state (main thread) before the audio thread ran.
    let restored = Patch::default().with(P::Diffusion, 0.10).with(P::Feedback, 0.9);
    rig.core.post_restore(&restored);
    assert_eq!(rig.core.params.snapshot(), restored, "the host reads the restored patch at once");
    assert_eq!(port.restore_generation(), 1);
    // The editor (which has not noticed yet) ends its drag.
    port.end(P::Diffusion);
    let out = rig.block();
    assert_eq!(
        out,
        vec![Out::Begin(P::Diffusion), Out::End(P::Diffusion)],
        "the stale values are dropped; the gesture still opens and closes"
    );
    assert_eq!(*rig.engine.patch(), restored, "the engine holds the restored patch, untouched by the older edits");
    assert_eq!(rig.core.params.snapshot(), restored);
    // An edit made after the restore is newer and does apply.
    assert!(port.begin(P::Diffusion));
    port.set(P::Diffusion, 0.33);
    port.end(P::Diffusion);
    let out = rig.block();
    assert_eq!(out, vec![Out::Begin(P::Diffusion), Out::Value(P::Diffusion, 0.33), Out::End(P::Diffusion)]);
    assert_eq!(rig.engine_value(P::Diffusion), 0.33);
}

#[test]
fn an_edit_made_after_a_restore_waits_for_the_restore_to_arrive() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    let restored = Patch::default().with(P::Erosion, 0.9);
    rig.core.post_restore(&restored);
    // The user edits on top of the restored patch before the audio thread has taken it.
    assert!(port.begin(P::Erosion));
    port.set(P::Erosion, 0.5);
    port.end(P::Erosion);
    // Drain *without* taking the restore first (as if the mailbox read lost a race this block).
    let mut buffer = EventBuffer::new();
    drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut buffer));
    assert_eq!(buffer.len(), 0, "an edit from a newer generation is not applied to the older patch");
    assert_eq!(rig.engine_value(P::Erosion), 0.0);
    // Next block the restore arrives, then the edit lands on top of it.
    let out = rig.block();
    assert_eq!(out, vec![Out::Begin(P::Erosion), Out::Value(P::Erosion, 0.5), Out::End(P::Erosion)]);
    assert_eq!(rig.engine_value(P::Erosion), 0.5);
    assert_eq!(rig.core.params.get(P::Erosion), 0.5);
}

#[test]
fn many_restores_and_edits_interleaved_always_end_on_the_newest_writer() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    let mut expected = 1.0;
    for round in 0..400u32 {
        let from_editor = 0.05 + (round % 19) as f64 * 0.05;
        let from_state = 0.07 + (round % 17) as f64 * 0.05;
        match round % 5 {
            // edit, then restore: the restore wins
            0 => {
                assert!(port.begin(P::Mix));
                port.set(P::Mix, from_editor);
                port.end(P::Mix);
                rig.core.post_restore(&Patch::default().with(P::Mix, from_state));
                expected = from_state;
            }
            // restore, then edit: the edit wins
            1 => {
                rig.core.post_restore(&Patch::default().with(P::Mix, from_state));
                assert!(port.begin(P::Mix));
                port.set(P::Mix, from_editor);
                port.end(P::Mix);
                expected = from_editor;
            }
            // two restores back to back: the later one wins
            2 => {
                rig.core.post_restore(&Patch::default().with(P::Mix, from_editor));
                rig.core.post_restore(&Patch::default().with(P::Mix, from_state));
                expected = from_state;
            }
            // edit, then a patch the editor loads itself: the load wins, and is not a host restore
            3 => {
                assert!(port.begin(P::Mix));
                port.set(P::Mix, from_editor);
                port.end(P::Mix);
                let generation = port.restore_generation();
                assert!(port.load_patch(&Patch::default().with(P::Mix, from_state)));
                assert_eq!(port.restore_generation(), generation);
                expected = from_state;
            }
            // nothing but an audio block
            _ => {}
        }
        let out = rig.block();
        assert!(well_formed(&out), "round {round}: {out:?}");
        assert_eq!(rig.engine_value(P::Mix), expected, "round {round}: the engine");
        assert_eq!(rig.core.params.get(P::Mix), expected, "round {round}: what the host reads back");
    }
    assert!(rig.core.restores() > 300);
}

#[test]
fn a_queued_edit_is_never_stranded_however_many_patches_are_loaded_before_the_next_block() {
    // With a short generation tag an edit that waits across enough loads looks like one from the
    // future and blocks the queue behind it for ever. The tag is sixteen bits (32 767 loads
    // between two blocks before that could happen); a hundred, a thousand and thirty thousand
    // loads all leave the queue flowing.
    for loads in [33u32, 100, 1_000, 30_000] {
        let mut rig = Rig::new();
        let port = editor_port(&rig.core);
        assert!(port.begin(P::Mix));
        port.set(P::Mix, 0.2);
        port.end(P::Mix);
        for k in 0..loads {
            rig.core.post_restore(&Patch::default().with(P::Feedback, (k % 90) as f64 / 100.0));
        }
        assert!(port.begin(P::Density));
        port.set(P::Density, 0.7);
        port.end(P::Density);
        let out = rig.block();
        assert_eq!(
            out,
            vec![Out::Begin(P::Mix), Out::End(P::Mix), Out::Begin(P::Density), Out::Value(P::Density, 0.7), Out::End(P::Density)],
            "{loads} loads: the old edit is dropped, the new one applies, nothing waits"
        );
        assert_eq!((rig.engine_value(P::Mix), rig.engine_value(P::Density)), (1.0, 0.7));
        assert_eq!(rig.engine_value(P::Feedback), ((loads - 1) % 90) as f64 / 100.0, "the last load is the patch");
        assert!(rig.block().is_empty());
    }
}

#[test]
fn a_flood_of_edits_is_bounded_visible_and_never_breaks_a_gesture() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    // No audio block runs: 20 000 gestures on several parameters pile up.
    let ids = [P::Mix, P::Feedback, P::Diffusion, P::Erosion];
    let mut accepted = 0;
    for i in 0..20_000usize {
        let id = ids[i % ids.len()];
        if port.begin(id) {
            accepted += 1;
            port.set(id, id.desc().to_plain((i % 100) as f64 / 100.0));
            port.end(id);
        }
    }
    assert!(accepted > 1_000 && accepted < 20_000, "some gestures fit, the rest were refused: {accepted}");
    assert!(port.rejected_edits() > 0, "the refusals are counted for the editor to show");
    // Everything that was accepted comes out as whole gestures, in order, over as many blocks as it takes.
    let mut all = Vec::new();
    let mut blocks = 0;
    loop {
        let out = rig.block();
        if out.is_empty() {
            break;
        }
        all.extend(out);
        blocks += 1;
        assert!(blocks < 100, "the queue never emptied");
    }
    assert!(well_formed(&all), "a gesture was split or left open");
    assert_eq!(all.iter().filter(|e| matches!(e, Out::Begin(_))).count(), accepted, "every accepted gesture reached the host, no other");
    assert!(blocks > 1, "more than one block was needed: the lock-free queue is smaller than the backlog");
    // The editor works normally afterwards.
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.5);
    port.end(P::Mix);
    assert_eq!(rig.block(), vec![Out::Begin(P::Mix), Out::Value(P::Mix, 0.5), Out::End(P::Mix)]);
    assert_eq!(rig.engine_value(P::Mix), 0.5);
}

/// A host output list that takes `room` events and refuses the rest.
struct Limited {
    room: usize,
    taken: Vec<Out>,
}

impl OutputEventBuffer for Limited {
    fn try_push(&mut self, event: &UnknownEvent) -> Result<(), TryPushError> {
        if self.room == 0 {
            return Err(TryPushError::new());
        }
        self.room -= 1;
        let id = |raw: Option<clack_host::utils::ClapId>| P::from_id(raw.unwrap().get()).unwrap();
        match event.as_core_event() {
            Some(CoreEventSpace::ParamGestureBegin(g)) => self.taken.push(Out::Begin(id(g.param_id()))),
            Some(CoreEventSpace::ParamGestureEnd(g)) => self.taken.push(Out::End(id(g.param_id()))),
            Some(CoreEventSpace::ParamValue(v)) => self.taken.push(Out::Value(id(v.param_id()), v.value())),
            _ => {}
        }
        Ok(())
    }
}

#[test]
fn a_full_host_output_queue_delays_events_but_loses_none_and_keeps_their_order() {
    let edits = [(P::Mix, 0.5), (P::Feedback, 0.4), (P::Diffusion, 0.2)];
    let want: Vec<Out> = edits.iter().flat_map(|(id, v)| [Out::Begin(*id), Out::Value(*id, *v), Out::End(*id)]).collect();
    // `room` events are accepted per block, the rest refused: 0 for the
    // first blocks, then every pattern from one event per block upwards.
    for room in 1..=4usize {
        let mut rig = Rig::new();
        let port = editor_port(&rig.core);
        for (id, v) in edits {
            assert!(port.begin(id));
            port.set(id, v);
            port.end(id);
        }
        // What the host reads back is the edit, at once.
        assert_eq!(rig.core.params.get(P::Mix), 0.5);
        // The host's output list refuses everything: nothing is consumed and nothing is lost.
        for _ in 0..3 {
            let mut full = Limited { room: 0, taken: Vec::new() };
            drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut full));
            assert!(full.taken.is_empty());
        }
        let mut seen = Vec::new();
        for _ in 0..40 {
            let mut some = Limited { room, taken: Vec::new() };
            drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut some));
            seen.extend(some.taken);
        }
        assert_eq!(seen, want, "room for {room} per block: every gesture begins, carries its value and ends, in order");
        assert_eq!((rig.engine_value(P::Mix), rig.engine_value(P::Feedback), rig.engine_value(P::Diffusion)), (0.5, 0.4, 0.2));
        assert!(rig.renotify.iter().all(|r| !r), "nothing is owed to the host any more");
        assert!(rig.block().is_empty());
    }
}

#[test]
fn a_value_the_audio_thread_publishes_after_a_patch_was_posted_does_not_land_on_it() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    rig.block();
    // Block k is running: an edit of the old patch is in the queue. The main thread loads a state...
    assert!(port.begin(P::Feedback));
    port.set(P::Feedback, 0.3);
    port.end(P::Feedback);
    rig.core.pump_backlog();
    let restored = Patch::default().with(P::Feedback, 0.9);
    rig.core.post_restore(&restored);
    // ...and the audio thread, which has not taken it yet, drains its queue against the patch it
    // holds (generation 0). The edit is older than the posted patch: it is not played, not
    // reported (the host has just read the new patch and would be told a value it no longer has),
    // and the store keeps the new patch. The gesture still opens and closes.
    let mut buffer = EventBuffer::new();
    drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut buffer));
    let mut back = Returned::default();
    collect(&buffer, &mut back);
    assert_eq!((back.gestures, back.values), (vec![(true, P::Feedback), (false, P::Feedback)], vec![]));
    assert_eq!(rig.engine_value(P::Feedback), 0.0);
    assert_eq!(rig.core.params.snapshot(), restored, "the host reads the posted patch, not an edit that is older than it");
    // Block k+1 takes the restore.
    rig.block();
    assert_eq!(rig.engine_value(P::Feedback), 0.9);
    assert_eq!(rig.core.params.get(P::Feedback), 0.9, "what the host reads back and saves is what the engine plays");
}

#[test]
fn automation_of_a_patch_that_has_been_replaced_is_not_published_on_the_new_one() {
    let mut rig = Rig::new();
    let automation = |value: f64| {
        let mut wire = EventBuffer::new();
        wire.push(&param_event(0, P::Feedback.id(), value));
        wire.push(&param_event(7, P::Seed.id(), 12.6));
        let mut list = EventList::new();
        gather(&InputEvents::from_buffer(&wire), &mut list);
        list
    };
    // The audio thread publishes what the engine accepted, for the patch the engine holds.
    publish_automation(&rig.core, rig.generation, &automation(0.3));
    assert_eq!((rig.core.params.get(P::Feedback), rig.core.params.get(P::Seed)), (0.3, 13.0));
    // Block k is running with automation in it. The main thread loads a state before the block
    // has published: the block's values belong to the patch that has just been replaced.
    let restored = Patch::default().with(P::Feedback, 0.9);
    rig.core.post_restore(&restored);
    publish_automation(&rig.core, rig.generation, &automation(0.5));
    assert_eq!(rig.core.params.snapshot(), restored, "the store holds the loaded patch, whole");
    // Block k+1 takes the load; automation delivered from then on is later than it and wins.
    rig.block();
    assert_eq!(rig.generation, 1);
    publish_automation(&rig.core, rig.generation, &automation(0.6));
    assert_eq!(rig.core.params.snapshot(), restored.with(P::Feedback, 0.6).with(P::Seed, 13.0));
}

#[test]
fn a_restore_the_audio_thread_never_took_survives_deactivation() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    rig.block();
    // Block k is running and has already looked for a restore. The main
    // thread loads a state...
    rig.core.post_restore(&Patch::default().with(P::Feedback, 0.9));
    // ...a value of the old patch reaches the store after it all the same (the audio thread was
    // held up inside its write for longer than the loading thread waits for it)...
    rig.core.params.set(P::Feedback, 0.1);
    // ...and the user moves Density after the load.
    assert!(port.begin(P::Density));
    port.set(P::Density, 0.9);
    port.end(P::Density);
    // No further block: the host deactivates (the audio thread has stopped).
    settle_restore(&rig.core, &mut rig.seen);
    assert_eq!(rig.core.params.get(P::Feedback), 0.9, "the restore is what the host reads back, not the older value");
    // While inactive the host flushes: the edit made after the restore is reported and stands.
    let mut out = EventBuffer::new();
    main_thread_flush(&rig.core, &InputEvents::from_buffer(&EventBuffer::new()), &mut OutputEvents::from_buffer(&mut out));
    assert_eq!(out.len(), 3, "begin, value, end");
    assert_eq!(rig.core.params.get(P::Density), 0.9, "the edit made after the restore is newer than it");
    // Activation builds the engine from the store: the restored patch with the later edit.
    let engine = engine_at(48_000.0, 2, &rig.core.params.snapshot());
    assert_eq!((engine.patch().get(P::Feedback), engine.patch().get(P::Density)), (0.9, 0.9));
}

#[test]
fn a_host_that_keeps_refusing_reports_does_not_hold_back_the_edits() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    let edits = [(P::Mix, 0.5), (P::Feedback, 0.4), (P::Diffusion, 0.2)];
    for (id, v) in edits {
        assert!(port.begin(id));
        port.set(id, v);
        port.end(id);
    }
    // The host refuses every output event, for good. After at most 16 blocks
    // per stuck report (about 85 ms at 48 kHz and 256 frames), the edits flow.
    const { assert!(GIVE_UP_AFTER <= 16, "the stall a refusing host can cause is bounded") };
    for _ in 0..48 {
        let mut none = Limited { room: 0, taken: Vec::new() };
        drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut none));
    }
    for (id, v) in edits {
        assert_eq!(rig.engine_value(id), v, "{id:?}: the engine plays the edit");
        assert_eq!(rig.core.params.get(id), v, "{id:?}: and the host reads back what it plays");
    }
    assert_eq!(port.refused_reports(), 6, "the three gestures' begin and end reports were dropped, and counted");
    // When the host takes events again the values it missed are reported, and new gestures are whole.
    assert!(port.begin(P::Density));
    port.set(P::Density, 0.7);
    port.end(P::Density);
    let seen = rig.block();
    assert!(seen.contains(&Out::Value(P::Mix, 0.5)) && seen.contains(&Out::Value(P::Feedback, 0.4)));
    assert!(seen.ends_with(&[Out::Begin(P::Density), Out::Value(P::Density, 0.7), Out::End(P::Density)]), "{seen:?}");
    assert_eq!(port.refused_reports(), 6);
}

#[test]
fn a_host_that_refuses_for_a_while_still_gets_every_gesture() {
    // Up to GIVE_UP_AFTER - 1 refused attempts in a row lose nothing.
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.5);
    port.end(P::Mix);
    for _ in 0..GIVE_UP_AFTER - 1 {
        let mut none = Limited { room: 0, taken: Vec::new() };
        drain_editor(&rig.core, &mut rig.engine, rig.generation, &mut rig.renotify, &mut OutputEvents::from_buffer(&mut none));
    }
    assert_eq!(rig.block(), vec![Out::Begin(P::Mix), Out::Value(P::Mix, 0.5), Out::End(P::Mix)]);
    assert_eq!(port.refused_reports(), 0);
}

#[test]
fn a_value_the_full_backlog_refuses_is_not_published_either() {
    let rig = Rig::new();
    let port = editor_port(&rig.core);
    let before = rig.core.params.get(P::Mix);
    assert!(port.begin(P::Mix));
    // Nobody drains: fill the backlog with other gestures until it refuses.
    let mut rounds = 0;
    while port.rejected_edits() == 0 {
        for id in P::ALL {
            if id != P::Mix && port.begin(id) {
                port.set(id, id.desc().min);
                port.end(id);
            }
        }
        rounds += 1;
        assert!(rounds < 100_000, "the backlog never filled");
    }
    let refused = port.rejected_edits();
    port.set(P::Mix, 0.29);
    assert!(port.rejected_edits() > refused, "the value was expected to be refused by the full backlog");
    assert_eq!(rig.core.params.get(P::Mix), before, "a refused edit must not be what the host reads back");
    // The gesture that was begun can still be ended.
    port.end(P::Mix);
}

#[test]
fn an_editor_patch_load_is_refused_whole_when_it_cannot_be_taken() {
    let mut rig = Rig::new();
    let port = editor_port(&rig.core);
    let preset = FACTORY[5].patch();
    assert_ne!(preset, Patch::default());
    // Not canonical: a fractional seed, a value outside its range, a NaN. Nothing changes.
    let mut fractional = preset;
    fractional.0[P::Seed.index()] = 12.5;
    let mut outside = preset;
    outside.0[P::Feedback.index()] = 0.97;
    let mut nan = preset;
    nan.0[P::Mix.index()] = f64::NAN;
    for bad in [fractional, outside, nan] {
        assert!(!port.load_patch(&bad));
        assert_eq!(rig.core.params.snapshot(), Patch::default());
        assert_eq!(rig.core.restores(), 0, "a refused load is not a new generation");
    }
    // While a gesture the editor began is open: refused, and the gesture goes on normally.
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.4);
    assert!(!port.load_patch(&preset), "no patch load in the middle of a drag");
    assert_eq!(rig.core.params.snapshot(), Patch::default().with(P::Mix, 0.4));
    port.end(P::Mix);
    assert_eq!(rig.block(), vec![Out::Begin(P::Mix), Out::Value(P::Mix, 0.4), Out::End(P::Mix)]);
    // With no gesture open it is taken: the store at once, the engine at the next block, as one set.
    assert!(port.load_patch(&preset));
    assert_eq!(rig.core.params.snapshot(), preset);
    assert_eq!(*rig.engine.patch(), Patch::default().with(P::Mix, 0.4), "the engine has not run yet");
    assert!(rig.block().is_empty(), "a patch load is not reported as parameter events");
    assert_eq!(*rig.engine.patch(), preset);
    assert_eq!((rig.core.restores(), port.restore_generation()), (1, 0), "a generation for the queue, not a host restore for the editor");
}

#[test]
fn editor_threads_and_restores_running_concurrently_stay_consistent() {
    // A real second thread plays the editor while this thread plays the
    // host main thread (restores) and the audio thread (blocks).
    let mut rig = Rig::new();
    let core = rig.core.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let made = Arc::new(AtomicU64::new(0));
    let editor = {
        let (stop, made) = (stop.clone(), made.clone());
        std::thread::spawn(move || {
            let port = editor_port(&core);
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                if port.begin(P::Mix) {
                    port.set(P::Mix, (n % 100) as f64 * 0.01);
                    port.end(P::Mix);
                }
                // Now and then the editor loads a whole patch instead (never inside its own gesture).
                if n % 50 == 49 {
                    assert!(port.load_patch(&Patch::default().with(P::Mix, 0.123).with(P::Erosion, 0.5)));
                }
                n += 1;
                made.store(n, Ordering::Relaxed);
                if n % 64 == 0 {
                    std::thread::yield_now();
                }
            }
            n
        })
    };
    // The two threads have to overlap: wait until the editor is editing.
    while made.load(Ordering::Relaxed) == 0 {
        std::thread::yield_now();
    }
    let mut all = Vec::new();
    // At least 3000 blocks, and on until the editor thread has made a few hundred gestures: on a
    // machine with few cores (a CI runner) it gets little time while this thread runs blocks, and
    // a fixed number of rounds says nothing about how much the two overlapped.
    let mut round = 0u32;
    while round < 3_000 || (made.load(Ordering::Relaxed) < 500 && round < 2_000_000) {
        round += 1;
        if round % 64 == 0 {
            std::thread::yield_now();
        }
        if round % 7 == 0 {
            rig.core.post_restore(&Patch::default().with(P::Mix, 0.6 + (round % 4) as f64 * 0.1));
        }
        all.extend(rig.block());
        // After every block the engine and the published value are each a valid mix.
        let (engine, shown) = (rig.engine_value(P::Mix), rig.core.params.get(P::Mix));
        assert!((0.0..=1.0).contains(&engine) && (0.0..=1.0).contains(&shown));
    }
    stop.store(true, Ordering::Relaxed);
    let edits = editor.join().unwrap();
    // Drain what is left; once everything is quiet the engine and the host-visible patch agree.
    for _ in 0..100 {
        all.extend(rig.block());
    }
    assert!(well_formed(&all), "gestures were torn by the race");
    assert_eq!(*rig.engine.patch(), rig.core.params.snapshot(), "engine and host-visible patch agree at rest");
    assert!(edits >= 500, "the editor thread really ran ({edits} gestures in {round} blocks)");
}

// ---- The editor port against the real callbacks ---------------------------

#[test]
fn a_patch_the_editor_loads_is_one_set_at_one_block_boundary_and_the_host_is_told_on_its_main_thread() {
    let (mut inst, core) = instantiate_static();
    let port = editor_port(&core);
    let first = worst();
    set_patch(&mut inst, &first);
    assert_eq!(port.restore_generation(), 1, "the host's load is a restore to the editor");
    let mut proc_ = start(&mut inst, 256);
    assert_eq!(port.sample_rate(), Some(FS), "the editor knows the rate it draws frequencies for");
    let input = test_input(2, 12_288);
    let part = |from: usize, to: usize| -> Channels { input.iter().map(|c| c[from..to].to_vec()).collect() };
    let (a, _) = run(&mut proc_, &part(0, 4_096), &[], &[256], Wiring::InPlace);
    // The user picks a preset in the editor. That is the editor's thread, not the host's main thread.
    let preset =
        FACTORY.iter().map(|p| p.patch()).find(|p| p.get(P::Feedback) > 0.0 && p.get(P::WarpMode) != 0.0).unwrap_or(FACTORY[3].patch());
    let (rescans, dirty, callbacks, processes) = (
        inst.counters.get(&inst.counters.rescans),
        inst.counters.get(&inst.counters.dirty),
        inst.counters.get(&inst.counters.callbacks),
        inst.counters.get(&inst.counters.processes),
    );
    let loaded = {
        let port = port.clone();
        std::thread::spawn(move || port.load_patch(&preset)).join().unwrap()
    };
    assert!(loaded);
    assert_eq!(values_of(&mut inst), preset, "the host reads the preset at once");
    assert_eq!(state_from_bytes(&save_state(&mut inst)).unwrap(), preset, "and saves it");
    assert_eq!(port.restore_generation(), 1, "the editor's own load is not a host restore: it keeps its picture");
    // The port only queued: no host function at all was called from inside `load_patch`.
    assert_eq!(
        (inst.counters.get(&inst.counters.callbacks), inst.counters.get(&inst.counters.processes)),
        (callbacks, processes),
        "a port method must not call the host; that belongs in frame_done"
    );
    // The editor finishes its frame (still its own thread): now the host is asked.
    {
        let port = port.clone();
        std::thread::spawn(move || port.frame_done()).join().unwrap();
    }
    // Nothing that belongs to the main thread was called from the editor's thread: only the two
    // thread-safe requests.
    assert_eq!((inst.counters.get(&inst.counters.rescans), inst.counters.get(&inst.counters.dirty)), (rescans, dirty));
    assert!(inst.counters.get(&inst.counters.callbacks) > callbacks, "the plugin asks for its main thread");
    assert_eq!(inst.counters.get(&inst.counters.processes), processes + 1, "and to be processed, should it be asleep");
    // The host answers on its main thread: the values changed (not as automation) and the project is dirty. Once.
    inst.plugin.call_on_main_thread_callback();
    assert_eq!((inst.counters.get(&inst.counters.rescans), inst.counters.get(&inst.counters.dirty)), (rescans + 1, dirty + 1));
    inst.plugin.call_on_main_thread_callback();
    assert_eq!((inst.counters.get(&inst.counters.rescans), inst.counters.get(&inst.counters.dirty)), (rescans + 1, dirty + 1));
    assert_eq!(inst.counters.get(&inst.counters.off_thread), 0, "rescan and mark_dirty came from the main thread");
    // The engine takes it at the next block boundary, as one set, with its history; automation after it wins.
    let later = [ev(64, P::Mix, 0.75)];
    let (b, back) = run(&mut proc_, &part(4_096, 12_288), &later, &[256], Wiring::InPlace);
    assert!(back.values.is_empty() && back.gestures.is_empty(), "a patch load is not reported as parameter events: {back:?}");
    let mut engine = engine_at(FS, 2, &first);
    let want_a = reference_into(&mut engine, &part(0, 4_096), &[], &[512]);
    engine.load_patch(&preset);
    let want_b = reference_into(&mut engine, &part(4_096, 12_288), &later, &[512]);
    assert!(bit_equal(&a, &want_a));
    assert!(bit_equal(&b, &want_b), "the editor's load: {:?}", first_difference(&b, &want_b));
    assert_eq!(values_of(&mut inst), preset.with(P::Mix, 0.75));
    inst.plugin.deactivate(proc_.stop_processing());
    assert_eq!(port.sample_rate(), None, "not active: no rate");

    // Inactive: the load is the patch the next activation plays, and the host is told the same way.
    let other = FACTORY[2].patch();
    assert!(port.load_patch(&other));
    assert_eq!(values_of(&mut inst), other);
    inst.plugin.call_on_main_thread_callback();
    assert_eq!((inst.counters.get(&inst.counters.rescans), inst.counters.get(&inst.counters.dirty)), (rescans + 2, dirty + 2));
    let mut proc_ = start(&mut inst, 256);
    let (out, _) = run(&mut proc_, &part(0, 4_096), &[], &[256], Wiring::InPlace);
    assert!(bit_equal(&out, &reference(&other, &part(0, 4_096), &[])));
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn a_saved_state_is_never_a_mixture_while_patches_are_loaded_and_automation_runs() {
    // Three real threads: the audio thread processes blocks with automation of one parameter, the
    // editor loads two very different patches in turn, and this (the main) thread loads a third
    // and saves all the time. Whatever a save catches is one of the three patches, whole, with at
    // most the automated parameter changed: never some values of one and some of another.
    let (mut inst, core) = instantiate_static();
    let port = editor_port(&core);
    let low = Patch(std::array::from_fn(|i| P::ALL[i].desc().min));
    let high = Patch(std::array::from_fn(|i| P::ALL[i].desc().max));
    let mid = worst().with(P::Seed, 777.0).with(P::PivotHz, 440.0);
    assert!(low.is_canonical() && high.is_canonical() && mid.is_canonical());
    let mut proc_ = start(&mut inst, 64);
    let stop = Arc::new(AtomicBool::new(false));
    let blocks = Arc::new(AtomicU64::new(0));
    let audio = {
        let (stop, blocks) = (stop.clone(), blocks.clone());
        std::thread::spawn(move || {
            let input = test_input(2, 64);
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                let mut wire = EventBuffer::new();
                for at in [0u32, 13, 40] {
                    wire.push(&param_event(at, P::Mix.id(), ((n + at as u64) % 100) as f64 / 100.0));
                }
                let (_, status, _) = call(&mut proc_, &input, Wiring::InPlace, &wire, &mut EventBuffer::new());
                assert!(status.is_ok());
                n += 1;
                blocks.store(n, Ordering::Relaxed);
            }
            proc_
        })
    };
    let loads = Arc::new(AtomicU64::new(0));
    let editor = {
        let (stop, loads, port) = (stop.clone(), loads.clone(), port.clone());
        std::thread::spawn(move || {
            let mut n = 0u64;
            while !stop.load(Ordering::Relaxed) {
                assert!(port.load_patch(if n % 2 == 0 { &low } else { &high }));
                n += 1;
                loads.store(n, Ordering::Relaxed);
                if n % 16 == 0 {
                    std::thread::yield_now();
                }
            }
        })
    };
    let whole = |saved: &Patch| [low, high, mid].iter().any(|p| P::ALL.iter().all(|id| *id == P::Mix || saved.get(*id) == p.get(*id)));
    let mut saves = 0u64;
    let started = std::time::Instant::now();
    while (saves < 4_000 || blocks.load(Ordering::Relaxed) < 2_000 || loads.load(Ordering::Relaxed) < 2_000)
        && started.elapsed() < std::time::Duration::from_secs(60)
    {
        if saves % 5 == 0 {
            assert!(load_state(&mut inst, &state_to_bytes(&mid)));
        }
        let saved = state_from_bytes(&save_state(&mut inst)).expect("a saved state is a valid document");
        assert!(whole(&saved), "save {saves}: a mixture of patches was saved: {saved:?}");
        saves += 1;
    }
    stop.store(true, Ordering::Relaxed);
    editor.join().unwrap();
    let mut proc_ = audio.join().unwrap();
    assert!(
        blocks.load(Ordering::Relaxed) >= 2_000 && loads.load(Ordering::Relaxed) >= 2_000,
        "the three threads really overlapped: {saves} saves, {} blocks, {} editor loads",
        blocks.load(Ordering::Relaxed),
        loads.load(Ordering::Relaxed)
    );
    // At rest: one more block takes the last load; then store, engine and a save agree.
    let (_, status, _) = call(&mut proc_, &silence(2, 64), Wiring::InPlace, &EventBuffer::new(), &mut EventBuffer::new());
    assert!(status.is_ok());
    let shown = values_of(&mut inst);
    assert!(whole(&shown), "at rest the patch is the last one loaded, whole: {shown:?}");
    assert_eq!(state_from_bytes(&save_state(&mut inst)).unwrap(), shown);
    inst.plugin.call_on_main_thread_callback();
    assert_eq!(inst.counters.get(&inst.counters.off_thread), 0, "no main-thread host function was called from another thread");
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn an_editor_edit_wakes_a_sleeping_plugin_and_survives_a_rejected_event_set() {
    let (mut inst, core) = instantiate_static();
    let port = editor_port(&core);
    let mut proc_ = start(&mut inst, 256);
    let quiet = silence(2, 256);
    // Idle from the start: the plugin tells the host it may stop calling.
    let (_, status, _) = call(&mut proc_, &quiet, Wiring::InPlace, &EventBuffer::new(), &mut EventBuffer::new());
    assert_eq!(status, Ok(ProcessStatus::Sleep));
    assert_eq!(core.sleeps(), 1);
    let blocks = core.blocks_processed();
    // The host stops calling `process`. The user turns a knob.
    let (callbacks, flushes, processes) = (
        inst.counters.get(&inst.counters.callbacks),
        inst.counters.get(&inst.counters.flushes),
        inst.counters.get(&inst.counters.processes),
    );
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.3);
    port.end(P::Mix);
    assert_eq!(values_of(&mut inst).get(P::Mix), 0.3, "the host reads the edit back at once");
    assert_eq!(inst.counters.get(&inst.counters.callbacks), callbacks, "a port method must not call the host; that belongs in frame_done");
    // The editor finishes its frame: now the host is asked.
    port.frame_done();
    assert!(
        inst.counters.get(&inst.counters.callbacks) > callbacks,
        "no audio block is taking the edits: the plugin asks for its main thread"
    );
    // A frame in which the editor queued nothing asks for nothing.
    let asked = inst.counters.get(&inst.counters.callbacks);
    port.frame_done();
    assert_eq!(inst.counters.get(&inst.counters.callbacks), asked);
    // The host answers on its main thread; the plugin asks for a flush there.
    inst.plugin.call_on_main_thread_callback();
    assert!(inst.counters.get(&inst.counters.flushes) > flushes, "with edits waiting and no audio running, a flush is requested");
    assert_eq!(core.blocks_processed(), blocks, "no process call happened in between");
    // The host flushes on the audio thread (the plugin is active): the gesture is reported whole, exactly once.
    let mut out = EventBuffer::new();
    {
        let mut handle = proc_.plugin_handle();
        let params = handle.get_extension::<PluginParams>().unwrap();
        params.flush_active(&mut handle, &InputEvents::from_buffer(&EventBuffer::new()), &mut OutputEvents::from_buffer(&mut out));
    }
    let mut back = Returned::default();
    collect(&out, &mut back);
    assert_eq!(back.gestures, vec![(true, P::Mix), (false, P::Mix)]);
    assert_eq!(back.values, vec![(P::Mix, 0.3)]);
    // No time passes in a flush and Mix now glides: the plugin asks to be processed.
    assert!(inst.counters.get(&inst.counters.processes) > processes, "the flushed edit needs audio time: request_process");
    // Processed again, it stays awake while the control glides and then sleeps again.
    let (heard, back) = run(&mut proc_, &silence(2, 24_000), &[], &[256], Wiring::InPlace);
    assert!(silent(&heard));
    assert_eq!(back.statuses[0].1, ProcessStatus::Continue);
    assert_eq!(back.statuses.last().unwrap().1, ProcessStatus::Sleep);
    assert!(back.values.is_empty() && back.gestures.is_empty(), "reported once, not again");

    // An editor edit is not part of the host's transaction: a set the engine rejects
    // discards the host's values and keeps the editor's.
    assert!(port.begin(P::Diffusion));
    port.set(P::Diffusion, 0.9);
    port.end(P::Diffusion);
    let mut wire = EventBuffer::new();
    wire.push(&param_event(20, P::Erosion.id(), 0.7));
    wire.push(&param_event(10, P::Mix.id(), 0.5)); // out of order
    let rejected = core.rejected_calls();
    let mut out = EventBuffer::new();
    let input = test_input(2, 4_096);
    let first: Channels = input.iter().map(|c| c[..256].to_vec()).collect();
    let (a, status, _) = call(&mut proc_, &first, Wiring::InPlace, &wire, &mut out);
    assert_eq!(status, Ok(ProcessStatus::Continue));
    assert_eq!(core.rejected_calls(), rejected + 1);
    let mut back = Returned::default();
    collect(&out, &mut back);
    assert_eq!(
        back.gestures,
        vec![(true, P::Diffusion), (false, P::Diffusion)],
        "the editor's gesture is reported in the rejected call too"
    );
    assert_eq!(back.values, vec![(P::Diffusion, 0.9)]);
    let v = values_of(&mut inst);
    assert_eq!(
        (v.get(P::Diffusion), v.get(P::Erosion), v.get(P::Mix)),
        (0.9, 0.0, 0.3),
        "the edit stands; the host's values were discarded"
    );
    // And the engine plays exactly that: the audio of the rejected call and after it is the
    // engine's, on the same history, with Diffusion 0.9 arriving at that call's first frame and
    // nothing else.
    let rest: Channels = input.iter().map(|c| c[256..].to_vec()).collect();
    let (b, _) = run(&mut proc_, &rest, &[], &[256], Wiring::InPlace);
    let got: Channels = a.iter().zip(b.iter()).map(|(x, y)| [x.as_slice(), y.as_slice()].concat()).collect();
    let mut engine = engine_at(FS, 2, &Patch::default());
    reference_into(&mut engine, &silence(2, 256), &[], &[256]);
    reference_into(&mut engine, &silence(2, 24_000), &[ev(0, P::Mix, 0.3)], &[256]);
    let want = reference_into(&mut engine, &input, &[ev(0, P::Diffusion, 0.9)], &[256]);
    assert!(bit_equal(&got, &want), "{:?}", first_difference(&got, &want));
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn deactivation_settles_a_load_that_no_block_took() {
    let (mut inst, core) = instantiate_static();
    let mut proc_ = start(&mut inst, 256);
    let input = test_input(2, 2_048);
    run(&mut proc_, &input, &[], &[256], Wiring::InPlace);
    // The host loads a state and stops processing before another block runs; a value of the old
    // patch reaches the store after the load all the same (see the test of `settle_restore`).
    let restored = worst().with(P::Feedback, 0.9);
    assert!(load_state(&mut inst, &state_to_bytes(&restored)));
    core.params.set(P::Feedback, 0.1);
    inst.plugin.deactivate(proc_.stop_processing());
    assert_eq!(values_of(&mut inst), restored, "deactivation republishes the load the audio thread never took");
    assert_eq!(state_from_bytes(&save_state(&mut inst)).unwrap(), restored);
    // And the next activation plays it.
    let mut proc_ = start(&mut inst, 256);
    let (out, _) = run(&mut proc_, &input, &[], &[256], Wiring::InPlace);
    assert!(bit_equal(&out, &reference(&restored, &input, &[])));
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn the_plugin_does_not_go_to_sleep_on_an_edit_the_host_has_not_taken() {
    let (mut inst, core) = instantiate_static();
    let port = editor_port(&core);
    let mut proc_ = start(&mut inst, 256);
    // One silent block with the given output event list (in place).
    let mut silent_block = |out: &mut OutputEvents| -> ProcessStatus {
        let mut data = silence(2, 256);
        let mut table: Vec<*mut f32> = data.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let io = PortSpec { data32: table.as_mut_ptr(), data64: std::ptr::null_mut(), channels: 2 };
        // SAFETY: both channels are 256 samples long.
        let (status, _) = unsafe {
            with_ports(Some(io), Some(io), 256, |inputs, outputs| proc_.process(inputs, outputs, &InputEvents::empty(), out, None, None))
        };
        assert!(silent(&data));
        status.expect("process")
    };
    assert_eq!(silent_block(&mut OutputEvents::void()), ProcessStatus::Sleep, "at rest");
    // The user edits; the host's output list is full for a while. The edit cannot be applied
    // yet (its gesture begin has to reach the host first), nothing sounds and nothing moves:
    // everything but the waiting edit says "sleep". The plugin stays awake for it.
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.5);
    port.end(P::Mix);
    for _ in 0..3 {
        let mut full = Limited { room: 0, taken: Vec::new() };
        assert_eq!(silent_block(&mut OutputEvents::from_buffer(&mut full)), ProcessStatus::Continue, "an edit is waiting for the host");
        assert!(full.taken.is_empty());
    }
    // The host takes events again: the gesture arrives whole, the value glides, then rest.
    let mut some = Limited { room: 16, taken: Vec::new() };
    assert_eq!(silent_block(&mut OutputEvents::from_buffer(&mut some)), ProcessStatus::Continue);
    assert_eq!(some.taken, vec![Out::Begin(P::Mix), Out::Value(P::Mix, 0.5), Out::End(P::Mix)]);
    let mut last = ProcessStatus::Continue;
    for _ in 0..200 {
        last = silent_block(&mut OutputEvents::void());
    }
    assert_eq!(last, ProcessStatus::Sleep);
    assert_eq!(values_of(&mut inst).get(P::Mix), 0.5);
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn the_telemetry_and_the_meter_the_editor_reads_are_the_plugin_s_real_frames() {
    let (mut inst, core) = instantiate_static();
    let port = editor_port(&core);
    let telemetry = port.telemetry().expect("the adapter gives the editor its telemetry");
    assert!(!telemetry.is_enabled(), "nothing is published while no editor is open");
    assert_eq!(telemetry.capacity(), 64);
    assert_eq!(port.sample_rate(), None);
    set_patch(&mut inst, &worst());
    let mut proc_ = start(&mut inst, 512);
    let input = test_input(2, 16 * 512);
    let piece = |k: usize| -> Channels { input.iter().map(|c| c[k * 512..(k + 1) * 512].to_vec()).collect() };
    let none = EventBuffer::new();
    let (_, status, _) = call(&mut proc_, &piece(0), Wiring::InPlace, &none, &mut EventBuffer::new());
    assert!(status.is_ok());
    assert!(telemetry.pop().is_none(), "closed editor: nothing published");
    let _ = port.meter();
    // The editor opens.
    telemetry.set_enabled(true);
    let mut frames = Vec::new();
    for k in 1..9 {
        let (out, status, _) = call(&mut proc_, &piece(k), Wiring::InPlace, &none, &mut EventBuffer::new());
        assert!(status.is_ok());
        // The meter is the block's real level: the input that went in, the output that came out.
        let (meter, seq) = port.meter().expect("a meter path").expect("a complete reading");
        assert_eq!(seq, k as u32 + 1, "one publish per block");
        for c in 0..2 {
            let level = |x: &[f32]| x.iter().fold(0.0f32, |m, v| m.max(v.abs()));
            assert_eq!(meter.input_peak[c], level(&piece(k)[c]), "block {k}, channel {c}: input peak");
            assert_eq!(meter.output_peak[c], level(&out[c]), "block {k}, channel {c}: output peak");
        }
        assert!(!meter.quiet && meter.tail_frames_left > 0);
        while let Some(frame) = telemetry.pop() {
            frames.push(frame);
        }
    }
    // One spectral frame per 512 frames of audio, in order, without a gap, made of the sound that went through.
    assert_eq!(frames.len(), 8);
    assert!(frames.windows(2).all(|w| w[1].frame_index == w[0].frame_index + 1), "consecutive frames");
    assert_eq!(frames[0].frame_index, 1, "the first frame after the editor opened");
    assert!(frames.iter().all(|f| f.input.iter().any(|v| *v > 0.0) && f.input_norm > 0.0), "the input spectrum is the input");
    assert!(
        frames[4..].iter().all(|f| f.output.iter().any(|v| *v > 0.0) && f.feedback_norm > 0.0),
        "the output spectrum and the feedback memory are alive"
    );
    assert!(frames.iter().all(|f| f.mask.iter().all(|m| (0.0..=1.0).contains(m))), "the mask is the engine's erosion gains");
    assert_eq!(telemetry.dropped(), 0);
    inst.plugin.deactivate(proc_.stop_processing());

    // Audio is the same with the editor open or closed (telemetry on or off, drained or full).
    let long = test_input(2, 48_000);
    let events = dense_automation(48_000, 4);
    let render = |enabled: bool, drain: bool| -> Channels {
        let (mut inst, core) = instantiate_static();
        let port = editor_port(&core);
        port.telemetry().unwrap().set_enabled(enabled);
        set_patch(&mut inst, &worst());
        let mut proc_ = start(&mut inst, 512);
        let mut out: Channels = vec![Vec::new(); 2];
        let mut next = 0;
        for pos in (0..48_000).step_by(480) {
            let wire = wire(&events, &mut next, pos, 480);
            let block: Channels = long.iter().map(|c| c[pos..pos + 480].to_vec()).collect();
            let (got, status, _) = call(&mut proc_, &block, Wiring::InPlace, &wire, &mut EventBuffer::new());
            assert!(status.is_ok());
            out.iter_mut().zip(got.iter()).for_each(|(all, part)| all.extend_from_slice(part));
            if drain {
                while port.telemetry().unwrap().pop().is_some() {}
                let _ = port.meter();
            }
        }
        if enabled && !drain {
            assert!(port.telemetry().unwrap().dropped() > 0, "the undrained ring filled and dropped frames");
        }
        inst.plugin.deactivate(proc_.stop_processing());
        out
    };
    let closed = render(false, false);
    assert!(peak(&closed) > 0.05);
    assert!(bit_equal(&closed, &reference(&worst(), &long, &events)));
    assert!(bit_equal(&render(true, true), &closed), "an open, drawing editor changes no sample");
    assert!(bit_equal(&render(true, false), &closed), "a stalled editor (a full ring, dropped frames) changes no sample");
}
