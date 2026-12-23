//! Mutation as a CLAP audio effect.
//!
//! This crate is glue only: the spectral engine, the parameter schema and
//! the state format live in `mut_core`, the editor in `mut_editor`. The
//! adapter translates CLAP parameter events into `mut_core::TimedEvent`s
//! with plain values and hands whole calls to `Engine::process`.
//!
//! Threads (CLAP names):
//!
//! * **audio-thread**: [`Processor`] owns the [`Engine`] exclusively. It
//!   never allocates, frees, locks or blocks. It receives host events at
//!   their sample offsets, editor edits through a lock-free queue and whole
//!   patches (state loads, presets) through a sequence-locked mailbox.
//! * **main-thread**: [`MainThread`] answers parameter queries, saves and
//!   loads state, selects the port configuration and owns the editor window.
//! * the editor's UI thread (on X11 a thread of its own) only talks to
//!   [`Core`]: atomics, plus mutexes that the audio thread never touches.
//!
//! # Rules of this adapter (TDD sections 6, 7 and 10)
//!
//! **One transaction per call.** The host's event list is translated into a
//! fixed array of [`MAX_EVENTS`] entries and the engine admits or rejects it
//! as a whole; a rejected set changes nothing and the block is processed
//! with the previous patch. Every event of the list is carried: a parameter
//! value becomes `(time, id, plain value)`; any other event (notes, MIDI,
//! modulation, transport, another event space) becomes an entry with an ID
//! no parameter has, which the engine checks for order and range like the
//! rest, ignores and counts. So the list as a whole has to be in order and
//! inside the block whatever it contains, and the 4096 budget is on what the
//! host hands over. A list that is longer than that is not traversed; one
//! that returns a null event, an event smaller than its header, or a
//! parameter value event of the wrong size is malformed. Both are rejected
//! as a whole (the engine is handed a set it cannot admit, so its counter
//! sees them too). Host automation reaches the store the host reads back
//! ([`SharedParams`]) only after the engine accepted the call.
//!
//! **`time == frames_count`.** The pinned `clap-sys` carries the event
//! header's fields but not the header file's prose, and clack does not
//! check `time` against the block, so nothing in the sources this build is
//! made from forbids an event stamped with the block length. The upstream
//! header calls `time` the "sample offset within the buffer", which a strict
//! reading limits to `frames_count - 1`; hosts that stamp end-of-block
//! events with the block length exist (Attractor's review, its ADR 0005).
//! The engine's rule is therefore used unchanged: `time == frames_count` is
//! the end boundary of the block and takes effect with the first sample of
//! the next one, exactly as if it had been sent there at time 0;
//! `time > frames_count` rejects the set. In a flush and in a block of zero
//! frames every time has to be 0.
//!
//! **Editor edits are not part of that transaction.** They are applied with
//! `Engine::set_param` at the start of the next call, before the call's
//! events (so a host event at the same position wins), reported to the host
//! as output events at time 0 (gesture begin, value, gesture end) and are
//! never discarded by a rejection.
//!
//! **Whole patches.** A host state load and an editor preset load take the
//! same path: validated off the audio thread, published to the store, posted
//! to the mailbox with a new generation, and applied by the audio thread at
//! the next call boundary with `Engine::load_patch` as one set. The audio
//! history continues. Edits queued before it are older than it and dropped;
//! automation delivered after it wins. An editor load additionally asks the
//! host, on its main thread, to re-read the values and marks the state
//! dirty.
//!
//! **Sleep.** `process` returns `SLEEP` only for a block that started with
//! a quiet engine, had an input of exact zeros, left the engine quiet,
//! wrote an output of exact zeros, and after which nothing is moving
//! (no smoother, no seed glide, and four analysis frames have passed since
//! anything was last applied, which is how long the Warp mode fade takes)
//! and nothing is waiting (no editor edit, no value owed to the host).
//! Only such a block has its output marked constant. Everything else is
//! `CONTINUE`; the tail extension reports the engine's conservative bound.
//! Whatever changes that while the host may be asleep (an edit, a flushed
//! value, a patch load) asks the host to flush or to process again.
//!
//! **Buffers.** See [`buffers`]: in-place, separate and overlapping buffers
//! are told apart by address; nothing else about a block is trusted. A
//! refused block returns `CLAP_PROCESS_ERROR` with its output cleared. That
//! is the one path in `process` that is not allocation-free: clack formats
//! and logs the error.

pub mod buffers;

use buffers::Layout;
use clack_extensions::audio_ports::{
    AudioPortFlags, AudioPortInfo, AudioPortInfoWriter, AudioPortType, PluginAudioPorts, PluginAudioPortsImpl,
};
use clack_extensions::audio_ports_config::{
    AudioPortConfigWriter, AudioPortsConfiguration, MainPortInfo, PluginAudioPortsConfig, PluginAudioPortsConfigImpl,
    PluginAudioPortsConfigInfo, PluginAudioPortsConfigInfoImpl,
};
use clack_extensions::gui::{
    GuiApiType, GuiConfiguration, GuiResizeHints, GuiSize, HostGui, PluginGui, PluginGuiImpl, Window as ClapWindow,
};
use clack_extensions::latency::{PluginLatency, PluginLatencyImpl};
use clack_extensions::params::{
    HostParams, ParamDisplayWriter, ParamInfo, ParamInfoFlags, ParamInfoWriter, ParamRescanFlags, PluginAudioProcessorParams,
    PluginMainThreadParams, PluginParams,
};
use clack_extensions::state::{HostState, PluginState, PluginStateImpl};
use clack_extensions::tail::{PluginTail, PluginTailImpl, TailLength};
use clack_extensions::timer::{HostTimer, PluginTimer, PluginTimerImpl, TimerId};
use clack_plugin::events::event_types::{ParamGestureBeginEvent, ParamGestureEndEvent, ParamValueEvent};
use clack_plugin::events::{Event, EventHeader, Pckn};
use clack_plugin::prelude::*;
use clack_plugin::stream::{InputStream, OutputStream};
use clack_plugin::utils::Cookie;
use mut_core::engine::{Engine, Meter, PrepareSpec};
use mut_core::events::{validate, TimedEvent, MAX_EVENTS};
use mut_core::params::{Group, Kind, ParamDesc, ParamId, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::rt::{
    edit_age, edit_epoch, settle_untaken_restore, EditAge, EditBacklog, EditEvent, EditKind, EditQueue, Pushed, RestoreMailbox,
    SharedMeter, SharedParams, TelemetryRing,
};
use mut_core::state::{state_from_bytes, state_to_bytes, MAX_STATE_BYTES};
use mut_editor::{EditorWindow, HostHooks, HostPort, ParentWindow};
use std::cell::{Cell, RefCell};
use std::ffi::CStr;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::ptr::NonNull;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicPtr, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Weak};

/// Capacity of the lock-free editor-to-audio queue.
const QUEUE_CAPACITY: usize = 1024;
/// Capacity of the non-real-time backlog in front of it.
const BACKLOG_CAPACITY: usize = 4096;
/// Period of the main-thread service timer while the editor exists.
const TIMER_MS: u32 = 30;
/// Spectral frames the telemetry ring holds for the editor.
const TELEMETRY_FRAMES: usize = 64;

/// ID of the stereo port configuration (its channel count). The default.
pub const CONFIG_STEREO: u32 = 2;
/// ID of the mono port configuration (its channel count).
pub const CONFIG_MONO: u32 = 1;

/// After this many consecutive refusals of the gesture event at the head of
/// the editor's queue (one attempt per block or flush), the host is taken to
/// be refusing gesture reports: they are dropped and counted until one is
/// accepted again, so the edits behind them keep reaching the engine.
pub const GIVE_UP_AFTER: u32 = 16;

/// Analysis frames the engine needs after the last applied change before its
/// frame-rate state is at rest: the Warp mode fade is two frames out, the
/// switch, two frames in (TDD 4.1), and a seed change starts its glide in
/// the first of them (after which `Pattern::is_gliding` reports it).
const SETTLE_FRAMES: u64 = 4;

/// The ID given to host events that are not parameter values. No parameter
/// has it (it is CLAP's invalid ID), so the engine ignores and counts them.
const IGNORED_ID: u32 = u32::MAX;

/// CLAP's core event space.
const CORE_EVENT_SPACE: u16 = 0;

