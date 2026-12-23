//! Mutation as a VST3 effect.
//!
//! Two classes, as VST3 intends: an audio [`Processor`] component (one main
//! audio input, one main audio output, no event bus) and an edit
//! [`Controller`]. Like the CLAP adapter this is glue: parameter points are
//! translated into `mut_core::TimedEvent`s with plain values and whole calls
//! go to `Engine::process` or `Engine::flush`.
//!
//! The component/controller hand-over, the COM ownership rules, the editor
//! view and the host-thread rules are adapted from Attractor's
//! `crates/vst3` (same owner and licence; ADR 0001 records the commit); the
//! audio-input side follows Event Horizon's.
//!
//! # Who talks to whom
//!
//! * A gesture in the editor goes to the host through
//!   `IComponentHandler::beginEdit / performEdit / endEdit` and reaches the
//!   processor as sample-accurate `IParameterChanges`, like any automation.
//!   There is no private edit queue on the processor side.
//! * The component state and the controller state are the same canonical
//!   document (`mut_core::state`). The processor is authoritative; the
//!   controller learns a state through `setComponentState`.
//! * Real telemetry (meter, spectral frames, the active sample rate) and
//!   whole-patch loads made in the editor travel over a link ([`ProcLink`])
//!   that the two halves set up through `IConnectionPoint`. The link is
//!   shared memory of one process, so the class is not declared
//!   distributable. If the host does not connect the two halves the editor
//!   says its meters are unavailable; it never shows invented data.
//!
//! # Order and admission of one call's input (TDD section 6)
//!
//! VST3 delivers one queue per parameter with no order between queues. All
//! points are merged into one preallocated array and sorted by sample
//! offset, then parameter ID, then arrival (the points of one queue keep
//! their queue order, so the later point of a queue at one offset wins).
//!
//! At most 4096 queues and 4096 points are examined per call, whatever
//! counts the host declares. A call that offers more, a queue the host
//! cannot hand out, a point it cannot read, a negative count, a non-finite
//! value, a negative offset or an offset beyond the block is never
//! truncated or repaired: the whole set is passed to the engine in a form
//! it rejects, so that it is counted there (`Meter::rejected_event_sets`)
//! and none of it is applied. Audio continues with the previous patch and
//! the values the host reads back do not change. A point of a parameter
//! this build does not have is well-formed: the engine ignores and counts
//! it.
//!
//! **`sampleOffset == numSamples`.** The pinned `vst3` 0.3.0 binding is
//! generated code without the headers' prose and the SDK headers are not on
//! the development machine, so the SDK's wording on the largest legal
//! offset was not read here (an open point for ADR 0005). The adapter
//! therefore does not lean on either reading: an offset equal to the block
//! length is admitted as the end boundary of the block and takes effect
//! with the first sample of the next block, bit-identical to sending it
//! there at offset zero (`mut10_vst3_abi`); anything beyond it, and any
//! negative offset, rejects the set.
//!
//! **Zero samples.** A call with `numSamples == 0` is a parameter flush: the
//! buffers are not looked at, `Engine::flush` applies the points (all at
//! offset zero), no time passes.
//!
//! # Buffers
//!
//! 32-bit samples only. The arrangement is mono to mono or stereo to
//! stereo, chosen with `setBusArrangements` while inactive. In a call with
//! samples the first output bus must offer exactly that many non-null,
//! non-overlapping channels; a missing input bus or a null input channel is
//! silence in. Input and output may be the same buffers (in place),
//! separate, or exactly exchanged between channels (copied through a
//! bounded scratch block by block); an input that overlaps an output
//! without being the same buffer is refused. A refused layout fails before
//! anything of the call is taken: every writable output channel is zeroed,
//! its silence flag is set, the result is `kInvalidArgument`, and the
//! engine, its timeline and the stored values stay as they were.
//!
//! Silence flags are set per output channel only when the engine is quiet
//! (nothing is left to sound) **and** every sample of that channel in this
//! call is exactly zero. Input silence flags are a hint the adapter does
//! not rely on: the samples are read.
//!
//! # State
//!
//! `setState` validates the whole document on the calling thread and
//! changes nothing when it is refused. An accepted patch is posted to a
//! mailbox (`ProcLink::restore`); the audio thread takes the latest post
//! at the start of its next call (a flush included), applies it with
//! `Engine::load_patch` before that call's points (so automation delivered
//! with or after a load wins over it) and only then republishes the stored
//! values. No call waits for, or is skipped because of, a state call.
//!
//! `getState` answers with the posted patch for as long as the audio thread
//! has not applied the latest post in full, and with the stored values
//! after that. So a state saved after a load is that load, whole: never a
//! mixture of two patches (whichever threads load patches meanwhile), and
//! never the load overwritten by values an earlier call was still
//! publishing. A post no call took is settled at deactivation, and the
//! next activation starts from it.
//!
//! # Whole-patch loads from the editor (`HostPort::load_patch`)
//!
//! With the link in place the patch takes the same path as a host state
//! load: it is published in the component's store and posted to the
//! restore mailbox, and the audio thread applies it at the next call
//! boundary as one set with `Engine::load_patch`. The host is then told
//! every value that changed with a `beginEdit / performEdit / endEdit`
//! triple per parameter, queued behind the editor's earlier edits and
//! delivered on the UI thread. `restartComponent(kParamValuesChanged)` is
//! not used for this: a host is free to ignore it (the reference host
//! does), and then its own view of the parameters would stay stale.
//!
//! What VST3's separation makes impossible, stated exactly:
//!
//! * The host hands those values back to the processor as ordinary
//!   parameter points, in a later call than the one that took the mailbox
//!   (the post always precedes the host calls). They are the same values,
//!   so the engine's targets do not move, **as far as the host's normalized
//!   representation returns the same plain value**: every stepped value
//!   does, and so does a continuous value of up to 12 significant digits in
//!   a host that keeps 64-bit normalized values. Otherwise the engine ends
//!   on the host's rounding of the value, as after any automation.
//! * Two loads made within one host round trip: the first load's points can
//!   still be in the host's queue when the second patch is taken, and then
//!   land after it. The engine is on the first patch's values for the
//!   parameters that differ until the second load's points arrive (one or
//!   two calls). The final state is always the last load.
//! * An editor edit already handed to the host but not yet delivered to the
//!   processor when a load is posted is applied after the loaded patch,
//!   like any automation that arrives after a state load. If the load
//!   changes that parameter its point follows and wins.
//! * Without the link (a host that does not connect the two halves) only
//!   the per-parameter path exists. The patch then reaches the engine as
//!   the host delivers it, usually in one call at offset zero, but that is
//!   the host's decision.
//!
//! # Panics
//!
//! None by design on the audio path. The binding's entry points are
//! `extern "system"` functions, so a panic that escaped one would abort the
//! process instead of unwinding into the host (accepted limitation, as in
//! Attractor's ADR 0002).

#![allow(non_snake_case)]
// The generated VST3 bindings use different integer types for the same
// constants on Windows and Linux; casts that are redundant on one platform
// are required on the other.
#![allow(clippy::unnecessary_cast)]

mod util;

use mut_core::engine::{AudioBlock, Engine, Meter, PrepareSpec, MAX_BLOCK, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE};
use mut_core::events::{TimedEvent, MAX_EVENTS};
use mut_core::params::{ParamDesc, ParamId, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::rt::{
    edit_epoch, settle_untaken_restore, EditBacklog, EditEvent, EditKind, Pushed, RestoreMailbox, SharedMeter, SharedParams, TelemetryRing,
};
use mut_core::state::{canonical, state_from_bytes, state_to_bytes, MAX_STATE_BYTES};
use mut_editor::{EditorWindow, HostHooks, HostPort, ParentWindow};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void};
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError, Weak};
use util::{copy_cstring, copy_wstring, cstr_eq, read_stream, read_wstring, write_stream, TryCell};
use vst3::Steinberg::Linux::IRunLoopTrait;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{uid, Class, ComPtr, ComRef, ComWrapper};

const P_CID: [u32; 4] = mut_core::VST3_PROCESSOR_CID;
const C_CID: [u32; 4] = mut_core::VST3_CONTROLLER_CID;

/// Processor class ID: the four words of `mut_core::VST3_PROCESSOR_CID`
/// (ADR 0001). Never change, never reuse.
pub const PROCESSOR_CID: TUID = uid(P_CID[0], P_CID[1], P_CID[2], P_CID[3]);
/// Controller class ID: the four words of `mut_core::VST3_CONTROLLER_CID`.
/// Same rules as [`PROCESSOR_CID`].
pub const CONTROLLER_CID: TUID = uid(C_CID[0], C_CID[1], C_CID[2], C_CID[3]);

/// Sub-categories shown to hosts: an effect (`Fx`), filed under the two
/// predefined VST3 groups closest to a spectral transformer (frequency
/// shifting and moving spectral masks).
pub const SUBCATEGORIES: &str = "Fx|Modulation|Filter";
/// Period of the UI-thread service timer on Linux, in milliseconds.
const TIMER_MS: u64 = 30;
/// Capacity of the controller's backlog of editor edits.
const BACKLOG_CAPACITY: usize = 4096;
/// Queues examined per call. A host has no reason to send more queues than
/// there may be points.
const MAX_QUEUES: usize = MAX_EVENTS;
/// Frames copied at a time when input and output channels are exchanged.
const SCRATCH_FRAMES: usize = 1024;
/// Output buses and channels per bus that are zeroed when a call is refused
/// (the plugin has one bus of at most two channels; a host that passes more
/// still gets them silenced, up to this bound).
const MAX_SILENCED: usize = 32;
const LINK_MESSAGE: &str = "Mutation.Link";
const LINK_TOKEN: &[u8] = b"token\0";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

fn param_from_vst(id: ParamID) -> Option<ParamId> {
    ParamId::from_id(id)
}

fn is_sample32(symbolic: int32) -> bool {
    symbolic as SymbolicSampleSizes == SymbolicSampleSizes_::kSample32
}

// ---------------------------------------------------------------------------
// Processor <-> controller link
// ---------------------------------------------------------------------------

/// The latest whole patch handed to the audio thread.
struct Posted {
    /// Number of posts so far (the mailbox tag of the latest).
    count: u32,
    patch: Patch,
}

/// What the processor shares with the controller of the same instance.
pub struct ProcLink {
    /// The patch the engine holds: what a state save writes once the audio
    /// thread has taken everything that was posted. While the processor is
    /// active only the audio thread writes it (the values it applied, and
    /// the whole patch when it takes a load); otherwise activation and
    /// deactivation do, under `posted`. No two threads ever write whole
    /// patches into it at the same time.
    params: SharedParams,
    /// Whole patches for the audio thread: host state loads and loads made
    /// in the editor.
    mailbox: RestoreMailbox,
    /// The latest post, kept on the non-real-time side: serializes the
    /// writers of `mailbox`, and answers state queries while the audio
    /// thread has not taken that post yet. Never touched by the audio
    /// thread.
    posted: Mutex<Posted>,
    /// Number (the mailbox tag) of the last post `params` reflects in full.
    /// Written by the audio thread after it has republished the patch.
    applied: AtomicU32,
    pub meter: SharedMeter,
    /// Spectral frames for the editor. The engine holds a second reference
    /// while the processor is active.
    pub telemetry: Arc<TelemetryRing>,
    /// Bits of the sample rate the processor is active at; zero when it is
    /// not active.
    rate_bits: AtomicU64,
    /// Calls rendered as silence because the engine was not available to
    /// the audio thread (the host was activating, deactivating or
    /// terminating the processor during `process`, which VST3 forbids).
    /// Their points were not applied. Never expected; counted so that it
    /// cannot happen unnoticed.
    pub skipped_blocks: AtomicU32,
}

impl Default for ProcLink {
    fn default() -> Self {
        ProcLink {
            params: SharedParams::default(),
            mailbox: RestoreMailbox::default(),
            posted: Mutex::new(Posted { count: 0, patch: Patch::default() }),
            applied: AtomicU32::new(0),
            meter: SharedMeter::default(),
            telemetry: Arc::new(TelemetryRing::new(64)),
            rate_bits: AtomicU64::new(0),
            skipped_blocks: AtomicU32::new(0),
        }
    }
}

impl ProcLink {
    /// Replaces the whole patch: it is what a state query answers from
    /// now on, and it is posted for the audio thread, which applies it at
    /// its next call boundary. `patch` is canonical. Never called on the
    /// audio thread.
    fn restore(&self, patch: &Patch) {
        let mut posted = lock(&self.posted);
        posted.count = posted.count.wrapping_add(1);
        posted.patch = *patch;
        self.mailbox.post(patch, posted.count);
    }

    /// The patch as `posted` and `params` have it together. With a post the
    /// audio thread has not taken in full it is that post: older values the
    /// audio thread is still publishing are superseded by it, and `params`
    /// may be in the middle of being rewritten. Otherwise it is `params`,
    /// which then only changes one applied value at a time.
    fn current(&self, posted: &Posted) -> Patch {
        if self.applied.load(Ordering::Acquire) != posted.count {
            posted.patch
        } else {
            self.params.snapshot()
        }
    }

    /// The patch a state save would write now: never half of one patch and
    /// half of another, whichever threads are loading patches meanwhile.
    /// Never called on the audio thread.
    pub fn patch(&self) -> Patch {
        self.current(&lock(&self.posted))
    }

    /// Sample rate the processor is active at.
    pub fn sample_rate(&self) -> Option<f64> {
        match self.rate_bits.load(Ordering::Acquire) {
            0 => None,
            bits => Some(f64::from_bits(bits)),
        }
    }
}

static NEXT_TOKEN: AtomicU64 = AtomicU64::new(1);
static LINKS: Mutex<Vec<(u64, Weak<ProcLink>)>> = Mutex::new(Vec::new());

fn register_link(link: &Arc<ProcLink>) -> u64 {
    let token = NEXT_TOKEN.fetch_add(1, Ordering::Relaxed);
    let mut links = lock(&LINKS);
    links.retain(|(_, w)| w.strong_count() > 0);
    links.push((token, Arc::downgrade(link)));
    token
}

fn find_link(token: u64) -> Option<Arc<ProcLink>> {
    lock(&LINKS).iter().find(|(t, _)| *t == token).and_then(|(_, w)| w.upgrade())
}

/// Attribute list that carries one integer.
struct Attributes {
    token: Cell<i64>,
}

impl Class for Attributes {
    type Interfaces = (IAttributeList,);
}

impl IAttributeListTrait for Attributes {
    unsafe fn setInt(&self, id: *const c_char, value: int64) -> tresult {
        // SAFETY: `id` is a NUL-terminated string per the interface contract.
        if unsafe { cstr_eq(id, "token") } {
            self.token.set(value);
            kResultOk
        } else {
            kResultFalse
        }
    }
    unsafe fn getInt(&self, id: *const c_char, value: *mut int64) -> tresult {
        // SAFETY: `id` is a NUL-terminated string per the interface contract.
        if value.is_null() || !unsafe { cstr_eq(id, "token") } {
            return kResultFalse;
        }
        // SAFETY: `value` was checked for null and is a valid out-pointer.
        unsafe { *value = self.token.get() };
        kResultOk
    }
    unsafe fn setFloat(&self, _id: *const c_char, _value: f64) -> tresult {
        kNotImplemented
    }
    unsafe fn getFloat(&self, _id: *const c_char, _value: *mut f64) -> tresult {
        kNotImplemented
    }
    unsafe fn setString(&self, _id: *const c_char, _string: *const TChar) -> tresult {
        kNotImplemented
    }
    unsafe fn getString(&self, _id: *const c_char, _string: *mut TChar, _size: uint32) -> tresult {
        kNotImplemented
    }
    unsafe fn setBinary(&self, _id: *const c_char, _data: *const c_void, _size: uint32) -> tresult {
        kNotImplemented
    }
    unsafe fn getBinary(&self, _id: *const c_char, _data: *mut *const c_void, _size: *mut uint32) -> tresult {
        kNotImplemented
    }
}

/// Plugin-owned message, so linking does not depend on the host providing
/// an `IMessage` factory.
struct LinkMessage {
    id: std::ffi::CString,
    attributes: ComPtr<IAttributeList>,
}

impl Class for LinkMessage {
    type Interfaces = (IMessage,);
}

impl IMessageTrait for LinkMessage {
    unsafe fn getMessageID(&self) -> FIDString {
        self.id.as_ptr()
    }
    unsafe fn setMessageID(&self, _id: FIDString) {}
    unsafe fn getAttributes(&self) -> *mut IAttributeList {
        self.attributes.as_ptr()
    }
}

// ---------------------------------------------------------------------------
// Processor
// ---------------------------------------------------------------------------

/// One automation point while a call's queues are merged.
#[derive(Clone, Copy)]
struct Point {
    /// Sample offset in the high word, parameter ID in the low word.
    key: u64,
    /// Arrival order. With `key` it makes every sort key distinct, so the
    /// in-place unstable sort is deterministic and keeps queue order.
    seq: u32,
    /// Plain value (NaN for a point that must reject the set).
    value: f64,
}

/// What the engine is never given by a well-behaved host: one of these in
/// the set makes the engine reject (and count) the whole set.
const REJECT: TimedEvent = TimedEvent { offset: 0, id: 0, value: f64::NAN };

struct Audio {
    engine: Option<Engine>,
    /// The call's points while they are merged. Allocated once.
    points: Box<[Point]>,
    /// The call's points as the engine takes them. Allocated once. One
    /// entry more than the engine admits, so that an over-budget set can be
    /// shown to it as what it is.
    events: Box<[TimedEvent]>,
    /// Input frames in transit when the host exchanged the channels.
    scratch: Box<[[f32; SCRATCH_FRAMES]; 2]>,
    restore_seen: u32,
}

#[derive(Clone, Copy)]
struct Setup {
    sample_rate: f64,
    max_block: usize,
    /// 1 (mono to mono) or 2 (stereo to stereo).
    channels: usize,
    active: bool,
}

/// The audio component.
pub struct Processor {
    audio: TryCell<Audio>,
    setup: Mutex<Setup>,
    link: Arc<ProcLink>,
    token: u64,
}

impl Class for Processor {
    type Interfaces = (IComponent, IAudioProcessor, IConnectionPoint, IProcessContextRequirements);
}

impl Processor {
    pub fn new() -> Processor {
        let link = Arc::new(ProcLink::default());
        let token = register_link(&link);
        Processor {
            audio: TryCell::new(Audio {
                engine: None,
                points: vec![Point { key: 0, seq: 0, value: 0.0 }; MAX_EVENTS + 1].into_boxed_slice(),
                events: vec![REJECT; MAX_EVENTS + 1].into_boxed_slice(),
                scratch: Box::new([[0.0; SCRATCH_FRAMES]; 2]),
                restore_seen: 0,
            }),
            setup: Mutex::new(Setup { sample_rate: 48_000.0, max_block: 1024, channels: 2, active: false }),
            link,
            token,
        }
    }

    /// The link to this processor (tests and tools).
    #[doc(hidden)]
    pub fn link(&self) -> &Arc<ProcLink> {
        &self.link
    }
}

impl Default for Processor {
    fn default() -> Self {
        Self::new()
    }
}

impl IPluginBaseTrait for Processor {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        let mut setup = lock(&self.setup);
        // The engine (and its reference to the telemetry ring) is dropped
        // here, on the host's thread.
        self.audio.lock().engine = None;
        setup.active = false;
        self.link.rate_bits.store(0, Ordering::Release);
        kResultOk
    }
}

fn is_audio(media: MediaType) -> bool {
    media as MediaTypes == MediaTypes_::kAudio
}

fn is_input(dir: BusDirection) -> bool {
    dir as BusDirections == BusDirections_::kInput
}

fn is_output(dir: BusDirection) -> bool {
    dir as BusDirections == BusDirections_::kOutput
}

fn arrangement_of(channels: usize) -> SpeakerArrangement {
    if channels == 1 {
        SpeakerArr::kMono
    } else {
        SpeakerArr::kStereo
    }
}

impl IComponentTrait for Processor {
    unsafe fn getControllerClassId(&self, classId: *mut TUID) -> tresult {
        if classId.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; the host passes a valid `TUID` out-pointer.
        unsafe { *classId = CONTROLLER_CID };
        kResultOk
    }

    unsafe fn setIoMode(&self, _mode: IoMode) -> tresult {
        kResultOk
    }

    unsafe fn getBusCount(&self, mediaType: MediaType, dir: BusDirection) -> int32 {
        // An effect: one audio input, one audio output, no event bus.
        if is_audio(mediaType) && (is_input(dir) || is_output(dir)) {
            1
        } else {
            0
        }
    }

    unsafe fn getBusInfo(&self, mediaType: MediaType, dir: BusDirection, index: int32, bus: *mut BusInfo) -> tresult {
        if bus.is_null() || index != 0 || !is_audio(mediaType) || !(is_input(dir) || is_output(dir)) {
            return kInvalidArgument;
        }
        let channels = lock(&self.setup).channels;
        // SAFETY: checked for null; the host passes a valid `BusInfo` out-pointer.
        let bus = unsafe { &mut *bus };
        bus.mediaType = MediaTypes_::kAudio as MediaType;
        bus.channelCount = channels as int32;
        if is_input(dir) {
            bus.direction = BusDirections_::kInput as BusDirection;
            copy_wstring("Input", &mut bus.name);
        } else {
            bus.direction = BusDirections_::kOutput as BusDirection;
            copy_wstring("Output", &mut bus.name);
        }
        bus.busType = BusTypes_::kMain as BusType;
        bus.flags = BusInfo_::BusFlags_::kDefaultActive as u32;
        kResultOk
    }

    unsafe fn getRoutingInfo(&self, _inInfo: *mut RoutingInfo, _outInfo: *mut RoutingInfo) -> tresult {
        kNotImplemented
    }

    unsafe fn activateBus(&self, mediaType: MediaType, dir: BusDirection, index: int32, _state: TBool) -> tresult {
        if is_audio(mediaType) && (is_input(dir) || is_output(dir)) && index == 0 {
            kResultOk
        } else {
            kInvalidArgument
        }
    }