/// An event set the engine always rejects: what it is handed in place of a
/// host list that is over budget or malformed.
static UNADMISSIBLE: [TimedEvent; 1] = [TimedEvent { offset: 0, id: IGNORED_ID, value: f64::NAN }];

/// State shared by every thread of one plugin instance. `'static`, so the
/// editor's UI thread can hold it.
pub struct Core {
    pub params: SharedParams,
    queue: EditQueue,
    /// Producer side of `queue`: serializes producers and holds, bounded,
    /// what the queue has no room for yet. Never touched by the audio thread.
    backlog: Mutex<EditBacklog>,
    mailbox: RestoreMailbox,
    /// Serializes everything that replaces or reads the patch as a set off
    /// the audio thread: mailbox writers (main thread and editor), editor
    /// value edits, state saving, activation. Never the audio thread.
    mailbox_writer: Mutex<()>,
    pub meter: SharedMeter,
    /// Spectral frames for the editor. Lossy, off while no editor asks.
    pub telemetry: Arc<TelemetryRing>,
    /// Raw host pointer for the thread-safe host calls made from the editor
    /// thread. Null once the plugin is being destroyed.
    host: AtomicPtr<()>,
    window_wants_main_thread: AtomicBool,
    active: AtomicBool,
    /// Bits of the sample rate the plugin is activated at; 0 while inactive.
    sample_rate: AtomicU64,
    /// Counts audio-thread blocks, so tests and the main thread can see
    /// that processing is really happening.
    blocks: AtomicU32,
    /// Number of whole-patch replacements so far (host state loads and
    /// editor loads). Every editor edit is tagged with the generation it was
    /// made in, so an edit that predates one is not applied on top of it.
    restores: AtomicU32,
    /// Number of host state loads so far: what the editor watches.
    host_restores: AtomicU32,
    /// `blocks` as seen by the previous `enqueue`: two edits with no audio
    /// block in between mean the host is not processing.
    enqueue_blocks: AtomicU32,
    /// Editor edits rejected because the backlog was full.
    rejected: AtomicU64,
    /// Consecutive attempts at which the host refused the gesture event at
    /// the head of the editor's queue. Written by whichever thread consumes
    /// the queue (the audio thread, or the main thread while inactive).
    refused_streak: AtomicU32,
    /// Gesture events dropped because the host kept refusing them.
    refused_reports: AtomicU64,
    /// Calls whose event set was rejected as a whole (a test and
    /// diagnostics aid; the meter carries the engine's own count).
    rejected_calls: AtomicU32,
    /// Calls that ended with `Sleep`.
    sleeps: AtomicU32,
    /// The last `process` call returned `Sleep`: the host need not call
    /// again until an event or input arrives, so nothing queued here will
    /// be taken unless the host is asked.
    asleep: AtomicBool,
    /// The editor replaced the patch: the host has to be told on its main
    /// thread (`params.rescan(VALUES)`, `state.mark_dirty`).
    values_changed: AtomicBool,
    /// Odd while the audio thread is inside a section that writes to
    /// `params` (see [`Core::publish_from_audio`]).
    audio_writes: AtomicU32,
    /// The editor queued an edit since its last `frame_done`: the host may
    /// have to be asked to flush. The port's methods only set this; the host
    /// is called from `HostPort::frame_done` (AGENTS.md: a port only queues).
    edits_since_frame: AtomicBool,
    /// The editor loaded a patch since its last `frame_done`: the host has
    /// to be asked for a main-thread callback and, if the plugin sleeps, for
    /// a block.
    load_since_frame: AtomicBool,
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

impl Core {
    /// A core with no host attached (host calls become no-ops). Used by the
    /// adapter's own tests of the editor-to-audio path.
    #[doc(hidden)]
    pub fn detached() -> Core {
        Core::with_host_ptr(std::ptr::null_mut())
    }

    fn new(host: &HostSharedHandle) -> Core {
        Core::with_host_ptr(std::ptr::from_ref(host.as_raw()).cast::<()>().cast_mut())
    }

    fn with_host_ptr(host: *mut ()) -> Core {
        Core {
            params: SharedParams::default(),
            queue: EditQueue::new(QUEUE_CAPACITY),
            backlog: Mutex::new(EditBacklog::new(BACKLOG_CAPACITY)),
            mailbox: RestoreMailbox::default(),
            mailbox_writer: Mutex::new(()),
            meter: SharedMeter::default(),
            telemetry: Arc::new(TelemetryRing::new(TELEMETRY_FRAMES)),
            host: AtomicPtr::new(host),
            window_wants_main_thread: AtomicBool::new(false),
            active: AtomicBool::new(false),
            sample_rate: AtomicU64::new(0),
            blocks: AtomicU32::new(0),
            restores: AtomicU32::new(0),
            host_restores: AtomicU32::new(0),
            enqueue_blocks: AtomicU32::new(u32::MAX),
            rejected: AtomicU64::new(0),
            refused_streak: AtomicU32::new(0),
            refused_reports: AtomicU64::new(0),
            rejected_calls: AtomicU32::new(0),
            sleeps: AtomicU32::new(0),
            asleep: AtomicBool::new(false),
            values_changed: AtomicBool::new(false),
            audio_writes: AtomicU32::new(0),
            edits_since_frame: AtomicBool::new(false),
            load_since_frame: AtomicBool::new(false),
        }
    }

    /// Runs `f` with a shared host handle if the plugin is still alive.
    fn with_host<R>(&self, f: impl FnOnce(&HostSharedHandle) -> R) -> Option<R> {
        let ptr = NonNull::new(self.host.load(Ordering::Acquire))?;
        // SAFETY: the pointer was taken from the host handle given to this
        // instance and stays valid until `clap_plugin.destroy`. It is set to
        // null in `MainThread::drop`, after the editor window (the only
        // other thread that calls this) has been closed, so a non-null
        // value read here is still valid. Only functions that CLAP marks
        // thread-safe are called through the handle.
        let handle = unsafe { HostSharedHandle::from_raw(ptr.cast()) };
        Some(f(&handle))
    }

    /// Asks the host for a main-thread callback (thread-safe in CLAP).
    fn wake_main_thread(&self) {
        self.with_host(|h| h.request_callback());
    }

    /// Asks the host to call `process` again (`clap_host.request_process`,
    /// thread-safe in CLAP): the plugin may be asleep and something that
    /// needs audio time has arrived from outside the event stream.
    fn wake_processing(&self) {
        if self.active.load(Ordering::Acquire) {
            self.with_host(|h| h.request_process());
        }
    }

    /// Calls whose event set was rejected as a whole so far.
    pub fn rejected_calls(&self) -> u32 {
        self.rejected_calls.load(Ordering::Relaxed)
    }

    /// Calls that ended with `Sleep` so far.
    pub fn sleeps(&self) -> u32 {
        self.sleeps.load(Ordering::Relaxed)
    }

    /// Queues an editor event for the audio thread, in order, and notes that
    /// the host may have to be woken for it at the editor's next
    /// `frame_done`. Never calls the host. Returns what the bounded backlog
    /// did with the event.
    fn enqueue(&self, event: EditEvent) -> Pushed {
        let pushed = self.queue_only(event);
        self.edits_since_frame.store(true, Ordering::Release);
        pushed
    }

    /// The editor finished a frame: the host calls its port methods only
    /// noted are made now, from outside any of them.
    fn editor_frame_done(&self) {
        if self.load_since_frame.swap(false, Ordering::AcqRel) {
            // A sleeping plugin has to take the patch: the loaded controls
            // glide from the next block boundary, not from the next input.
            self.wake_processing();
            // The host is told the values changed on its main thread.
            self.wake_main_thread();
        }
        if self.edits_since_frame.swap(false, Ordering::AcqRel) {
            self.wake_if_stalled();
        }
    }

    /// The queueing itself: never calls the host.
    fn queue_only(&self, event: EditEvent) -> Pushed {
        let mut backlog = lock(&self.backlog);
        backlog.pump(&self.queue);
        let pushed = backlog.push(event);
        backlog.pump(&self.queue);
        drop(backlog);
        if pushed == Pushed::Rejected {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        }
        pushed
    }