    unsafe fn setActive(&self, state: TBool) -> tresult {
        let mut setup = lock(&self.setup);
        let mut audio = self.audio.lock();
        if state != 0 {
            // The patch and the mailbox position are read together, with
            // the other writers (a state load, a load made in the editor,
            // which may come from the editor's own thread) kept out: a
            // patch posted before this point is the engine's first patch,
            // one posted after it is taken by the first call.
            let patch = {
                let posted = lock(&self.link.posted);
                let patch = self.link.current(&posted);
                self.link.mailbox.skip(&mut audio.restore_seen);
                // No audio thread runs: the store is made whole here.
                self.link.params.set_all(&patch);
                self.link.applied.store(posted.count, Ordering::Release);
                patch
            };
            let spec = PrepareSpec { sample_rate: setup.sample_rate, channels: setup.channels, max_block: setup.max_block };
            // A fresh engine for every activation: everything is allocated
            // here, off the audio thread, and nothing of an earlier sample
            // rate survives. The previous engine, if the host activated
            // twice, is dropped here too.
            match Engine::prepare(spec, &patch) {
                Ok(mut engine) => {
                    engine.set_telemetry(Some(self.link.telemetry.clone()));
                    audio.engine = Some(engine);
                    setup.active = true;
                    self.link.rate_bits.store(spec.sample_rate.to_bits(), Ordering::Release);
                    kResultOk
                }
                Err(_) => {
                    audio.engine = None;
                    setup.active = false;
                    self.link.rate_bits.store(0, Ordering::Release);
                    kResultFalse
                }
            }
        } else {
            // A patch the audio thread never took is republished, so the
            // next activation starts from it (`settle_untaken_restore`).
            {
                let posted = lock(&self.link.posted);
                settle_untaken_restore(&self.link.mailbox, &self.link.params, &mut audio.restore_seen);
                self.link.applied.store(posted.count, Ordering::Release);
            }
            audio.engine = None;
            setup.active = false;
            self.link.rate_bits.store(0, Ordering::Release);
            kResultOk
        }
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        // SAFETY: the host passes a valid stream for the duration of the call.
        let Some(bytes) = (unsafe { read_stream(state, MAX_STATE_BYTES) }) else { return kResultFalse };
        // Validated completely first, on this thread; on any error nothing changes.
        let Ok(patch) = state_from_bytes(&bytes) else { return kResultFalse };
        self.link.restore(&patch);
        kResultOk
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let bytes = state_to_bytes(&self.link.patch());
        // SAFETY: the host passes a valid stream for the duration of the call.
        if unsafe { write_stream(state, &bytes) } {
            kResultOk
        } else {
            kResultFalse
        }
    }
}

/// Sample offset of a point as the engine takes it. A negative offset is
/// outside the block like one past its end: it maps to the largest offset,
/// which the engine's admission check refuses.
fn offset_of(sample_offset: int32) -> u32 {
    u32::try_from(sample_offset).unwrap_or(u32::MAX)
}

/// Merges this call's parameter queues into `events`, ordered by sample
/// offset, then parameter ID, then arrival, and returns how many entries
/// were written (at most `MAX_EVENTS + 1`).
///
/// The traversal is bounded: at most [`MAX_QUEUES`] queues and
/// [`MAX_EVENTS`] points are examined. A set that goes past either bound
/// or holds anything malformed is completed with an entry the engine
/// rejects the whole set for. Nothing is allocated and nothing is written
/// to the store the host reads back.
///
/// # Safety
/// `changes` must be null or a valid `IParameterChanges` for the call.
unsafe fn collect(changes: *mut IParameterChanges, points: &mut [Point], events: &mut [TimedEvent]) -> usize {
    let mut n = 0usize;
    let mut refuse = false;
    // SAFETY: the caller guarantees the pointer is null or valid.
    if let Some(changes) = unsafe { ComRef::from_raw(changes) } {
        // SAFETY: plain query on a valid interface.
        let declared = unsafe { changes.getParameterCount() };
        if declared < 0 || declared as usize > MAX_QUEUES {
            refuse = true;
        }
        'queues: for q in 0..(declared.max(0) as usize).min(MAX_QUEUES) {
            // SAFETY: index is within the count just returned; the result may be null.
            let Some(queue) = (unsafe { ComRef::from_raw(changes.getParameterData(q as int32)) }) else {
                refuse = true;
                continue;
            };
            // SAFETY: plain queries on a valid interface.
            let (raw_id, count) = unsafe { (queue.getParameterId(), queue.getPointCount()) };
            if count < 0 {
                refuse = true;
                continue;
            }
            let desc: Option<&ParamDesc> = param_from_vst(raw_id).map(|id| id.desc());
            for p in 0..count {
                if n == MAX_EVENTS {
                    // One point more than the engine admits is offered.
                    refuse = true;
                    break 'queues;
                }
                let (mut offset, mut value) = (0i32, 0f64);
                // SAFETY: index within the count; both out-pointers are valid locals.
                let read = unsafe { queue.getPoint(p, &mut offset, &mut value) } == kResultOk;
                // The one normalized-to-plain mapping of the schema. A
                // non-finite value (or a point the host could not hand out)
                // stays non-finite and rejects the set in the engine.
                let plain = match (read, desc) {
                    (false, _) => f64::NAN,
                    (true, Some(d)) => d.sanitize_normalized(value).unwrap_or(f64::NAN),
                    (true, None) => value,
                };
                points[n] = Point { key: (offset_of(offset) as u64) << 32 | raw_id as u64, seq: n as u32, value: plain };
                n += 1;
            }
        }
    }
    let merged = &mut points[..n];
    merged.sort_unstable_by_key(|p| (p.key, p.seq));
    for (event, point) in events.iter_mut().zip(merged.iter()) {
        *event = TimedEvent { offset: (point.key >> 32) as u32, id: point.key as u32, value: point.value };
    }
    if refuse {
        events[n] = REJECT;
        n += 1;
    }
    n
}

/// The buffers of one call, checked.
struct Layout {
    /// Output channel pointers (the second is null for mono).
    out: [*mut f32; 2],
    /// Input channel pointers; null is silence.
    inp: [*const f32; 2],
}

/// `true` if the two `frames`-sample buffers share memory.
fn overlap(a: *const f32, b: *const f32, frames: usize) -> bool {
    (a as usize).abs_diff(b as usize) < frames.saturating_mul(std::mem::size_of::<f32>())
}

/// Checks the buffers of a call with samples against the `channels` the
/// engine runs. `None`: the layout cannot be processed.
///
/// # Safety
/// `data` must describe bus arrays as the VST3 contract requires: null, or
/// `numInputs` / `numOutputs` structures whose channel arrays are null or
/// hold `numChannels` pointers. The 32-bit union member must be the active
/// one.
unsafe fn layout(data: &ProcessData, channels: usize, frames: usize) -> Option<Layout> {
    if data.numOutputs < 1 || data.outputs.is_null() {
        return None;
    }
    // SAFETY: the array has at least one element (checked above).
    let output = unsafe { &*data.outputs };
    // SAFETY: the caller guarantees the 32-bit member is the active one.
    let out_array = unsafe { output.__field0.channelBuffers32 };
    if output.numChannels as i64 != channels as i64 || out_array.is_null() {
        return None;
    }
    let mut out = [std::ptr::null_mut::<f32>(); 2];
    for (c, slot) in out.iter_mut().enumerate().take(channels) {
        // SAFETY: the array holds `numChannels == channels` pointers.
        *slot = unsafe { *out_array.add(c) };
        if slot.is_null() {
            return None;
        }
    }
    if channels == 2 && overlap(out[0], out[1], frames) {
        return None;
    }
    let mut inp = [std::ptr::null::<f32>(); 2];
    if data.numInputs >= 1 && !data.inputs.is_null() {
        // SAFETY: the array has at least one element (checked above).
        let input = unsafe { &*data.inputs };
        // SAFETY: the caller guarantees the 32-bit member is the active one.
        let in_array = unsafe { input.__field0.channelBuffers32 };
        // No channels or no channel array: an inactive input, silence in.
        if input.numChannels != 0 && !in_array.is_null() {
            if input.numChannels as i64 != channels as i64 {
                return None;
            }
            for (c, slot) in inp.iter_mut().enumerate().take(channels) {
                // SAFETY: the array holds `numChannels == channels` pointers.
                *slot = unsafe { *in_array.add(c) };
            }
        }
    }
    // An input may be an output buffer itself (in place, or the channels
    // exchanged). Sharing only part of one cannot be processed.
    for i in inp.iter().take(channels).filter(|i| !i.is_null()) {
        for o in out.iter().take(channels) {
            if !std::ptr::eq(*i, *o) && overlap(*i, *o, frames) {
                return None;
            }
        }
    }
    Some(Layout { out, inp })
}

/// Zeroes every output channel a refused or unprocessed call offers and
/// sets its silence flag. Bounded by [`MAX_SILENCED`].
///
/// # Safety
/// As for [`layout`], with `wide` saying which union member is the active
/// one (`true`: 64-bit samples); every non-null channel pointer must
/// address `frames` samples of that size.
unsafe fn silence_outputs(data: &mut ProcessData, frames: usize, wide: bool) {
    if data.numOutputs < 1 || data.outputs.is_null() {
        return;
    }
    for b in 0..(data.numOutputs as usize).min(MAX_SILENCED) {
        // SAFETY: the array holds `numOutputs` bus structures.
        let bus = unsafe { &mut *data.outputs.add(b) };
        // SAFETY: both members are pointers of the same size; reading the
        // array pointer through either is the same value.
        let array = unsafe { bus.__field0.channelBuffers32 };
        let mut flags = 0u64;
        if !array.is_null() {
            for c in 0..(bus.numChannels.max(0) as usize).min(MAX_SILENCED) {
                // SAFETY: the array holds `numChannels` channel pointers.
                let channel = unsafe { *array.add(c) };
                if channel.is_null() {
                    continue;
                }
                // SAFETY: a non-null channel addresses `frames` samples of
                // the declared size (twice the bytes when `wide`).
                unsafe {
                    if wide {
                        std::ptr::write_bytes(channel as *mut f64, 0, frames);
                    } else {
                        std::ptr::write_bytes(channel, 0, frames);
                    }
                }
                flags |= 1 << c;
            }
        }
        bus.silenceFlags = flags;
    }
}