    /// Asks the host to flush if nobody is going to take the queued edits
    /// otherwise. Called from `frame_done`, once per editor frame that
    /// queued something.
    fn wake_if_stalled(&self) {
        // If audio is not running the host has to be asked to flush: when the
        // plugin is inactive, when it told the host it may sleep, and also
        // when it is active but the host is not calling `process`, which
        // shows as two editor frames with edits and no audio block in
        // between. (The main-thread service timer makes the same check, so a
        // first edit on a host that is not processing is not left waiting.)
        let blocks = self.blocks.load(Ordering::Relaxed);
        let stalled = self.enqueue_blocks.swap(blocks, Ordering::Relaxed) == blocks;
        if stalled || !self.active.load(Ordering::Relaxed) || self.asleep.load(Ordering::Relaxed) {
            self.wake_main_thread();
        }
    }

    /// Bookkeeping for a report offered to the host from the head of the
    /// editor's queue (a gesture event; on the main thread also a value).
    /// `true`: pop it and go on (it was taken, or the host has refused such
    /// reports [`GIVE_UP_AFTER`] times in a row and this one is dropped and
    /// counted).
    /// `false`: leave it at the head of the queue, with everything behind
    /// it, and offer it again next time, so a gesture is not left open on a
    /// host whose queue was only full for a while.
    fn host_took(&self, accepted: bool) -> bool {
        if accepted {
            self.refused_streak.store(0, Ordering::Relaxed);
            return true;
        }
        let streak = self.refused_streak.load(Ordering::Relaxed).saturating_add(1);
        self.refused_streak.store(streak, Ordering::Relaxed);
        if streak < GIVE_UP_AFTER {
            return false;
        }
        self.refused_reports.fetch_add(1, Ordering::Relaxed);
        true
    }

    /// The generation tag for edits made now.
    fn epoch(&self) -> u16 {
        edit_epoch(self.restores.load(Ordering::Acquire))
    }

    /// Moves backlog entries into the queue as room appears. Called by the
    /// main-thread service (timer or `on_main_thread`) and by every enqueue.
    #[doc(hidden)]
    pub fn pump_backlog(&self) {
        lock(&self.backlog).pump(&self.queue);
    }

    fn has_pending_edits(&self) -> bool {
        !self.queue.is_empty() || !lock(&self.backlog).is_empty()
    }

    /// Number of audio blocks processed so far.
    pub fn blocks_processed(&self) -> u32 {
        self.blocks.load(Ordering::Relaxed)
    }

    /// Number of whole-patch replacements so far (host and editor).
    pub fn restores(&self) -> u32 {
        self.restores.load(Ordering::Acquire)
    }

    /// The sample rate the plugin is activated at.
    pub fn sample_rate(&self) -> Option<f64> {
        match self.sample_rate.load(Ordering::Acquire) {
            0 => None,
            bits => Some(f64::from_bits(bits)),
        }
    }

    /// Audio thread (and whoever else consumes the editor's queue): writes
    /// to the store the host reads back, unless a patch newer than
    /// `generation` (the one the engine holds) has been posted. Then what
    /// would be written belongs to a patch that has already been replaced
    /// there, and the write is skipped.
    ///
    /// The section is bracketed by a counter that is odd while it runs, so a
    /// thread that posts a patch can first let a section that began before
    /// its new generation finish, and a thread that reads the store as a set
    /// can step around one. With that, a posted patch is never partly
    /// overwritten by automation of the patch before it, and a saved state
    /// never mixes two patches. Wait-free: two additions and a load.
    #[inline]
    fn publish_from_audio(&self, generation: u32, write: impl FnOnce(&SharedParams)) {
        self.audio_writes.fetch_add(1, Ordering::SeqCst);
        if self.restores.load(Ordering::SeqCst) == generation {
            write(&self.params);
        }
        self.audio_writes.fetch_add(1, Ordering::SeqCst);
    }

    /// Non-real-time threads: waits until the audio thread is outside its
    /// store-writing section, and returns the section counter. The section
    /// is a few dozen atomic stores long, so this returns at once unless the
    /// audio thread lost the processor inside it; the wait is bounded, so a
    /// stalled audio thread cannot hold this thread for good.
    fn outside_audio_writes(&self) -> u32 {
        const TRIES: u32 = 20_000;
        let mut seen = self.audio_writes.load(Ordering::SeqCst);
        for _ in 0..TRIES {
            if seen & 1 == 0 {
                break;
            }
            std::thread::yield_now();
            seen = self.audio_writes.load(Ordering::SeqCst);
        }
        seen
    }

    /// The patch as one set (what a state save writes and an activation
    /// starts from): read under the lock of the threads that replace it as a
    /// whole and around the audio thread's own writes.
    fn coherent_patch(&self, _ordered: &std::sync::MutexGuard<'_, ()>) -> Patch {
        const TRIES: u32 = 64;
        let mut patch = self.params.snapshot();
        for _ in 0..TRIES {
            let before = self.outside_audio_writes();
            patch = self.params.snapshot();
            if before & 1 == 0 && self.audio_writes.load(Ordering::SeqCst) == before {
                break;
            }
        }
        patch
    }

    /// Makes `patch` the patch: a new generation first, so every editor edit
    /// made before this point is older than it and cannot land on it, and so
    /// that the audio thread stops publishing values of the patch before it;
    /// then the values the host reads back; then the mailbox for the audio
    /// thread. Non-real-time threads only.
    fn replace_patch(&self, patch: &Patch, from_host: bool) {
        let writer = lock(&self.mailbox_writer);
        let restores = self.restores.fetch_add(1, Ordering::SeqCst).wrapping_add(1);
        // A section the audio thread began under the old generation ends
        // before the new values are written; one that begins from now on
        // sees the new generation and writes nothing.
        self.outside_audio_writes();
        self.params.set_all(patch);
        self.mailbox.post(patch, restores);
        if from_host {
            // After the values: an editor that sees the new count reads the
            // restored patch.
            self.host_restores.fetch_add(1, Ordering::AcqRel);
        }
        drop(writer);
        if from_host {
            // A sleeping plugin has to take it: the restored controls glide
            // from the next block boundary, not from the next input. (The
            // host's own thread; an editor load asks from `frame_done`.)
            self.wake_processing();
        }
    }

    /// A validated host state load.
    #[doc(hidden)]
    pub fn post_restore(&self, patch: &Patch) {
        self.replace_patch(patch, true);
    }