/// Makes the output buffers hold the input (zeros for a missing channel),
/// whatever way the host aliased them.
///
/// # Safety
/// `l` must come from [`layout`] for `channels` and `frames`, with every
/// non-null pointer addressing `frames` samples.
unsafe fn copy_in(l: &Layout, channels: usize, frames: usize, scratch: &mut [[f32; SCRATCH_FRAMES]; 2]) {
    let exchanged = channels == 2 && (std::ptr::eq(l.inp[0], l.out[1]) || std::ptr::eq(l.inp[1], l.out[0]));
    if !exchanged {
        // Every input is its own output (nothing to do) or shares no memory
        // with any output (`layout` refused partial overlaps).
        for c in 0..channels {
            // SAFETY: both buffers address `frames` samples and do not overlap.
            unsafe {
                if l.inp[c].is_null() {
                    std::ptr::write_bytes(l.out[c], 0, frames);
                } else if !std::ptr::eq(l.inp[c], l.out[c]) {
                    std::ptr::copy_nonoverlapping(l.inp[c], l.out[c], frames);
                }
            }
        }
        return;
    }
    // An input channel is the other channel's output: both channels of a
    // block are read before either is written. A write only touches frames
    // of the block just read, so later frames are still the host's input.
    let mut at = 0usize;
    while at < frames {
        let n = (frames - at).min(SCRATCH_FRAMES);
        for c in 0..2 {
            if l.inp[c].is_null() {
                scratch[c][..n].fill(0.0);
            } else {
                // SAFETY: the input addresses `frames` samples; the scratch is this adapter's own memory.
                unsafe { std::ptr::copy_nonoverlapping(l.inp[c].add(at), scratch[c].as_mut_ptr(), n) };
            }
        }
        for c in 0..2 {
            // SAFETY: the output addresses `frames` samples; the scratch is this adapter's own memory.
            unsafe { std::ptr::copy_nonoverlapping(scratch[c].as_ptr(), l.out[c].add(at), n) };
        }
        at += n;
    }
}

impl IAudioProcessorTrait for Processor {
    unsafe fn setBusArrangements(
        &self,
        inputs: *mut SpeakerArrangement,
        numIns: int32,
        outputs: *mut SpeakerArrangement,
        numOuts: int32,
    ) -> tresult {
        if numIns != 1 || numOuts != 1 || inputs.is_null() || outputs.is_null() {
            return kResultFalse;
        }
        // SAFETY: both pointers were checked and point to one element each.
        let (i, o) = unsafe { (*inputs, *outputs) };
        let channels = if i == SpeakerArr::kMono && o == SpeakerArr::kMono {
            1
        } else if i == SpeakerArr::kStereo && o == SpeakerArr::kStereo {
            2
        } else {
            // Mixed, asymmetric and wider layouts: the arrangement stays as it was.
            return kResultFalse;
        };
        let mut setup = lock(&self.setup);
        if setup.active && setup.channels != channels {
            // The engine that is running was built for the other layout;
            // VST3 changes arrangements only while inactive.
            return kResultFalse;
        }
        setup.channels = channels;
        kResultTrue
    }

    unsafe fn getBusArrangement(&self, dir: BusDirection, index: int32, arr: *mut SpeakerArrangement) -> tresult {
        if arr.is_null() || index != 0 || !(is_input(dir) || is_output(dir)) {
            return kInvalidArgument;
        }
        let channels = lock(&self.setup).channels;
        // SAFETY: checked for null; valid out-pointer from the host.
        unsafe { *arr = arrangement_of(channels) };
        kResultOk
    }

    unsafe fn canProcessSampleSize(&self, symbolicSampleSize: int32) -> tresult {
        if is_sample32(symbolicSampleSize) {
            kResultTrue
        } else {
            kResultFalse
        }
    }

    unsafe fn getLatencySamples(&self) -> uint32 {
        // The FFT size: fixed, for every rate, patch, Mix and Bypass.
        mut_core::LATENCY_FRAMES
    }

    unsafe fn setupProcessing(&self, setup: *mut ProcessSetup) -> tresult {
        if setup.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; the host passes a valid `ProcessSetup`.
        let s = unsafe { &*setup };
        if !is_sample32(s.symbolicSampleSize) || s.maxSamplesPerBlock < 1 || s.maxSamplesPerBlock as usize > MAX_BLOCK {
            return kResultFalse;
        }
        if !(s.sampleRate >= MIN_SAMPLE_RATE && s.sampleRate <= MAX_SAMPLE_RATE) {
            return kResultFalse;
        }
        // Taken by the next activation.
        let mut mine = lock(&self.setup);
        mine.sample_rate = s.sampleRate;
        mine.max_block = s.maxSamplesPerBlock as usize;
        kResultOk
    }

    unsafe fn setProcessing(&self, _state: TBool) -> tresult {
        // Nothing to do, and this may be the audio thread. Hosts toggle
        // processing around transport changes; a continuous effect keeps
        // its history through that (a fresh engine comes with `setActive`).
        kResultOk
    }

    unsafe fn process(&self, data: *mut ProcessData) -> tresult {
        if data.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; valid for the duration of the call.
        let data = unsafe { &mut *data };
        if data.numSamples < 0 {
            return kInvalidArgument;
        }
        let frames = data.numSamples as usize;
        if !is_sample32(data.symbolicSampleSize) {
            // Not negotiated (`canProcessSampleSize`, `setupProcessing`).
            // 64-bit buffers are still not left holding stale samples.
            if frames > 0 && data.symbolicSampleSize as SymbolicSampleSizes == SymbolicSampleSizes_::kSample64 {
                // SAFETY: the host declared 64-bit buffers of `numSamples` frames.
                unsafe { silence_outputs(data, frames, true) };
            }
            return kInvalidArgument;
        }
        // The engine belongs to the audio thread while the processor is
        // active; `setActive` and `terminate` are the only other users, and
        // VST3 does not allow them during `process`. This is an atomic flag,
        // not a mutex: one compare-exchange, never a wait. If a host breaks
        // the rule the call renders silence, its points are not applied
        // (the engine is being replaced anyway), and it is counted.
        let Some(mut audio) = self.audio.try_lock() else {
            self.link.skipped_blocks.fetch_add(1, Ordering::Relaxed);
            // SAFETY: the sample size was checked; buffers address `frames` samples.
            unsafe { silence_outputs(data, frames, false) };
            return kResultOk;
        };
        let audio = &mut *audio;
        let Some(engine) = audio.engine.as_mut() else {
            // Not active: every supplied sample is still overwritten.
            // SAFETY: as above.
            unsafe { silence_outputs(data, frames, false) };
            return kResultOk;
        };
        let channels = engine.spec().channels;
        // With samples, the buffers are checked before anything of the call
        // is taken: a refused call leaves the engine, its timeline and the
        // store exactly as they were.
        let buffers = if frames == 0 {
            None
        } else {
            // SAFETY: the sample size was checked; the host's bus structures are valid for the call.
            match unsafe { layout(data, channels, frames) } {
                Some(l) => Some(l),
                None => {
                    // SAFETY: as above.
                    unsafe { silence_outputs(data, frames, false) };
                    return kInvalidArgument;
                }
            }
        };

        if let Some((patch, tag)) = self.link.mailbox.take(&mut audio.restore_seen) {
            // One coherent set at this call's boundary. The history, the
            // phases, the delay and the feedback memory continue; controls
            // move to the loaded values with their usual transitions.
            engine.load_patch(&patch);
            // The store follows, and only then is this post marked as
            // applied: until that mark a state query answers with the
            // posted patch itself, so it never reads the store while it is
            // being rewritten, nor values an earlier call published over
            // an older patch.
            self.link.params.set_all(engine.patch());
            self.link.applied.store(tag, Ordering::Release);
        }
        // SAFETY: the pointer is null or valid during the call.
        let count = unsafe { collect(data.inputParameterChanges, &mut audio.points, &mut audio.events) };
        let events = &audio.events[..count];

        let status = match buffers {
            // A flush: the points apply, no time passes.
            None => engine.flush(events),
            Some(l) => {
                // SAFETY: `l` was checked for this channel count and length.
                unsafe { copy_in(&l, channels, frames, &mut audio.scratch) };
                // The outputs now hold the input and are the only buffers
                // referenced from here on.
                // SAFETY: `layout` made sure the output channels are
                // non-null, address `frames` samples and do not overlap; no
                // reference to an input buffer exists.
                let left = unsafe { std::slice::from_raw_parts_mut(l.out[0], frames) };
                let block = if channels == 2 {
                    // SAFETY: as for `left`.
                    let right = unsafe { std::slice::from_raw_parts_mut(l.out[1], frames) };
                    AudioBlock::StereoInPlace { left, right }
                } else {
                    AudioBlock::MonoInPlace(left)
                };
                let status = engine.process(block, events);
                // A channel is flagged silent only when nothing is left to
                // sound and every sample of it in this call is exactly zero.
                let mut flags = 0u64;
                if status.quiet {
                    for (c, channel) in l.out.iter().enumerate().take(channels) {
                        // SAFETY: the engine's borrow has ended; the channel addresses `frames` samples.
                        let samples = unsafe { std::slice::from_raw_parts(*channel as *const f32, frames) };
                        if samples.iter().all(|x| *x == 0.0) {
                            flags |= 1 << c;
                        }
                    }
                }
                // SAFETY: `layout` checked that `outputs` has at least one element.
                unsafe { (*data.outputs).silenceFlags = flags };
                status
            }
        };
        if !status.events_rejected && status.block_error.is_none() {
            // What the host reads back (and a saved state holds) follows
            // only sets the engine admitted, with the values it holds.
            for e in events {
                if let Some(id) = ParamId::from_id(e.id) {
                    self.link.params.set(id, engine.patch().get(id));
                }
            }
        }
        self.link.meter.publish(&engine.take_meter());
        if status.block_error.is_some() {
            // Cannot happen (the block was built for this engine); if it
            // did, the engine has zeroed the output.
            return kInternalError;
        }
        kResultOk
    }

    unsafe fn getTailSamples(&self) -> uint32 {
        // Conservative and finite for every patch: 512 silent frames until
        // the feedback memory is cleared, plus the window.
        mut_core::TAIL_FRAMES
    }
}

impl IProcessContextRequirementsTrait for Processor {
    unsafe fn getProcessContextRequirements(&self) -> uint32 {
        // No transport dependency: no tempo sync, no position.
        0
    }
}

impl IConnectionPointTrait for Processor {
    unsafe fn connect(&self, other: *mut IConnectionPoint) -> tresult {
        // SAFETY: the host passes null or a valid connection point.
        let Some(other) = (unsafe { ComRef::from_raw(other) }) else { return kInvalidArgument };
        // Tell the controller which processor it belongs to.
        let attributes = ComWrapper::new(Attributes { token: Cell::new(self.token as i64) });
        let Some(attributes) = attributes.to_com_ptr::<IAttributeList>() else { return kResultOk };
        let id = std::ffi::CString::new(LINK_MESSAGE).unwrap_or_default();
        let message = ComWrapper::new(LinkMessage { id, attributes });
        if let Some(message) = message.to_com_ptr::<IMessage>() {
            // SAFETY: `message` is a valid `IMessage` for the duration of the call.
            unsafe { other.notify(message.as_ptr()) };
        }
        kResultOk
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn notify(&self, _message: *mut IMessage) -> tresult {
        kResultOk
    }
}

// ---------------------------------------------------------------------------
// Controller
// ---------------------------------------------------------------------------

/// Host handler pointer that may be used from the editor thread when the
/// host offers no run loop to defer to (see `Port`).
struct Handler(ComPtr<IComponentHandler>);

// SAFETY: the pointer is only used to call `IComponentHandler` methods and
// is released on the UI thread; when a host run loop exists all calls are
// made on the UI thread. Without one (a host that violates the VST3 Linux
// requirement) calls are made from the editor thread, which is the only
// option left and is documented as an accepted limitation.
unsafe impl Send for Handler {}

/// State shared by the controller, its view and the editor port.
pub struct ControllerShared {
    params: SharedParams,
    handler: Mutex<Option<Handler>>,
    /// Editor edits waiting for the UI thread to hand them to the host.
    edits: Mutex<EditBacklog>,
    link: Mutex<Option<Arc<ProcLink>>>,
    window_wants_main_thread: AtomicBool,
    /// Number of state restores (`setComponentState`). Edits carry the value
    /// from when they were made; older ones are dropped at delivery.
    restores: AtomicU32,
    rejected: AtomicU64,
    /// Orders the editor's value edits and whole-patch loads against state
    /// restores. Held by non-real-time threads only, and never while the
    /// host is called.
    order: Mutex<()>,
}

impl ControllerShared {
    fn new() -> ControllerShared {
        ControllerShared {
            params: SharedParams::default(),
            handler: Mutex::new(None),
            edits: Mutex::new(EditBacklog::new(BACKLOG_CAPACITY)),
            link: Mutex::new(None),
            window_wants_main_thread: AtomicBool::new(false),
            restores: AtomicU32::new(0),
            rejected: AtomicU64::new(0),
            order: Mutex::new(()),
        }
    }

    /// The generation tag of the restore count (16 bits, `mut_core::rt`).
    fn epoch(&self) -> u16 {
        edit_epoch(self.restores.load(Ordering::Acquire))
    }

    fn send(&self, e: EditEvent) {
        // A reference of our own, so the lock is not held while the host
        // runs: a host may call `setComponentHandler` or `terminate` from
        // inside its handler.
        let handler = lock(&self.handler).as_ref().map(|h| h.0.clone());
        let Some(handler) = handler else { return };
        let id = e.id.id();
        // SAFETY: `handler` is a valid `IComponentHandler` kept alive by the
        // `ComPtr`; the methods take plain values.
        unsafe {
            match e.kind {
                EditKind::Begin => handler.beginEdit(id),
                EditKind::Value => handler.performEdit(id, e.id.desc().to_normalized(e.value)),
                EditKind::End => handler.endEdit(id),
            };
        }
    }

    /// Delivers queued editor edits to the host. UI thread. A value made
    /// before the latest state restore is dropped (the restored patch is
    /// newer); gesture begin and end are always delivered.
    pub fn drain_edits(&self) {
        loop {
            // The lock is released before the host is called: a host may
            // call straight back into the controller from its handler.
            let next = lock(&self.edits).pop();
            match next {
                Some(e) if e.kind == EditKind::Value && e.epoch != self.epoch() => {}
                Some(e) => self.send(e),
                None => break,
            }
        }
    }

    /// Queues an editor edit for the host. Never calls the host.
    fn submit(&self, e: EditEvent) -> Pushed {
        let pushed = lock(&self.edits).push(e);
        if pushed == Pushed::Rejected {
            self.rejected.fetch_add(1, Ordering::Relaxed);
        }
        pushed
    }

    /// A state arrived from the component: the patch is replaced and every
    /// edit queued before this point is superseded.
    fn restored(&self, patch: &Patch) {
        // Serialized with the editor's edits (see `Port::set`).
        let _ordered = lock(&self.order);
        self.restores.fetch_add(1, Ordering::AcqRel);
        self.params.set_all(patch);
    }

    /// Number of state restores so far.
    pub fn restores(&self) -> u32 {
        self.restores.load(Ordering::Acquire)
    }

    /// The patch the controller holds, read with whole-patch writers (a
    /// restore, a load made on the editor's thread) kept out.
    fn patch(&self) -> Patch {
        let _ordered = lock(&self.order);
        self.params.snapshot()
    }

    /// A whole patch from the editor (see the module documentation).
    /// `false`: nothing was taken and nothing changed.
    fn load(&self, patch: &Patch) -> bool {
        let patch = canonical(patch);
        // Serialized with state restores and the editor's own value edits.
        let _ordered = lock(&self.order);
        let before = self.params.snapshot();
        let epoch = self.epoch();
        {
            // The host is told with one whole gesture per changed
            // parameter. All of them are queued or none is: a load must
            // not be half announced.
            let mut edits = lock(&self.edits);
            let changed = ParamId::ALL.iter().filter(|id| before.get(**id).to_bits() != patch.get(**id).to_bits());
            let open = ParamId::ALL.iter().any(|id| edits.is_open(*id));
            let room = edits.capacity().saturating_sub(edits.len());
            if open || room < 3 * changed.clone().count() {
                // A gesture is open (the port's contract forbids a load
                // then) or the backlog cannot hold the announcement.
                self.rejected.fetch_add(1, Ordering::Relaxed);
                return false;
            }
            for id in changed {
                for (kind, value) in [(EditKind::Begin, 0.0), (EditKind::Value, patch.get(*id)), (EditKind::End, 0.0)] {
                    edits.push(EditEvent { kind, id: *id, value, epoch });
                }
            }
        }
        // What the editor and `getParamNormalized` show from now on.
        self.params.set_all(&patch);
        // The engine gets the patch as one set at its next call boundary.
        // Without a link the queued gestures are the only way to it.
        if let Some(link) = lock(&self.link).as_ref() {
            link.restore(&patch);
        }
        true
    }
}

/// The editor's port. `link` is the processor link as it was when the port
/// was made (the editor opened): the telemetry ring is handed out by
/// reference, which a lock cannot give.
///
/// The last field says who hands queued edits to the host: `true` when a
/// UI-thread timer does (a Linux host with a run loop), `false` when the
/// port does it itself after each frame. It is decided when the editor
/// opens and never changes for that editor: an editor thread that is still
/// on its way out after the view was removed must not find the rule changed
/// and call the host itself.
struct Port(Arc<ControllerShared>, Option<Arc<ProcLink>>, bool);

impl Port {
    fn new(shared: &Arc<ControllerShared>, deferred: bool) -> Port {
        let link = lock(&shared.link).clone();
        Port(shared.clone(), link, deferred)
    }

    /// The link this port was made with, while the controller is still
    /// connected to that same processor.
    fn live_link(&self) -> Option<&Arc<ProcLink>> {
        let mine = self.1.as_ref()?;
        lock(&self.0.link).as_ref().is_some_and(|now| Arc::ptr_eq(now, mine)).then_some(mine)
    }
}

impl HostPort for Port {
    fn param(&self, id: ParamId) -> f64 {
        self.0.params.get(id)
    }
    fn begin(&self, id: ParamId) -> bool {
        self.0.submit(EditEvent { kind: EditKind::Begin, id, value: 0.0, epoch: self.0.epoch() }) != Pushed::Rejected
    }
    fn set(&self, id: ParamId, plain: f64) {
        let Some(plain) = id.desc().sanitize_plain(plain) else { return };
        // Serialized with state restores (`restored` holds the same lock;
        // the audio thread never does): an edit is made wholly before a
        // restore, which then replaces it in the store and makes it stale
        // in the queue, or wholly after it. No host call is made here.
        let _ordered = lock(&self.0.order);
        let epoch = self.0.epoch();
        // Published before it is queued, so a host value that arrives after
        // the edit was delivered is never overwritten by a late write here.
        let previous = self.0.params.get(id);
        self.0.params.set(id, plain);
        if self.0.submit(EditEvent { kind: EditKind::Value, id, value: plain, epoch }) == Pushed::Rejected {
            // Not queued (the backlog is full): the edit did not happen.
            // Unless the host set another value meanwhile.
            self.0.params.replace_if(id, plain, previous);
        }
    }
    fn end(&self, id: ParamId) {
        self.0.submit(EditEvent { kind: EditKind::End, id, value: 0.0, epoch: self.0.epoch() });
    }
    fn load_patch(&self, patch: &Patch) -> bool {
        // Only queues and posts: the host hears of it at `frame_done` or
        // from the UI-thread timer.
        self.0.load(patch)
    }
    fn meter(&self) -> Option<Option<(Meter, u32)>> {
        lock(&self.0.link).as_ref().map(|l| l.meter.take())
    }
    fn telemetry(&self) -> Option<&TelemetryRing> {
        self.live_link().map(|l| &*l.telemetry)
    }
    fn sample_rate(&self) -> Option<f64> {
        lock(&self.0.link).as_ref().and_then(|l| l.sample_rate())
    }
    fn restore_generation(&self) -> u32 {
        self.0.restores()
    }
    fn rejected_edits(&self) -> u64 {
        self.0.rejected.load(Ordering::Relaxed)
    }
    fn frame_done(&self) {
        // With a run-loop timer the UI thread delivers the queued edits.
        // Without one (Windows, where this is the UI thread; a Linux host
        // without `IRunLoop`) they are delivered here, after the editor has
        // finished its frame.
        if !self.2 {
            self.0.drain_edits();
        }
    }
}

/// The editor port of a controller (what the editor window is given).
#[doc(hidden)]
pub fn editor_port(shared: &Arc<ControllerShared>) -> Arc<dyn HostPort> {
    Arc::new(Port::new(shared, false))
}

/// The edit controller.
pub struct Controller {
    shared: Arc<ControllerShared>,
}

impl Class for Controller {
    type Interfaces = (IEditController, IConnectionPoint);
}

impl Controller {
    pub fn new() -> Controller {
        Controller { shared: Arc::new(ControllerShared::new()) }
    }

    #[doc(hidden)]
    pub fn shared(&self) -> &Arc<ControllerShared> {
        &self.shared
    }
}

impl Default for Controller {
    fn default() -> Self {
        Self::new()
    }
}

impl IPluginBaseTrait for Controller {
    unsafe fn initialize(&self, _context: *mut FUnknown) -> tresult {
        kResultOk
    }
    unsafe fn terminate(&self) -> tresult {
        // Released after the locks are.
        let handler = lock(&self.shared.handler).take();
        let link = lock(&self.shared.link).take();
        drop((handler, link));
        kResultOk
    }
}

/// The text of a value without the unit the host is given separately
/// (`ParameterInfo::units`), so a host that shows "text units" does not
/// show the unit twice. Text without a separate unit ("50.0 %", "Mirror")
/// is the descriptor's text as it is.
fn value_text(d: &ParamDesc, normalized: f64) -> String {
    let text = d.format_normalized(normalized);
    match text.strip_suffix(d.unit) {
        Some(number) if !d.unit.is_empty() => number.trim_end().to_owned(),
        _ => text,
    }
}

impl IEditControllerTrait for Controller {
    unsafe fn setComponentState(&self, state: *mut IBStream) -> tresult {
        // SAFETY: the host passes a valid stream for the duration of the call.
        let Some(bytes) = (unsafe { read_stream(state, MAX_STATE_BYTES) }) else { return kResultFalse };
        // Validated as a whole; a rejected document changes nothing.
        let Ok(patch) = state_from_bytes(&bytes) else { return kResultFalse };
        self.shared.restored(&patch);
        kResultOk
    }