    /// The editor replaces the whole patch (a preset, the defaults). Refused
    /// (nothing changes) if the patch is not canonical or while a gesture
    /// the editor began is still open. The host is told on its main thread.
    fn load_from_editor(&self, patch: &Patch) -> bool {
        if !patch.is_canonical() {
            return false;
        }
        {
            let backlog = lock(&self.backlog);
            if ParamId::ALL.iter().any(|id| backlog.is_open(*id)) {
                return false;
            }
        }
        self.replace_patch(patch, false);
        self.values_changed.store(true, Ordering::Release);
        // The host is asked at the editor's `frame_done`, not from in here.
        self.load_since_frame.store(true, Ordering::Release);
        true
    }
}

/// Every live instance's core, oldest first.
///
/// A test hook: the ABI tests create instances through the real
/// `clap_entry` of the statically linked adapter and need the same core the
/// editor window is given, to play the editor against the real `process`
/// callback. Written at instance creation only (main thread); the audio
/// thread never touches it.
static INSTANCES: Mutex<Vec<Weak<Core>>> = Mutex::new(Vec::new());

/// See [`INSTANCES`].
#[doc(hidden)]
pub fn live_cores() -> Vec<Arc<Core>> {
    lock(&INSTANCES).iter().filter_map(Weak::upgrade).collect()
}

/// Audio thread: applies a patch posted by [`Core::post_restore`] or by the
/// editor, if there is a new one, and records the generation (the count of
/// patch replacements) the engine now holds. The audio history continues:
/// the engine takes the patch, nothing else. Returns whether one was taken.
#[doc(hidden)]
pub fn apply_restore(core: &Core, engine: &mut Engine, seen: &mut u32, generation: &mut u32) -> bool {
    match core.mailbox.take(seen) {
        Some((patch, restores)) => {
            engine.load_patch(&patch);
            *generation = restores;
            // From here on the store holds what the engine holds (unless a
            // newer patch is already on its way); edits made after the
            // restore are still queued and are written back as they are
            // applied. The poster wrote the same values already: this only
            // matters if its wait for the audio thread ran out.
            core.publish_from_audio(restores, |params| params.set_all(engine.patch()));
            true
        }
        None => false,
    }
}

/// Deactivation, main thread, audio stopped: republishes a restore the audio
/// thread never took (`seen` is what it took last).
#[doc(hidden)]
pub fn settle_restore(core: &Core, seen: &mut u32) {
    let _writer = lock(&core.mailbox_writer);
    settle_untaken_restore(&core.mailbox, &core.params, seen);
}

/// The editor's port into this instance.
struct Port(Arc<Core>);

impl HostPort for Port {
    fn param(&self, id: ParamId) -> f64 {
        self.0.params.get(id)
    }
    fn begin(&self, id: ParamId) -> bool {
        self.0.enqueue(EditEvent { kind: EditKind::Begin, id, value: 0.0, epoch: self.0.epoch() }) != Pushed::Rejected
    }
    fn set(&self, id: ParamId, plain: f64) {
        let Some(plain) = id.desc().sanitize_plain(plain) else { return };
        {
            // Serialized with patch loads (`replace_patch` holds the same
            // lock; neither is the audio thread): an edit is made wholly
            // before a load, which then replaces it in the store and makes
            // it stale in the queue, or wholly after it.
            let _ordered = lock(&self.0.mailbox_writer);
            let epoch = self.0.epoch();
            // Published before it is queued, so it is visible to `get_value`
            // and state saving at once, and so that whatever the audio
            // thread writes when it takes the edit (or a later host event)
            // comes after this write, never before it.
            let previous = self.0.params.get(id);
            self.0.params.set(id, plain);
            if self.0.queue_only(EditEvent { kind: EditKind::Value, id, value: plain, epoch }) == Pushed::Rejected {
                // Not queued (the backlog is full): the edit did not happen.
                // Unless the audio thread published another value meanwhile.
                self.0.params.replace_if(id, plain, previous);
            }
        }
        self.0.edits_since_frame.store(true, Ordering::Release);
    }
    fn end(&self, id: ParamId) {
        self.0.enqueue(EditEvent { kind: EditKind::End, id, value: 0.0, epoch: self.0.epoch() });
    }
    fn load_patch(&self, patch: &Patch) -> bool {
        self.0.load_from_editor(patch)
    }
    fn meter(&self) -> Option<Option<(Meter, u32)>> {
        Some(self.0.meter.take())
    }
    fn telemetry(&self) -> Option<&TelemetryRing> {
        Some(&self.0.telemetry)
    }
    fn sample_rate(&self) -> Option<f64> {
        self.0.sample_rate()
    }
    fn restore_generation(&self) -> u32 {
        self.0.host_restores.load(Ordering::Acquire)
    }
    fn rejected_edits(&self) -> u64 {
        self.0.rejected.load(Ordering::Relaxed)
    }
    fn refused_reports(&self) -> u64 {
        self.0.refused_reports.load(Ordering::Relaxed)
    }
    fn frame_done(&self) {
        // The only place this port calls the host from (both calls are
        // thread-safe in CLAP): after the editor's frame, holding nothing.
        self.0.editor_frame_done();
    }
}

/// The editor port of an instance (what the editor window is given).
#[doc(hidden)]
pub fn editor_port(core: &Arc<Core>) -> Arc<dyn HostPort> {
    Arc::new(Port(core.clone()))
}

/// The plugin type registered with CLAP.
pub struct Mutation;

impl Plugin for Mutation {
    type AudioProcessor<'a> = Processor<'a>;
    type Shared<'a> = Shared<'a>;
    type MainThread<'a> = MainThread<'a>;

    fn declare_extensions(builder: &mut PluginExtensions<Self>, _shared: Option<&Shared<'_>>) {
        builder
            .register::<PluginAudioPorts>()
            .register::<PluginAudioPortsConfig>()
            .register::<PluginAudioPortsConfigInfo>()
            .register::<PluginParams>()
            .register::<PluginState>()
            .register::<PluginLatency>()
            .register::<PluginTail>()
            .register::<PluginGui>()
            .register::<PluginTimer>();
    }
}

impl DefaultPluginFactory for Mutation {
    fn get_descriptor() -> PluginDescriptor {
        use clack_plugin::plugin::features::*;
        PluginDescriptor::new(mut_core::CLAP_ID, mut_core::PRODUCT_NAME)
            .with_vendor(mut_core::VENDOR)
            .with_url(mut_core::URL)
            .with_version(mut_core::VERSION)
            .with_description(mut_core::DESCRIPTION)
            .with_features([AUDIO_EFFECT, STEREO, MONO])
    }

    fn new_shared(host: HostSharedHandle<'_>) -> Result<Shared<'_>, PluginError> {
        let core = Arc::new(Core::new(&host));
        let mut instances = lock(&INSTANCES);
        instances.retain(|c| c.strong_count() > 0);
        instances.push(Arc::downgrade(&core));
        drop(instances);
        Ok(Shared { core, host })
    }

    fn new_main_thread<'a>(host: HostMainThreadHandle<'a>, shared: &'a Shared<'a>) -> Result<MainThread<'a>, PluginError> {
        Ok(MainThread {
            shared,
            host,
            gui: RefCell::new(Gui::default()),
            timer: Cell::new(None),
            service_blocks: Cell::new(u32::MAX),
            channels: Cell::new(2),
        })
    }
}

/// Thread-safe part of an instance.
pub struct Shared<'a> {
    host: HostSharedHandle<'a>,
    pub core: Arc<Core>,
}

impl<'a> PluginShared<'a> for Shared<'a> {}

// ---------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------

/// The canonical events of one call, in memory allocated once.
pub struct EventList {
    events: Box<[TimedEvent]>,
    len: usize,
    /// The host's list was over budget or malformed.
    unadmissible: bool,
}

impl EventList {
    /// Room for a full call ([`MAX_EVENTS`]).
    pub fn new() -> EventList {
        EventList::with_capacity(MAX_EVENTS)
    }

    fn with_capacity(capacity: usize) -> EventList {
        EventList {
            events: vec![TimedEvent { offset: 0, id: IGNORED_ID, value: 0.0 }; capacity.min(MAX_EVENTS)].into_boxed_slice(),
            len: 0,
            unadmissible: false,
        }
    }

    /// What the engine is handed: the translated list, or a set it always
    /// rejects if the host's list could not be taken.
    pub fn as_slice(&self) -> &[TimedEvent] {
        if self.unadmissible {
            &UNADMISSIBLE
        } else {
            &self.events[..self.len]
        }
    }

    /// `true` if the host's list was over budget or malformed.
    pub fn is_unadmissible(&self) -> bool {
        self.unadmissible
    }
}

impl Default for EventList {
    fn default() -> Self {
        EventList::new()
    }
}

fn clap_id(id: ParamId) -> ClapId {
    ClapId::new(id.id())
}

/// Translates one CLAP input event. `None`: the event is malformed (smaller
/// than an event header, or a core parameter value event whose size is not
/// that of the structure), so nothing about it can be trusted.
///
/// A parameter value keeps its ID and its value as sent: clamping, rounding
/// to steps, unknown IDs and non-finite values are the engine's to decide,
/// in one place. Every other event keeps only its time. Audio-thread safe.
#[doc(hidden)]
pub fn translate(event: &UnknownEvent) -> Option<TimedEvent> {
    let header = event.header().as_raw();
    if (header.size as usize) < std::mem::size_of::<EventHeader>() {
        return None;
    }
    if header.space_id == CORE_EVENT_SPACE && header.type_ == ParamValueEvent::TYPE_ID {
        // Checks the size before the payload is read.
        let value = event.as_event::<ParamValueEvent>()?;
        let id = value.param_id().map_or(IGNORED_ID, |id| id.get());
        return Some(TimedEvent { offset: header.time, id, value: value.value() });
    }
    Some(TimedEvent { offset: header.time, id: IGNORED_ID, value: 0.0 })
}

/// Fills `list` with the translation of the host's input list for one call.
/// A list of more than [`MAX_EVENTS`] events (of any kind) is over budget
/// and is not traversed; a null or malformed event ends the traversal.
/// Either way the list is marked so that the engine rejects the call's
/// events as a whole. Audio-thread safe; the work is bounded by
/// [`MAX_EVENTS`].
#[doc(hidden)]
pub fn gather(input: &InputEvents, list: &mut EventList) {
    list.len = 0;
    list.unadmissible = false;
    let count = input.len() as usize;
    if count > list.events.len() {
        list.unadmissible = true;
        return;
    }
    for index in 0..count {
        match input.get(index as u32).and_then(translate) {
            Some(event) => {
                list.events[list.len] = event;
                list.len += 1;
            }
            None => {
                list.unadmissible = true;
                return;
            }
        }
    }
}