    unsafe fn setState(&self, state: *mut IBStream) -> tresult {
        // The controller has no state of its own: the patch belongs to the
        // component and arrives through `setComponentState`. The document is
        // still validated, so a host learns when it hands over garbage.
        // SAFETY: the host passes a valid stream for the duration of the call.
        let Some(bytes) = (unsafe { read_stream(state, MAX_STATE_BYTES) }) else { return kResultFalse };
        match state_from_bytes(&bytes) {
            Ok(_) => kResultOk,
            Err(_) => kResultFalse,
        }
    }

    unsafe fn getState(&self, state: *mut IBStream) -> tresult {
        let bytes = state_to_bytes(&self.shared.patch());
        // SAFETY: the host passes a valid stream for the duration of the call.
        if unsafe { write_stream(state, &bytes) } {
            kResultOk
        } else {
            kResultFalse
        }
    }

    unsafe fn getParameterCount(&self) -> int32 {
        PARAM_COUNT as int32
    }

    unsafe fn getParameterInfo(&self, paramIndex: int32, info: *mut ParameterInfo) -> tresult {
        let Some(d) = usize::try_from(paramIndex).ok().and_then(|i| DESCRIPTORS.get(i)) else { return kInvalidArgument };
        if info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; valid out-pointer from the host.
        let info = unsafe { &mut *info };
        info.id = d.id.id();
        copy_wstring(d.name, &mut info.title);
        copy_wstring(d.name, &mut info.shortTitle);
        copy_wstring(d.unit, &mut info.units);
        // Warp Mode, Seed and Bypass are whole numbers: `stepCount` steps
        // from the lowest value, mapped by `ParamDesc::to_plain`.
        info.stepCount = d.step_count() as int32;
        info.defaultNormalizedValue = d.default_normalized();
        info.unitId = kRootUnitId;
        let mut flags = ParameterInfo_::ParameterFlags_::kCanAutomate as int32;
        if d.id == ParamId::Bypass {
            flags |= ParameterInfo_::ParameterFlags_::kIsBypass as int32;
        }
        if d.id == ParamId::WarpMode {
            flags |= ParameterInfo_::ParameterFlags_::kIsList as int32;
        }
        info.flags = flags;
        kResultOk
    }

    unsafe fn getParamStringByValue(&self, id: ParamID, valueNormalized: ParamValue, string: *mut String128) -> tresult {
        if string.is_null() || !valueNormalized.is_finite() {
            return kInvalidArgument;
        }
        let Some(pid) = param_from_vst(id) else { return kInvalidArgument };
        // SAFETY: checked for null; valid out-pointer from the host.
        copy_wstring(&value_text(pid.desc(), valueNormalized), unsafe { &mut *string });
        kResultOk
    }

    unsafe fn getParamValueByString(&self, id: ParamID, string: *mut TChar, valueNormalized: *mut ParamValue) -> tresult {
        if valueNormalized.is_null() {
            return kInvalidArgument;
        }
        let Some(pid) = param_from_vst(id) else { return kInvalidArgument };
        // SAFETY: the host passes a NUL-terminated UTF-16 string (or null).
        let Some(text) = (unsafe { read_wstring(string, 256) }) else { return kInvalidArgument };
        match pid.desc().parse_plain(&text) {
            Some(plain) => {
                // SAFETY: checked for null; valid out-pointer from the host.
                unsafe { *valueNormalized = pid.desc().to_normalized(plain) };
                kResultOk
            }
            None => kResultFalse,
        }
    }

    unsafe fn normalizedParamToPlain(&self, id: ParamID, valueNormalized: ParamValue) -> ParamValue {
        param_from_vst(id).map(|p| p.desc().to_plain(valueNormalized)).unwrap_or(valueNormalized)
    }

    unsafe fn plainParamToNormalized(&self, id: ParamID, plainValue: ParamValue) -> ParamValue {
        param_from_vst(id).map(|p| p.desc().to_normalized(plainValue)).unwrap_or(plainValue)
    }

    unsafe fn getParamNormalized(&self, id: ParamID) -> ParamValue {
        param_from_vst(id).map(|p| self.shared.params.normalized(p)).unwrap_or(0.0)
    }

    unsafe fn setParamNormalized(&self, id: ParamID, value: ParamValue) -> tresult {
        let Some(pid) = param_from_vst(id) else { return kInvalidArgument };
        match pid.desc().sanitize_normalized(value) {
            Some(plain) => {
                // A change from the host (automation playback): the editor
                // follows it and nothing is echoed.
                self.shared.params.set(pid, plain);
                kResultOk
            }
            None => kInvalidArgument,
        }
    }

    unsafe fn setComponentHandler(&self, handler: *mut IComponentHandler) -> tresult {
        // SAFETY: the host passes null or a valid handler.
        let handler = unsafe { ComRef::from_raw(handler) }.map(|h| Handler(h.to_com_ptr()));
        // The previous handler is released after the lock is.
        let previous = std::mem::replace(&mut *lock(&self.shared.handler), handler);
        drop(previous);
        kResultOk
    }

    unsafe fn createView(&self, name: FIDString) -> *mut IPlugView {
        // SAFETY: `name` is null or a NUL-terminated string.
        if !unsafe { cstr_eq(name, "editor") } {
            return std::ptr::null_mut();
        }
        let view = ComWrapper::new(View::new(self.shared.clone()));
        match view.to_com_ptr::<IPlugView>() {
            Some(ptr) => {
                // The view asks the host's frame to resize *this* view.
                view.this.set(ptr.as_ptr());
                ptr.into_raw()
            }
            None => std::ptr::null_mut(),
        }
    }
}

impl IConnectionPointTrait for Controller {
    unsafe fn connect(&self, _other: *mut IConnectionPoint) -> tresult {
        kResultOk
    }

    unsafe fn disconnect(&self, _other: *mut IConnectionPoint) -> tresult {
        let link = lock(&self.shared.link).take();
        drop(link);
        kResultOk
    }

    unsafe fn notify(&self, message: *mut IMessage) -> tresult {
        // SAFETY: the host (or the peer) passes null or a valid message.
        let Some(message) = (unsafe { ComRef::from_raw(message) }) else { return kInvalidArgument };
        // SAFETY: plain queries on a valid message; the ID is NUL-terminated.
        let is_link = unsafe { cstr_eq(message.getMessageID(), LINK_MESSAGE) };
        if !is_link {
            return kResultFalse;
        }
        // SAFETY: the attribute list belongs to the message and outlives this call.
        let Some(attrs) = (unsafe { ComRef::from_raw(message.getAttributes()) }) else { return kResultFalse };
        let mut token: int64 = 0;
        // SAFETY: valid NUL-terminated key and a valid out-pointer.
        if unsafe { attrs.getInt(LINK_TOKEN.as_ptr() as *const c_char, &mut token) } != kResultOk {
            return kResultFalse;
        }
        let found = find_link(token as u64);
        let previous = std::mem::replace(&mut *lock(&self.shared.link), found);
        drop(previous);
        kResultOk
    }
}

// ---------------------------------------------------------------------------
// Editor view
// ---------------------------------------------------------------------------

/// Runs UI-thread work for a view from the host's run loop (Linux).
struct Tick {
    shared: Arc<ControllerShared>,
    window: Arc<Mutex<Option<WindowSlot>>>,
}

/// The window lives on the UI thread; the slot is only touched there.
struct WindowSlot(EditorWindow);

// SAFETY: `EditorWindow` is created, used and dropped only on the host's UI
// thread (`attached`, `removed`, `onSize`, the run-loop timer). The mutex
// exists so the type can be shared with the timer object, not to move the
// window between threads.
unsafe impl Send for WindowSlot {}

impl Class for Tick {
    type Interfaces = (Linux::ITimerHandler,);
}

impl Linux::ITimerHandlerTrait for Tick {
    unsafe fn onTimer(&self) {
        if self.shared.window_wants_main_thread.swap(false, Ordering::AcqRel) {
            // The window may ask the host for a resize from in here, and the
            // host may answer by calling the view back (`onSize`, `getSize`)
            // before it returns: those only *try* this lock.
            if let Some(slot) = lock(&self.window).as_ref() {
                slot.0.host_main_thread_callback();
            }
        }
        self.shared.drain_edits();
    }
}

struct View {
    shared: Arc<ControllerShared>,
    window: Arc<Mutex<Option<WindowSlot>>>,
    frame: Rc<RefCell<Option<ComPtr<IPlugFrame>>>>,
    timer: RefCell<Option<(ComPtr<Linux::IRunLoop>, ComPtr<Linux::ITimerHandler>)>>,
    /// Physical size in pixels.
    size: Rc<Cell<(i32, i32)>>,
    scale: Cell<f64>,
    /// This view as the host knows it. Not a counted reference: it is only
    /// passed back to the host's frame while the view is alive.
    this: Rc<Cell<*mut IPlugView>>,
    /// The size the host answered with while it is being asked to resize
    /// this view (`Some(None)`: asked, no answer yet).
    asking: Rc<Cell<Option<Option<(i32, i32)>>>>,
}

impl Class for View {
    type Interfaces = (IPlugView, IPlugViewContentScaleSupport);
}

impl View {
    fn new(shared: Arc<ControllerShared>) -> View {
        View {
            shared,
            window: Arc::new(Mutex::new(None)),
            frame: Rc::new(RefCell::new(None)),
            timer: RefCell::new(None),
            size: Rc::new(Cell::new((mut_editor::INITIAL_SIZE.0 as i32, mut_editor::INITIAL_SIZE.1 as i32))),
            scale: Cell::new(1.0),
            this: Rc::new(Cell::new(std::ptr::null_mut())),
            asking: Rc::new(Cell::new(None)),
        }
    }

    fn limits(&self) -> ((i32, i32), (i32, i32)) {
        let s = self.scale.get();
        let px = |v: u32| (v as f64 * s).round() as i32;
        ((px(mut_editor::MIN_SIZE.0), px(mut_editor::MIN_SIZE.1)), (px(mut_editor::MAX_SIZE.0), px(mut_editor::MAX_SIZE.1)))
    }

    /// The window slot, unless this thread already holds it further up the
    /// stack (the host called back from inside a request of the window).
    fn try_window(&self) -> Option<MutexGuard<'_, Option<WindowSlot>>> {
        match self.window.try_lock() {
            Ok(guard) => Some(guard),
            Err(TryLockError::Poisoned(p)) => Some(p.into_inner()),
            Err(TryLockError::WouldBlock) => None,
        }
    }

    fn stop_timer(&self) {
        let timer = self.timer.borrow_mut().take();
        if let Some((run_loop, handler)) = timer {
            // SAFETY: both are valid interfaces; the handler was registered
            // with this run loop.
            unsafe { run_loop.unregisterTimer(handler.as_ptr()) };
        }
    }

    fn close(&self) {
        // The window first: closing it waits until the editor is gone, and
        // on its way out the editor's thread ends an open gesture. With a
        // run-loop timer that end is only queued (the port's rule is fixed
        // for the editor's life), and this thread delivers it below.
        let slot = lock(&self.window).take();
        if let Some(WindowSlot(w)) = slot {
            w.close();
            // No editor is reading the telemetry ring any more.
            if let Some(link) = lock(&self.shared.link).as_ref() {
                link.telemetry.set_enabled(false);
            }
        }
        self.stop_timer();
        // Anything the editor queued just before closing still reaches the host.
        self.shared.drain_edits();
    }