/// Publishes the automation of an accepted call to the store the host reads
/// back, in event order (the last value of a parameter wins), exactly as the
/// engine stored it.
#[doc(hidden)]
pub fn publish_params(list: &EventList, params: &SharedParams) {
    for e in list.as_slice() {
        if let Some(id) = ParamId::from_id(e.id) {
            if let Some(plain) = id.desc().sanitize_plain(e.value) {
                params.set(id, plain);
            }
        }
    }
}

/// Audio thread: publishes the automation of an accepted call, unless a
/// patch newer than `generation` (the one the engine holds) has been posted
/// since: then these values belong to a patch the store no longer holds.
#[doc(hidden)]
pub fn publish_automation(core: &Core, generation: u32, list: &EventList) {
    core.publish_from_audio(generation, |params| publish_params(list, params));
}

// ---------------------------------------------------------------------------
// Audio thread
// ---------------------------------------------------------------------------

/// Audio-thread half of an instance.
pub struct Processor<'a> {
    engine: Engine,
    /// 1 or 2: the port configuration selected when the plugin was activated.
    channels: usize,
    /// The call's events, translated. Allocated at activation.
    events: EventList,
    /// Where an input that shares memory with the output is copied first.
    scratch: [Box<[f32]>; 2],
    shared: &'a Shared<'a>,
    restore_seen: u32,
    /// Generation of the patch the engine holds: the count of patch
    /// replacements it was built from or has taken since.
    generation: u32,
    /// Parameters whose value still has to be reported to the host because
    /// its output queue was full.
    renotify: [bool; PARAM_COUNT],
    /// Something was applied to the engine in this call outside the host's
    /// event list (a patch load, an editor edit).
    touched: bool,
    /// The engine's frame-rate state is at rest from this analysis frame on.
    settle_frame: u64,
}

/// Moves editor edits from the lock-free queue into the engine and reports
/// each one to the host as a standard output event (gesture begin, value,
/// gesture end) at time 0 of the block. `generation` is that of the
/// patch the engine holds: values edited before that patch was loaded, or
/// before one that has been posted since, are dropped (the loaded patch is
/// newer), values edited after a load that has not arrived yet stay queued
/// until it has. Gesture begin/end always reach
/// the host, so no gesture stays open there. Returns whether a value was
/// applied. Audio-thread safe: no allocation, no locks.
#[doc(hidden)]
pub fn drain_editor(core: &Core, engine: &mut Engine, generation: u32, renotify: &mut [bool; PARAM_COUNT], out: &mut OutputEvents) -> bool {
    let epoch = edit_epoch(generation);
    // Values the host's queue refused last time go first, so they stay
    // ahead of the gesture end that follows them in the editor's queue.
    for i in 0..PARAM_COUNT {
        if renotify[i] {
            let id = ParamId::ALL[i];
            if out.try_push(ParamValueEvent::new(0, clap_id(id), Pckn::match_all(), engine.patch().get(id))).is_ok() {
                renotify[i] = false;
            }
        }
    }
    let mut applied = false;
    while let Some(e) = core.queue.peek() {
        let age = edit_age(e.epoch, epoch);
        if age == EditAge::Ahead {
            break;
        }
        match e.kind {
            EditKind::Begin | EditKind::End => {
                let pushed = if e.kind == EditKind::Begin {
                    out.try_push(ParamGestureBeginEvent::new(0, clap_id(e.id)))
                } else {
                    out.try_push(ParamGestureEndEvent::new(0, clap_id(e.id)))
                };
                if !core.host_took(pushed.is_ok()) {
                    break;
                }
                let _ = core.queue.pop();
            }
            EditKind::Value => {
                let _ = core.queue.pop();
                // Made before a patch that has replaced the one it was made
                // on: one the engine holds already, or one that is posted
                // and arrives with the next call. Either way the edit is
                // superseded, and reporting it now would tell the host a
                // value that the patch it has just read no longer has.
                if age == EditAge::Stale || core.restores.load(Ordering::SeqCst) != generation {
                    continue;
                }
                engine.set_param(e.id, e.value);
                applied = true;
                // What the host reads back and what a saved state holds is
                // what the engine plays, whatever else wrote in between.
                let value = engine.patch().get(e.id);
                core.publish_from_audio(generation, |params| params.set(e.id, value));
                if out.try_push(ParamValueEvent::new(0, clap_id(e.id), Pckn::match_all(), value)).is_err() {
                    // The host's queue is full. The engine already has the
                    // value; report it again next block.
                    renotify[e.id.index()] = true;
                }
            }
        }
    }
    applied
}

impl Processor<'_> {
    /// What every call (a block or a flush) does first: a patch posted by
    /// another thread, then the editor's edits. Host events come after, so a
    /// host event at the same position wins over both.
    fn begin_call(&mut self, out: &mut OutputEvents) {
        let core = &self.shared.core;
        self.touched |= apply_restore(core, &mut self.engine, &mut self.restore_seen, &mut self.generation);
        self.touched |= drain_editor(core, &mut self.engine, self.generation, &mut self.renotify, out);
    }

    /// What every call does after the engine has taken (or rejected) the
    /// host's events.
    fn end_call(&mut self, rejected: bool) {
        let core = &self.shared.core;
        let mut changed = self.touched;
        self.touched = false;
        if rejected {
            core.rejected_calls.fetch_add(1, Ordering::Relaxed);
        } else if !self.events.as_slice().is_empty() {
            publish_automation(core, self.generation, &self.events);
            changed = true;
        }
        if changed {
            self.settle_frame = self.engine.frames_done().saturating_add(SETTLE_FRAMES);
        }
    }

    /// `true` if the engine's state no longer changes while its input stays
    /// silent: nothing sounds, no control glides, the seed pattern and the
    /// Warp mode fade have arrived.
    fn at_rest(&self) -> bool {
        // The engine's own test, and the adapter's count of frames since
        // anything was last applied on top of it.
        self.engine.is_at_rest() && self.engine.frames_done() >= self.settle_frame
    }

    /// `true` if nothing is waiting that a sleeping plugin would sit on.
    fn nothing_pending(&self) -> bool {
        self.shared.core.queue.is_empty() && self.renotify.iter().all(|owed| !owed)
    }

    /// Runs the block through the engine: at once, or in scratch-sized
    /// chunks when input and output share memory. Returns whether the
    /// event set was rejected and whether the engine is quiet afterwards.
    fn render(&mut self, layout: &mut Layout<'_>) -> (bool, bool) {
        let frames = layout.frames();
        let step = layout.max_chunk();
        if step >= frames {
            let status = self.engine.process(layout.chunk(0, frames, &mut self.scratch), self.events.as_slice());
            return (status.events_rejected || status.block_error.is_some(), status.quiet);
        }
        // The engine admits a set per call, so a block cut into chunks is
        // admitted here, as a whole, by the engine's own rule. A set that is
        // not admissible for the block is not admissible for its first chunk
        // either: the engine rejects and counts it there.
        if validate(self.events.as_slice(), frames).is_err() {
            let mut status = self.engine.process(layout.chunk(0, step, &mut self.scratch), self.events.as_slice());
            let mut start = step;
            while start < frames {
                let len = step.min(frames - start);
                status = self.engine.process(layout.chunk(start, len, &mut self.scratch), &[]);
                start += len;
            }
            return (true, status.quiet);
        }
        let count = self.events.len;
        let mut next = 0;
        let mut start = 0;
        let mut quiet = false;
        while start < frames {
            let len = step.min(frames - start);
            let last = start + len == frames;
            // Events before the end of this chunk; the block's end boundary
            // belongs to the last chunk (where it is the chunk's own end).
            let first = next;
            while next < count && ((self.events.events[next].offset as usize) < start + len || last) {
                self.events.events[next].offset -= start as u32;
                next += 1;
            }
            let status = self.engine.process(layout.chunk(start, len, &mut self.scratch), &self.events.events[first..next]);
            quiet = status.quiet;
            start += len;
        }
        (false, quiet)
    }
}