    /// What the editor window calls when it wants another size (physical
    /// pixels): the host's frame is asked with `IPlugFrame::resizeView`.
    /// The window calls it on the host's UI thread (on X11 from
    /// `host_main_thread_callback`, which the run-loop timer runs).
    ///
    /// `true`: the host took the size. `false`: it refused or answered with
    /// another size, and the window goes back to the size it had.
    fn resize_hook(&self) -> Box<dyn FnMut(u32, u32) -> bool> {
        let (frame, size, this, asking) = (self.frame.clone(), self.size.clone(), self.this.clone(), self.asking.clone());
        Box::new(move |width, height| {
            let wanted = (width.min(i32::MAX as u32) as i32, height.min(i32::MAX as u32) as i32);
            // A reference of our own: the host may call `setFrame` from inside.
            let host = frame.borrow().clone();
            let Some(host) = host else {
                // Nobody to ask: the size stands, as if no hook were set.
                size.set(wanted);
                return true;
            };
            if this.get().is_null() || asking.get().is_some() {
                return false;
            }
            let mut rect = ViewRect { left: 0, top: 0, right: wanted.0, bottom: wanted.1 };
            asking.set(Some(None));
            // SAFETY: `host` is a valid frame; `this` is the view the host
            // was given, alive for as long as its window (which owns this
            // closure) exists; `rect` is a valid local.
            let result = unsafe { host.resizeView(this.get(), &mut rect) };
            let answer = asking.replace(None).flatten();
            if result != kResultOk {
                return false;
            }
            match answer {
                // The host resized the view to something else: the window
                // returns to its previous size and the host's next `onSize`
                // sets the one it wants.
                Some(other) if other != wanted => false,
                _ => {
                    size.set(wanted);
                    true
                }
            }
        })
    }
}

impl Drop for View {
    fn drop(&mut self) {
        self.close();
    }
}

fn platform_type() -> Option<&'static str> {
    if cfg!(target_os = "linux") {
        Some("X11EmbedWindowID")
    } else if cfg!(target_os = "windows") {
        Some("HWND")
    } else {
        None
    }
}