impl<'a> PluginAudioProcessor<'a, Shared<'a>, MainThread<'a>> for Processor<'a> {
    fn activate(
        _host: HostAudioProcessorHandle<'a>,
        main_thread: &MainThread<'a>,
        shared: &'a Shared<'a>,
        config: PluginAudioConfiguration,
    ) -> Result<Self, PluginError> {
        let core = &shared.core;
        let channels = main_thread.channels.get();
        let spec = PrepareSpec { sample_rate: config.sample_rate, channels, max_block: config.max_frames_count as usize };
        // Main thread: everything is allocated here. An unsupported sample
        // rate or block size refuses the activation and prepares nothing.
        // The patch, the generation and the mailbox position are read as
        // one: an editor load is either wholly in them or arrives through
        // the mailbox at the first block.
        let ordered = lock(&core.mailbox_writer);
        let patch = core.coherent_patch(&ordered);
        let mut restore_seen = 0;
        core.mailbox.skip(&mut restore_seen);
        let generation = core.restores.load(Ordering::SeqCst);
        drop(ordered);
        let mut engine = Engine::prepare(spec, &patch)?;
        // The ring is shared with the core, so the engine never holds the
        // last reference; it is dropped with the engine at deactivation, on
        // the main thread.
        let _ = engine.set_telemetry(Some(core.telemetry.clone()));
        core.sample_rate.store(config.sample_rate.to_bits(), Ordering::Release);
        core.active.store(true, Ordering::Release);
        let scratch = || vec![0.0f32; buffers::SCRATCH_FRAMES].into_boxed_slice();
        Ok(Processor {
            engine,
            channels,
            events: EventList::new(),
            scratch: [scratch(), scratch()],
            shared,
            restore_seen,
            generation,
            renotify: [false; PARAM_COUNT],
            touched: false,
            settle_frame: 0,
        })
    }

    fn deactivate(mut self, _main_thread: &MainThread<'a>) {
        // The audio thread has stopped. A patch it never took is
        // republished, so the next activation starts from it (see
        // `settle_untaken_restore`).
        let core = &self.shared.core;
        settle_restore(core, &mut self.restore_seen);
        core.active.store(false, Ordering::Release);
        core.asleep.store(false, Ordering::Release);
        core.sample_rate.store(0, Ordering::Release);
    }

    fn reset(&mut self) {
        // History only: the patch stays (TDD section 5).
        self.engine.reset();
        self.settle_frame = 0;
    }

    fn process(&mut self, _process: Process, mut audio: Audio, events: Events) -> Result<ProcessStatus, PluginError> {
        // The host is processing: whatever the last call said about sleep
        // is over (a flush does not end it; only a block does).
        if self.shared.core.asleep.load(Ordering::Relaxed) {
            self.shared.core.asleep.store(false, Ordering::Release);
        }
        self.begin_call(events.output);
        gather(events.input, &mut self.events);

        if audio.frames_count() == 0 {
            // No frames: a parameter flush. No time passes, no buffer is
            // looked at, and no promise about the output is made.
            let status = self.engine.flush(self.events.as_slice());
            self.end_call(status.events_rejected);
            return Ok(ProcessStatus::Continue);
        }

        let mut layout = Layout::resolve(&mut audio, self.channels).map_err(|e| PluginError::Message(e.message()))?;
        // Silence in on a quiet engine is silence out; only then is the
        // input read here at all.
        let silent_in = self.engine.is_quiet() && layout.input_is_zero();
        let (rejected, quiet) = self.render(&mut layout);
        self.end_call(rejected);

        let core = &self.shared.core;
        core.meter.publish(&self.engine.take_meter());
        core.blocks.fetch_add(1, Ordering::Relaxed);

        // The engine's promise is checked on the samples before the host is
        // told anything about them.
        let silent = silent_in && quiet && layout.output_is_zero();
        layout.set_constant(silent);
        if silent && self.at_rest() && self.nothing_pending() {
            // Until the input or an event changes that, the output is exact
            // silence and no state of the engine moves.
            core.sleeps.fetch_add(1, Ordering::Relaxed);
            core.asleep.store(true, Ordering::Release);
            Ok(ProcessStatus::Sleep)
        } else {
            Ok(ProcessStatus::Continue)
        }
    }
}

impl PluginAudioProcessorParams for Processor<'_> {
    fn flush(&mut self, input: &InputEvents, output: &mut OutputEvents) {
        self.begin_call(output);
        gather(input, &mut self.events);
        let status = self.engine.flush(self.events.as_slice());
        self.end_call(status.events_rejected);
        if !self.at_rest() {
            // A flushed value started a glide (or sound is still in
            // flight) and no time passes in a flush: if the host is not
            // processing, ask it to.
            self.shared.host.request_process();
        }
    }
}

impl PluginTailImpl for Processor<'_> {
    /// The same conservative bound for every patch (TDD 4.6): 512 silent
    /// analysis frames until the feedback memory is cleared, and three
    /// windows.
    fn get(&self) -> TailLength {
        TailLength::Finite(mut_core::TAIL_FRAMES)
    }
}

// ---------------------------------------------------------------------------
// Main thread
// ---------------------------------------------------------------------------

#[derive(Default)]
struct Gui {
    created: bool,
    scale: f64,
    /// Physical size requested by the host or the default.
    size: Option<(u32, u32)>,
    window: Option<Rc<EditorWindow>>,
}

impl Gui {
    fn scale(&self) -> f64 {
        if self.scale > 0.0 {
            self.scale
        } else {
            1.0
        }
    }

    fn default_size(&self) -> (u32, u32) {
        let s = self.scale();
        ((mut_editor::INITIAL_SIZE.0 as f64 * s).round() as u32, (mut_editor::INITIAL_SIZE.1 as f64 * s).round() as u32)
    }

    fn limits(&self) -> ((u32, u32), (u32, u32)) {
        let s = self.scale();
        let px = |v: u32| (v as f64 * s).round() as u32;
        ((px(mut_editor::MIN_SIZE.0), px(mut_editor::MIN_SIZE.1)), (px(mut_editor::MAX_SIZE.0), px(mut_editor::MAX_SIZE.1)))
    }
}

/// Main-thread half of an instance.
pub struct MainThread<'a> {
    shared: &'a Shared<'a>,
    host: HostMainThreadHandle<'a>,
    gui: RefCell<Gui>,
    timer: Cell<Option<TimerId>>,
    /// `Core::blocks` at the previous `service`.
    service_blocks: Cell<u32>,
    /// Channels of the selected port configuration (2 or 1).
    channels: Cell<usize>,
}

impl MainThread<'_> {
    /// Work that has to happen on the host's main thread: window servicing
    /// (X11), telling the host about an editor patch load, flush requests.
    fn service(&self) {
        let core = &self.shared.core;
        if core.window_wants_main_thread.swap(false, Ordering::AcqRel) {
            // No borrow is held across the call: the window may ask the host
            // for a resize, and a host may answer that synchronously.
            let window = self.gui.try_borrow().ok().and_then(|gui| gui.window.clone());
            if let Some(w) = window {
                w.host_main_thread_callback();
            }
        }
        if core.values_changed.swap(false, Ordering::AcqRel) {
            // The editor loaded a patch. The values changed without the host
            // asking for it and are not automation: it re-reads them, and
            // its project has something new to save.
            if let Some(ext) = self.host.get_extension::<HostParams>() {
                ext.rescan(&self.host, ParamRescanFlags::VALUES);
            }
            if let Some(ext) = self.host.get_extension::<HostState>() {
                ext.mark_dirty(&self.host);
            }
        }
        core.pump_backlog();
        // Edits are waiting and the host is not processing (the plugin is
        // inactive, or told the host it may sleep, or no audio block ran
        // since the last service): it has to be asked to flush. While it is
        // processing, `process` delivers them and nothing is requested.
        let blocks = core.blocks.load(Ordering::Relaxed);
        let stalled = self.service_blocks.replace(blocks) == blocks;
        if core.has_pending_edits() && (stalled || !core.active.load(Ordering::Acquire) || core.asleep.load(Ordering::Acquire)) {
            if let Some(ext) = self.host.get_extension::<HostParams>() {
                ext.request_flush(&self.shared.host);
            }
        }
    }

    fn close_window(&self) {
        // Dropping the last reference closes the window.
        let window = self.gui.borrow_mut().window.take();
        drop(window);
    }

    fn stop_timer(&self) {
        if let Some(id) = self.timer.take() {
            if let Some(ext) = self.host.get_extension::<HostTimer>() {
                let _ = ext.unregister_timer(&self.host, id);
            }
        }
    }
}

impl<'a> PluginMainThread<'a, Shared<'a>> for MainThread<'a> {
    fn on_main_thread(&self) {
        self.service();
    }
}

impl Drop for MainThread<'_> {
    fn drop(&mut self) {
        // Close the editor (and its thread) first, then forbid host calls.
        self.close_window();
        self.stop_timer();
        self.shared.core.host.store(std::ptr::null_mut(), Ordering::Release);
    }
}

/// The port type CLAP names for a channel count this plugin offers.
fn port_type(channels: usize) -> AudioPortType<'static> {
    if channels == 1 {
        AudioPortType::MONO
    } else {
        AudioPortType::STEREO
    }
}

/// The one port of each direction, for a layout of `channels` channels.
/// Input and output have the same shape and may share their buffers.
fn write_port(channels: usize, is_input: bool, writer: &mut AudioPortInfoWriter) {
    writer.set(&AudioPortInfo {
        id: ClapId::new(0),
        name: if is_input { b"Input" } else { b"Output" },
        channel_count: channels as u32,
        flags: AudioPortFlags::IS_MAIN,
        port_type: Some(port_type(channels)),
        in_place_pair: Some(ClapId::new(0)),
    });
}

/// Channels of a port configuration ID this plugin offers.
fn config_channels(config_id: ClapId) -> Option<usize> {
    match config_id.get() {
        CONFIG_STEREO => Some(2),
        CONFIG_MONO => Some(1),
        _ => None,
    }
}

impl PluginAudioPortsImpl for MainThread<'_> {
    fn count(&self, _is_input: bool) -> u32 {
        // An effect: one main input, one main output.
        1
    }

    fn get(&self, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if index == 0 {
            write_port(self.channels.get(), is_input, writer);
        }
    }
}

impl PluginAudioPortsConfigImpl for MainThread<'_> {
    fn count(&self) -> u32 {
        2
    }

    fn get(&self, index: u32, writer: &mut AudioPortConfigWriter) {
        let (id, name, channels): (u32, &[u8], usize) = match index {
            0 => (CONFIG_STEREO, b"Stereo", 2),
            1 => (CONFIG_MONO, b"Mono", 1),
            _ => return,
        };
        let port = Some(MainPortInfo { channel_count: channels as u32, port_type: Some(port_type(channels)) });
        writer.write(&AudioPortsConfiguration {
            id: ClapId::new(id),
            name,
            input_port_count: 1,
            output_port_count: 1,
            main_input: port,
            main_output: port,
        });
    }

    /// Mono to mono or stereo to stereo, chosen while the plugin is
    /// deactivated (clack refuses the call otherwise); the next activation
    /// prepares the engine for it.
    fn select(&self, config_id: ClapId) -> Result<(), PluginError> {
        let channels = config_channels(config_id).ok_or(PluginError::Message("unknown audio port configuration"))?;
        self.channels.set(channels);
        Ok(())
    }
}

impl PluginAudioPortsConfigInfoImpl for MainThread<'_> {
    fn current_config(&self) -> Option<ClapId> {
        Some(ClapId::new(self.channels.get() as u32))
    }

    fn get(&self, config_id: ClapId, index: u32, is_input: bool, writer: &mut AudioPortInfoWriter) {
        if let (Some(channels), 0) = (config_channels(config_id), index) {
            write_port(channels, is_input, writer);
        }
    }
}

impl PluginLatencyImpl for MainThread<'_> {
    fn get(&self) -> u32 {
        // The FFT size: 2048 frames at every rate, for every patch, Mix and
        // Bypass state. It never changes, so `clap_host_latency.changed` is
        // never called.
        mut_core::LATENCY_FRAMES
    }
}

fn module_of(group: Group) -> &'static [u8] {
    match group {
        Group::Warp => b"Warp",
        Group::Replication => b"Replication",
        Group::Diffusion => b"Diffusion",
        Group::Erosion => b"Erosion",
        Group::Phase => b"Phase",
        Group::Motion => b"Motion",
        Group::Feedback => b"Feedback",
        Group::Protect => b"Protect",
        Group::Output => b"Output",
    }
}

/// What a host is told about a parameter. Every parameter is automatable;
/// the three discrete ones are stepped; Warp Mode is a choice among names;
/// Bypass is the parameter a host may tie to its own bypass control.
fn info_flags(d: &ParamDesc) -> ParamInfoFlags {
    let mut flags = ParamInfoFlags::IS_AUTOMATABLE;
    if d.is_stepped() {
        flags |= ParamInfoFlags::IS_STEPPED;
    }
    if d.kind == Kind::Choice {
        flags |= ParamInfoFlags::IS_ENUM;
    }
    if d.id == ParamId::Bypass {
        flags |= ParamInfoFlags::IS_BYPASS;
    }
    flags
}

impl PluginMainThreadParams for MainThread<'_> {
    fn count(&self) -> u32 {
        PARAM_COUNT as u32
    }

    fn get_info(&self, param_index: u32, info: &mut ParamInfoWriter) {
        let Some(d) = DESCRIPTORS.get(param_index as usize) else { return };
        info.set(&ParamInfo {
            id: clap_id(d.id),
            flags: info_flags(d),
            cookie: Cookie::empty(),
            name: d.name.as_bytes(),
            module: module_of(d.group),
            min_value: d.min,
            max_value: d.max,
            default_value: d.default,
        });
    }

    fn get_value(&self, param_id: ClapId) -> Option<f64> {
        let id = ParamId::from_id(param_id.get())?;
        Some(self.shared.core.params.get(id))
    }

    fn value_to_text(&self, param_id: ClapId, value: f64, writer: &mut ParamDisplayWriter) -> std::fmt::Result {
        let id = ParamId::from_id(param_id.get()).ok_or(std::fmt::Error)?;
        if !value.is_finite() {
            return Err(std::fmt::Error);
        }
        writer.write_str(&id.desc().format_plain(value))
    }

    fn text_to_value(&self, param_id: ClapId, text: &CStr) -> Option<f64> {
        let id = ParamId::from_id(param_id.get())?;
        id.desc().parse_plain(text.to_str().ok()?)
    }

    /// Flush while the plugin is not processing: host values go straight to
    /// the shared store, editor edits are reported to the host.
    fn flush(&self, input: &InputEvents, output: &mut OutputEvents) {
        main_thread_flush(&self.shared.core, input, output);
    }
}

/// The main thread's flush while the plugin is inactive: the editor's queued
/// edits are reported to the host (and are what the store holds), then the
/// host's values are written to the store, under the same admission rule as
/// a flush on the audio thread: all of them or none.
#[doc(hidden)]
pub fn main_thread_flush(core: &Core, input: &InputEvents, output: &mut OutputEvents) {
    // Main thread, like state loading: the current generation is exact
    // unless the editor loads a patch at this very moment, and then its
    // values are in the store already.
    let epoch = core.epoch();
    loop {
        core.pump_backlog();
        let Some(e) = core.queue.peek() else { break };
        let id = clap_id(e.id);
        match e.kind {
            EditKind::Begin | EditKind::End => {
                let pushed = if e.kind == EditKind::Begin {
                    output.try_push(ParamGestureBeginEvent::new(0, id))
                } else {
                    output.try_push(ParamGestureEndEvent::new(0, id))
                };
                if !core.host_took(pushed.is_ok()) {
                    break;
                }
            }
            // An edit that predates a patch load is superseded by it.
            EditKind::Value if e.epoch != epoch => {}
            EditKind::Value => {
                // The store has it already (`Port::set`), unless a restore
                // that was settled at deactivation overwrote it: the edit is
                // newer than that restore.
                core.params.set(e.id, e.value);
                let pushed = output.try_push(ParamValueEvent::new(0, id, Pckn::match_all(), e.value));
                if !core.host_took(pushed.is_ok()) {
                    // The host's queue is full: this value and what follows
                    // stay queued for the next flush or block, in order.
                    break;
                }
            }
        }
        let _ = core.queue.pop();
    }
    // The same budget and the same rule as a call on the audio thread.
    let mut list = EventList::with_capacity(input.len() as usize);
    gather(input, &mut list);
    if validate(list.as_slice(), 0).is_err() {
        core.rejected_calls.fetch_add(1, Ordering::Relaxed);
        return;
    }
    // Ordered with an editor patch load, like every other write that is not
    // the audio thread's.
    let _ordered = lock(&core.mailbox_writer);
    publish_params(&list, &core.params);
}