impl IPlugViewTrait for View {
    unsafe fn isPlatformTypeSupported(&self, r#type: FIDString) -> tresult {
        let Some(expected) = platform_type() else { return kResultFalse };
        // SAFETY: `type` is null or a NUL-terminated string.
        if unsafe { cstr_eq(r#type, expected) } {
            kResultTrue
        } else {
            kResultFalse
        }
    }

    unsafe fn attached(&self, parent: *mut c_void, r#type: FIDString) -> tresult {
        // SAFETY: forwarded pointer; the callee only compares the string.
        if unsafe { self.isPlatformTypeSupported(r#type) } != kResultTrue || parent.is_null() {
            return kResultFalse;
        }
        match self.try_window() {
            Some(slot) if slot.is_none() => {}
            // Already attached, or called from inside a request of the window.
            _ => return kResultFalse,
        }
        let parent = if cfg!(target_os = "windows") {
            ParentWindow::Win32(parent as isize)
        } else {
            // An X11 window ID has 32 bits; anything wider is not one (and
            // must not be cut down to some other window's ID).
            let Ok(id) = u32::try_from(parent as usize) else { return kResultFalse };
            ParentWindow::X11(id)
        };

        // On Linux the editor draws on its own thread: defer host calls to
        // the host's run loop when it offers one.
        let mut deferred = false;
        if cfg!(target_os = "linux") {
            let run_loop = self.frame.borrow().as_ref().and_then(|f| f.cast::<Linux::IRunLoop>());
            if let Some(run_loop) = run_loop {
                let tick = ComWrapper::new(Tick { shared: self.shared.clone(), window: self.window.clone() });
                if let Some(handler) = tick.to_com_ptr::<Linux::ITimerHandler>() {
                    // SAFETY: valid run loop and handler; the handler stays
                    // alive (held in `self.timer`) until it is unregistered.
                    if unsafe { run_loop.registerTimer(handler.as_ptr(), TIMER_MS) } == kResultOk {
                        deferred = true;
                        *self.timer.borrow_mut() = Some((run_loop, handler));
                    }
                }
            }
        }

        let wake = self.shared.clone();
        let hooks = HostHooks {
            call_main_thread: Some(Box::new(move || wake.window_wants_main_thread.store(true, Ordering::Release))),
            request_resize: Some(self.resize_hook()),
            destroyed: None,
        };
        let (w, h) = self.size.get();
        // Without a usable graphics stack this fails and the view stays
        // detached: the host's generic parameter list keeps working.
        let opened = EditorWindow::open(
            parent,
            (w.max(1) as u32, h.max(1) as u32),
            true,
            Some(self.scale.get()),
            Arc::new(Port::new(&self.shared, deferred)),
            hooks,
        );
        match opened {
            Ok(window) => {
                *lock(&self.window) = Some(WindowSlot(window));
                kResultOk
            }
            Err(_) => {
                self.stop_timer();
                kResultFalse
            }
        }
    }

    unsafe fn removed(&self) -> tresult {
        if self.asking.get().is_some() {
            // Called from inside the window's own resize request: the
            // window cannot be closed under its own feet.
            return kResultFalse;
        }
        self.close();
        kResultOk
    }

    unsafe fn onWheel(&self, _distance: f32) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyDown(&self, _key: char16, _keyCode: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn onKeyUp(&self, _key: char16, _keyCode: int16, _modifiers: int16) -> tresult {
        kResultFalse
    }

    unsafe fn getSize(&self, size: *mut ViewRect) -> tresult {
        if size.is_null() {
            return kInvalidArgument;
        }
        let window = self.try_window().and_then(|slot| slot.as_ref().and_then(|s| s.0.size()));
        let (w, h) = window.map(|(w, h)| (w as i32, h as i32)).unwrap_or(self.size.get());
        // SAFETY: checked for null; valid out-pointer from the host.
        unsafe { *size = ViewRect { left: 0, top: 0, right: w, bottom: h } };
        kResultOk
    }

    unsafe fn onSize(&self, newSize: *mut ViewRect) -> tresult {
        if newSize.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; the host passes a valid rectangle.
        let r = unsafe { *newSize };
        let (w, h) = (r.right - r.left, r.bottom - r.top);
        if w <= 0 || h <= 0 {
            return kInvalidArgument;
        }
        if self.asking.get().is_some() {
            // The host's answer to the window's own request: the window
            // already has the size it asked for, and `resize_hook` compares
            // this answer with it when the host returns.
            self.asking.set(Some(Some((w, h))));
            return kResultOk;
        }
        let Some(slot) = self.try_window() else { return kResultFalse };
        self.size.set((w, h));
        if let Some(slot) = slot.as_ref() {
            if slot.0.resize(w as u32, h as u32).is_err() {
                return kResultFalse;
            }
        }
        kResultOk
    }

    unsafe fn onFocus(&self, _state: TBool) -> tresult {
        kResultOk
    }

    unsafe fn setFrame(&self, frame: *mut IPlugFrame) -> tresult {
        // SAFETY: the host passes null or a valid frame.
        let frame = unsafe { ComRef::from_raw(frame) }.map(|f| f.to_com_ptr());
        // The previous frame is released after the borrow has ended.
        let previous = self.frame.replace(frame);
        drop(previous);
        kResultOk
    }

    unsafe fn canResize(&self) -> tresult {
        kResultTrue
    }

    unsafe fn checkSizeConstraint(&self, rect: *mut ViewRect) -> tresult {
        if rect.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; the host passes a valid rectangle.
        let r = unsafe { &mut *rect };
        let (min, max) = self.limits();
        r.right = r.left + (r.right - r.left).clamp(min.0, max.0);
        r.bottom = r.top + (r.bottom - r.top).clamp(min.1, max.1);
        kResultOk
    }
}

impl IPlugViewContentScaleSupportTrait for View {
    unsafe fn setContentScaleFactor(&self, factor: IPlugViewContentScaleSupport_::ScaleFactor) -> tresult {
        if !(factor.is_finite() && (0.25..=8.0).contains(&factor)) {
            return kInvalidArgument;
        }
        let old = self.scale.replace(factor as f64);
        let detached = self.try_window().is_some_and(|slot| slot.is_none());
        if detached {
            // Keep the default logical size at the new scale.
            let (w, h) = self.size.get();
            let k = factor as f64 / old;
            self.size.set(((w as f64 * k).round() as i32, (h as f64 * k).round() as i32));
        }
        kResultOk
    }
}

// ---------------------------------------------------------------------------
// Factory and module entry points
// ---------------------------------------------------------------------------

struct Factory;

impl Class for Factory {
    type Interfaces = (IPluginFactory2,);
}

const CLASS_PROCESSOR: &str = "Audio Module Class";
const CLASS_CONTROLLER: &str = "Component Controller Class";
/// The SDK revision the siblings report for the pinned `vst3` 0.3.0 binding.
const SDK_VERSION: &str = "VST 3.8.0";

impl IPluginFactoryTrait for Factory {
    unsafe fn getFactoryInfo(&self, info: *mut PFactoryInfo) -> tresult {
        if info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; valid out-pointer from the host.
        let info = unsafe { &mut *info };
        copy_cstring(mut_core::VENDOR, &mut info.vendor);
        copy_cstring(mut_core::URL, &mut info.url);
        copy_cstring("", &mut info.email);
        info.flags = PFactoryInfo_::FactoryFlags_::kUnicode as int32;
        kResultOk
    }

    unsafe fn countClasses(&self) -> int32 {
        2
    }

    unsafe fn getClassInfo(&self, index: int32, info: *mut PClassInfo) -> tresult {
        if info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; valid out-pointer from the host.
        let info = unsafe { &mut *info };
        let (cid, category) = match index {
            0 => (PROCESSOR_CID, CLASS_PROCESSOR),
            1 => (CONTROLLER_CID, CLASS_CONTROLLER),
            _ => return kInvalidArgument,
        };
        info.cid = cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstring(category, &mut info.category);
        copy_cstring(mut_core::PRODUCT_NAME, &mut info.name);
        kResultOk
    }

    unsafe fn createInstance(&self, cid: FIDString, iid: FIDString, obj: *mut *mut c_void) -> tresult {
        if cid.is_null() || iid.is_null() || obj.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: `cid` points to a 16-byte class ID per the interface contract.
        let cid = unsafe { *(cid as *const TUID) };
        let unknown = if cid == PROCESSOR_CID {
            ComWrapper::new(Processor::new()).to_com_ptr::<FUnknown>()
        } else if cid == CONTROLLER_CID {
            ComWrapper::new(Controller::new()).to_com_ptr::<FUnknown>()
        } else {
            None
        };
        match unknown {
            Some(unknown) => {
                let ptr = unknown.as_ptr();
                // SAFETY: `ptr` is a valid COM object; `iid` points to a
                // 16-byte interface ID and `obj` is a valid out-pointer.
                unsafe { ((*(*ptr).vtbl).queryInterface)(ptr, iid as *mut TUID, obj) }
            }
            None => {
                // SAFETY: checked for null above.
                unsafe { *obj = std::ptr::null_mut() };
                kInvalidArgument
            }
        }
    }
}

impl IPluginFactory2Trait for Factory {
    unsafe fn getClassInfo2(&self, index: int32, info: *mut PClassInfo2) -> tresult {
        if info.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null; valid out-pointer from the host.
        let info = unsafe { &mut *info };
        let (cid, category, sub) = match index {
            0 => (PROCESSOR_CID, CLASS_PROCESSOR, SUBCATEGORIES),
            1 => (CONTROLLER_CID, CLASS_CONTROLLER, ""),
            _ => return kInvalidArgument,
        };
        info.cid = cid;
        info.cardinality = PClassInfo_::ClassCardinality_::kManyInstances as int32;
        copy_cstring(category, &mut info.category);
        copy_cstring(mut_core::PRODUCT_NAME, &mut info.name);
        // Not distributable: the two classes share memory (`ProcLink`).
        info.classFlags = 0;
        copy_cstring(sub, &mut info.subCategories);
        copy_cstring(mut_core::VENDOR, &mut info.vendor);
        copy_cstring(mut_core::VERSION, &mut info.version);
        copy_cstring(SDK_VERSION, &mut info.sdkVersion);
        kResultOk
    }
}

/// Standard VST3 factory entry point.
#[no_mangle]
pub extern "system" fn GetPluginFactory() -> *mut IPluginFactory {
    ComWrapper::new(Factory).to_com_ptr::<IPluginFactory>().map(|p| p.into_raw()).unwrap_or(std::ptr::null_mut())
}

/// Linux module entry point.
#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn ModuleEntry(_library_handle: *mut c_void) -> bool {
    true
}

/// Linux module exit point.
#[cfg(target_os = "linux")]
#[no_mangle]
pub extern "system" fn ModuleExit() -> bool {
    true
}

/// Windows module entry point.
#[cfg(target_os = "windows")]
#[no_mangle]
pub extern "system" fn InitDll() -> bool {
    true
}

/// Windows module exit point.
#[cfg(target_os = "windows")]
#[no_mangle]
pub extern "system" fn ExitDll() -> bool {
    true
}

/// Helper for tests and tools: parameter values a controller currently holds.
#[doc(hidden)]
pub fn controller_values(shared: &ControllerShared) -> Patch {
    shared.patch()
}

#[cfg(test)]
mod tests {
    use super::*;
    use vst3::com_scrape_types::Wrapper;

    fn bare(frames: i32, inputs: *mut AudioBusBuffers, outputs: *mut AudioBusBuffers) -> ProcessData {
        ProcessData {
            processMode: 0,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: frames,
            numInputs: if inputs.is_null() { 0 } else { 1 },
            numOutputs: if outputs.is_null() { 0 } else { 1 },
            inputs,
            outputs,
            inputParameterChanges: std::ptr::null_mut(),
            outputParameterChanges: std::ptr::null_mut(),
            inputEvents: std::ptr::null_mut(),
            outputEvents: std::ptr::null_mut(),
            processContext: std::ptr::null_mut(),
        }
    }

    /// A host that touches the engine cell during `process` (forbidden by
    /// VST3) gets silence for that call and a count, never a wait and never
    /// a half-applied call.
    #[test]
    fn a_call_that_finds_the_engine_taken_is_silent_and_counted() {
        let p = Processor::new();
        let (mut l, mut r) = ([0.5f32; 32], [0.5f32; 32]);
        let mut ptrs = [l.as_mut_ptr(), r.as_mut_ptr()];
        let mut bus =
            AudioBusBuffers { numChannels: 2, silenceFlags: 0, __field0: AudioBusBuffers__type0 { channelBuffers32: ptrs.as_mut_ptr() } };
        let mut data = bare(32, std::ptr::null_mut(), &mut bus);
        {
            let _held = p.audio.lock();
            // SAFETY: `data` describes two valid 32-frame buffers that outlive the call.
            assert_eq!(unsafe { p.process(&mut data) }, kResultOk);
        }
        assert!(l.iter().chain(r.iter()).all(|x| *x == 0.0), "every supplied sample is overwritten");
        assert_eq!(bus.silenceFlags, 0b11);
        assert_eq!(p.link.skipped_blocks.load(Ordering::Relaxed), 1);
        // With the cell free again an inactive processor is silent too, and that is not a skipped call.
        l.fill(0.5);
        // SAFETY: as above.
        assert_eq!(unsafe { p.process(&mut data) }, kResultOk);
        assert!(l.iter().all(|x| *x == 0.0));
        assert_eq!(p.link.skipped_blocks.load(Ordering::Relaxed), 1);
    }

    #[test]
    fn overlap_is_about_shared_memory() {
        let buf = [0f32; 64];
        let p = buf.as_ptr();
        assert!(overlap(p, p, 16));
        // SAFETY: both offsets stay inside `buf`.
        let (near, far) = unsafe { (p.add(15), p.add(16)) };
        assert!(overlap(p, near, 16) && overlap(near, p, 16));
        assert!(!overlap(p, far, 16) && !overlap(far, p, 16));
        assert!(!overlap(p, p, 0), "no frames, no shared memory");
    }

    #[test]
    fn value_text_leaves_the_unit_to_the_host() {
        let text = |id: ParamId, plain: f64| value_text(id.desc(), id.desc().to_normalized(plain));
        assert_eq!(text(ParamId::PivotHz, 1000.0), "1000.0");
        assert_eq!(text(ParamId::WetGainDb, -6.0), "-6.0");
        assert_eq!(text(ParamId::DriftBins, 0.25), "+0.25");
        assert_eq!(text(ParamId::Mix, 0.5), "50.0 %", "a text without a separate unit is whole");
        assert_eq!(text(ParamId::WarpMode, 2.0), "Mirror");
        assert_eq!(text(ParamId::Seed, 2026.0), "2026");
        for d in DESCRIPTORS.iter() {
            // What the host shows ("text units") is the descriptor's own text.
            let n = d.to_normalized(d.default);
            let shown = if d.unit.is_empty() { value_text(d, n) } else { format!("{} {}", value_text(d, n), d.unit) };
            assert_eq!(shown, d.format_normalized(n), "{}", d.key);
        }
    }

    /// A host frame that answers a resize request by calling the view back
    /// before it returns, as hosts do.
    struct Frame {
        view: RefCell<Option<ComPtr<IPlugView>>>,
        /// What `resizeView` returns.
        result: Cell<tresult>,
        /// Size passed to `onSize` from inside `resizeView` (`None`: the request's own).
        answer: Cell<Option<(i32, i32)>>,
        calls: Cell<u32>,
    }

    impl Class for Frame {
        type Interfaces = (IPlugFrame,);
    }

    impl IPlugFrameTrait for Frame {
        unsafe fn resizeView(&self, view: *mut IPlugView, newSize: *mut ViewRect) -> tresult {
            self.calls.set(self.calls.get() + 1);
            let mine = self.view.borrow().clone().expect("the frame knows its view");
            assert_eq!(view, mine.as_ptr(), "the view passes itself");
            if self.result.get() != kResultOk {
                return self.result.get();
            }
            // SAFETY: the view passes a valid rectangle.
            let mut rect = unsafe { *newSize };
            if let Some((w, h)) = self.answer.get() {
                rect = ViewRect { left: 0, top: 0, right: w, bottom: h };
            }
            let mut seen = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: valid pointers to locals; re-entrant calls a host makes.
            unsafe {
                assert_eq!(mine.checkSizeConstraint(&mut rect), kResultOk);
                assert_eq!(mine.onSize(&mut rect), kResultOk);
                assert_eq!(mine.getSize(&mut seen), kResultOk);
                assert_eq!(mine.canResize(), kResultTrue);
                assert_eq!(mine.removed(), kResultFalse, "the view cannot be removed from inside its own request");
            }
            kResultOk
        }
    }

    #[test]
    fn a_resize_request_survives_a_host_that_calls_back_before_it_answers() {
        let controller = ComWrapper::new(Controller::new());
        let edit = controller.to_com_ptr::<IEditController>().unwrap();
        // SAFETY: a NUL-terminated name; the result is an owned reference or null.
        let view = unsafe { ComPtr::from_raw(edit.createView(c"editor".as_ptr())) }.expect("the editor view");
        let frame = ComWrapper::new(Frame {
            view: RefCell::new(Some(view.clone())),
            result: Cell::new(kResultOk),
            answer: Cell::new(None),
            calls: Cell::new(0),
        });
        let frame_ptr = frame.to_com_ptr::<IPlugFrame>().unwrap();
        // The hook is the view's own; the window is not needed to exercise it.
        // SAFETY: `view` was created by `createView` above, so it is a `View`
        // inside a `ComWrapper`, and `IPlugView` is the first interface of
        // its header: the interface pointer is the header pointer.
        let inner: &View = unsafe { &*ComWrapper::<View>::data_from_header(view.as_ptr().cast()) };
        let mut hook = inner.resize_hook();
        let size = |v: &ComPtr<IPlugView>| {
            let mut r = ViewRect { left: 0, top: 0, right: 0, bottom: 0 };
            // SAFETY: valid out-pointer.
            assert_eq!(unsafe { v.getSize(&mut r) }, kResultOk);
            (r.right, r.bottom)
        };
        let initial = (mut_editor::INITIAL_SIZE.0 as i32, mut_editor::INITIAL_SIZE.1 as i32);
        assert_eq!(size(&view), initial);
        // No frame: nobody to ask, the size stands.
        assert!(hook(900, 600));
        assert_eq!(size(&view), (900, 600));
        // SAFETY: valid frame pointer.
        assert_eq!(unsafe { view.setFrame(frame_ptr.as_ptr()) }, kResultOk);
        // The host accepts and calls back from inside.
        assert!(hook(1000, 640));
        assert_eq!((frame.calls.get(), size(&view)), (1, (1000, 640)));
        // The host refuses: the size the view reports does not change.
        frame.result.set(kResultFalse);
        assert!(!hook(1200, 800));
        assert_eq!((frame.calls.get(), size(&view)), (2, (1000, 640)));
        // The host answers with another size: refused, to be set by the host's next `onSize`.
        frame.result.set(kResultOk);
        frame.answer.set(Some((800, 560)));
        assert!(!hook(1200, 800));
        assert_eq!(size(&view), (1000, 640));
        let mut r = ViewRect { left: 0, top: 0, right: 800, bottom: 560 };
        // SAFETY: valid rectangle; an ordinary host resize outside any request.
        assert_eq!(unsafe { view.onSize(&mut r) }, kResultOk);
        assert_eq!(size(&view), (800, 560));
        drop(hook);
        // Break the fixture's reference cycle.
        *frame.view.borrow_mut() = None;
        // SAFETY: plain lifecycle calls.
        unsafe {
            view.setFrame(std::ptr::null_mut());
            assert_eq!(view.removed(), kResultOk);
        }
    }
}