impl PluginStateImpl for MainThread<'_> {
    fn save(&self, output: &mut OutputStream) -> Result<(), PluginError> {
        // The shared store is the patch: it includes host automation and
        // editor edits whether or not audio is running. Read under the lock
        // of the threads that replace it as a whole, so a save never mixes
        // two patches.
        let core = &self.shared.core;
        let patch = {
            let ordered = lock(&core.mailbox_writer);
            core.coherent_patch(&ordered)
        };
        output.write_all(&state_to_bytes(&patch))?;
        Ok(())
    }

    fn load(&self, input: &mut InputStream) -> Result<(), PluginError> {
        // Bounded read: one byte past the limit is enough to know it is too big.
        let mut bytes = Vec::new();
        input.take(MAX_STATE_BYTES as u64 + 1).read_to_end(&mut bytes)?;
        // Validate completely before touching anything.
        let patch = state_from_bytes(&bytes)?;
        self.shared.core.post_restore(&patch);
        // Parameter values changed without the host asking for it: CLAP
        // requires the plugin to tell the host to re-read them.
        if let Some(ext) = self.host.get_extension::<HostParams>() {
            ext.rescan(&self.host, ParamRescanFlags::VALUES);
        }
        Ok(())
    }
}

impl PluginTimerImpl for MainThread<'_> {
    fn on_timer(&self, timer_id: TimerId) {
        if self.timer.get() == Some(timer_id) {
            self.service();
        }
    }
}

/// The X11 parent of an editor from the handle a host passed. An X11 window
/// ID has 32 bits; anything wider is not one, and must not be cut down to
/// some other window's ID.
#[doc(hidden)]
pub fn x11_parent(handle: u64) -> Option<ParentWindow> {
    u32::try_from(handle).ok().map(ParentWindow::X11)
}

fn platform_api() -> Option<GuiApiType<'static>> {
    if cfg!(target_os = "linux") {
        Some(GuiApiType::X11)
    } else if cfg!(target_os = "windows") {
        Some(GuiApiType::WIN32)
    } else {
        None
    }
}

impl PluginGuiImpl for MainThread<'_> {
    fn is_api_supported(&self, configuration: GuiConfiguration) -> bool {
        // Embedded only: a floating editor would need its own top-level
        // window and event loop, which this plugin does not create.
        !configuration.is_floating && Some(configuration.api_type) == platform_api()
    }

    fn get_preferred_api(&self) -> Option<GuiConfiguration<'_>> {
        platform_api().map(|api_type| GuiConfiguration { api_type, is_floating: false })
    }

    fn create(&self, configuration: GuiConfiguration) -> Result<(), PluginError> {
        if !self.is_api_supported(configuration) {
            return Err(PluginError::Message("unsupported GUI configuration"));
        }
        let mut gui = self.gui.borrow_mut();
        if gui.created {
            return Err(PluginError::Message("GUI already created"));
        }
        gui.created = true;
        gui.size = None;
        drop(gui);
        // Without timer support the window is still serviced through
        // `request_callback` / `on_main_thread`.
        if self.timer.get().is_none() {
            if let Some(ext) = self.host.get_extension::<HostTimer>() {
                self.timer.set(ext.register_timer(&self.host, TIMER_MS).ok());
            }
        }
        Ok(())
    }

    fn destroy(&self) {
        self.close_window();
        self.stop_timer();
        let mut gui = self.gui.borrow_mut();
        gui.created = false;
        gui.size = None;
    }

    fn set_scale(&self, scale: f64) -> Result<(), PluginError> {
        if !(scale.is_finite() && (0.25..=8.0).contains(&scale)) {
            return Err(PluginError::Message("unsupported scale"));
        }
        self.gui.borrow_mut().scale = scale;
        Ok(())
    }

    fn get_size(&self) -> Option<GuiSize> {
        let gui = self.gui.borrow();
        if !gui.created {
            return None;
        }
        let (width, height) = gui.window.as_ref().and_then(|w| w.size()).or(gui.size).unwrap_or_else(|| gui.default_size());
        Some(GuiSize { width, height })
    }

    fn can_resize(&self) -> bool {
        true
    }

    fn get_resize_hints(&self) -> Option<GuiResizeHints> {
        Some(GuiResizeHints {
            can_resize_horizontally: true,
            can_resize_vertically: true,
            strategy: clack_extensions::gui::AspectRatioStrategy::Disregard,
        })
    }

    fn adjust_size(&self, size: GuiSize) -> Option<GuiSize> {
        let gui = self.gui.borrow();
        let (min, max) = gui.limits();
        Some(GuiSize { width: size.width.clamp(min.0, max.0), height: size.height.clamp(min.1, max.1) })
    }

    fn set_size(&self, size: GuiSize) -> Result<(), PluginError> {
        let mut gui = self.gui.borrow_mut();
        if !gui.created {
            return Err(PluginError::Message("GUI not created"));
        }
        let (min, max) = gui.limits();
        if size.width < min.0 || size.height < min.1 || size.width > max.0 || size.height > max.1 {
            return Err(PluginError::Message("size outside the supported range"));
        }
        gui.size = Some((size.width, size.height));
        if let Some(w) = &gui.window {
            w.resize(size.width, size.height).map_err(|_| PluginError::Message("resize failed"))?;
        }
        Ok(())
    }

    fn set_parent(&self, window: ClapWindow) -> Result<(), PluginError> {
        let parent = if let Some(id) = window.as_x11_handle() {
            // The CLAP X11 handle is a C `unsigned long`: 64 bits on Linux, 32 on
            // Windows (where this arm is never taken but still compiles).
            #[allow(clippy::unnecessary_cast)]
            x11_parent(id as u64).ok_or(PluginError::Message("the X11 parent handle is not a window ID"))?
        } else if let Some(hwnd) = window.as_win32_hwnd() {
            ParentWindow::Win32(hwnd as isize)
        } else {
            return Err(PluginError::Message("unsupported parent window type"));
        };
        let mut gui = self.gui.borrow_mut();
        if !gui.created {
            return Err(PluginError::Message("GUI not created"));
        }
        if gui.window.is_some() {
            return Err(PluginError::Message("parent already set"));
        }
        let size = gui.size.unwrap_or_else(|| gui.default_size());
        let core = self.shared.core.clone();
        let wake = core.clone();
        let resize = core.clone();
        let hooks = HostHooks {
            call_main_thread: Some(Box::new(move || {
                wake.window_wants_main_thread.store(true, Ordering::Release);
                wake.wake_main_thread();
            })),
            request_resize: Some(Box::new(move |w, h| {
                resize
                    .with_host(|host| match host.get_extension::<HostGui>() {
                        Some(ext) => ext.request_resize(host, w, h).is_ok(),
                        None => false,
                    })
                    .unwrap_or(false)
            })),
            destroyed: None,
        };
        let fallback = (gui.scale > 0.0).then_some(gui.scale);
        let window = EditorWindow::open(parent, size, false, fallback, Arc::new(Port(core.clone())), hooks)
            .map_err(|e| PluginError::Error(format!("could not create the editor window: {e}").into()))?;
        gui.window = Some(Rc::new(window));
        Ok(())
    }

    fn set_transient(&self, _window: ClapWindow) -> Result<(), PluginError> {
        Err(PluginError::Message("floating windows are not supported"))
    }

    fn show(&self) -> Result<(), PluginError> {
        match &self.gui.borrow().window {
            Some(w) => w.show().map_err(|_| PluginError::Message("show failed")),
            None => Err(PluginError::Message("no editor window")),
        }
    }

    fn hide(&self) -> Result<(), PluginError> {
        match &self.gui.borrow().window {
            Some(w) => w.hide().map_err(|_| PluginError::Message("hide failed")),
            None => Err(PluginError::Message("no editor window")),
        }
    }
}

clack_export_entry!(SinglePluginEntry<Mutation>);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_x11_handle_wider_than_a_window_id_is_refused_not_truncated() {
        assert_eq!(x11_parent(0x0040_0003), Some(ParentWindow::X11(0x0040_0003)));
        assert_eq!(x11_parent(u32::MAX as u64), Some(ParentWindow::X11(u32::MAX)));
        // Truncated, this would be window 0x0040_0003 of some other client.
        assert_eq!(x11_parent(0x1_0040_0003), None);
        assert_eq!(x11_parent(u64::MAX), None);
    }
}
