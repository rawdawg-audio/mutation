//! MUT-10 (and the ABI side of MUT-05 … MUT-07): the built module is loaded
//! with `dlopen`, its factory is obtained from the exported
//! `GetPluginFactory`, and the processor and controller are driven through
//! their COM interfaces by a small host written in this file.
//!
//! The audio a host gets through the ABI is compared bit for bit with
//! `mut_core::Engine` fed the same input and the same canonical events
//! block by block. VST3 automation is normalized; the events are written in
//! plain values that survive the normalized round trip exactly (`wire`), so
//! no tolerance is needed anywhere in this file.
#![allow(clippy::unnecessary_cast)] // binding integer types differ per platform
#![allow(non_snake_case)]

use mut_core::analysis::{noise, sine, Rng};
use mut_core::engine::{AudioBlock, Engine, PrepareSpec};
use mut_core::events::{TimedEvent, MAX_EVENTS};
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::presets::FACTORY;
use mut_core::state::{state_from_bytes, state_to_bytes, Preset};
use mut_editor::HostPort;
use mutation_vst3::{ControllerShared, ProcLink, CONTROLLER_CID, PROCESSOR_CID, SUBCATEGORIES};
use std::cell::{Cell, RefCell};
use std::ffi::{c_char, c_void, CStr};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

#[path = "../../../test-support/alloc_guard.rs"]
mod alloc_guard;
use alloc_guard::HeapUse;

#[global_allocator]
static ALLOC: alloc_guard::Counting = alloc_guard::Counting;

const FS: f64 = 48_000.0;
const LATENCY: usize = mut_core::LATENCY_FRAMES as usize;
const K32: i32 = SymbolicSampleSizes_::kSample32 as i32;
const K64: i32 = SymbolicSampleSizes_::kSample64 as i32;

// ---- Host-side objects ------------------------------------------------------

/// In-memory `IBStream`.
struct MemStream {
    data: RefCell<Vec<u8>>,
    pos: Cell<usize>,
}

impl Class for MemStream {
    type Interfaces = (IBStream,);
}

impl IBStreamTrait for MemStream {
    unsafe fn read(&self, buffer: *mut c_void, numBytes: int32, numBytesRead: *mut int32) -> tresult {
        let data = self.data.borrow();
        let n = (numBytes.max(0) as usize).min(data.len() - self.pos.get());
        // SAFETY: the plugin passes a buffer of at least `numBytes` bytes.
        unsafe { std::ptr::copy_nonoverlapping(data[self.pos.get()..].as_ptr(), buffer as *mut u8, n) };
        self.pos.set(self.pos.get() + n);
        if !numBytesRead.is_null() {
            // SAFETY: checked for null.
            unsafe { *numBytesRead = n as int32 };
        }
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, numBytes: int32, numBytesWritten: *mut int32) -> tresult {
        let n = numBytes.max(0) as usize;
        // SAFETY: the plugin passes a buffer of `numBytes` readable bytes.
        let src = unsafe { std::slice::from_raw_parts(buffer as *const u8, n) };
        self.data.borrow_mut().extend_from_slice(src);
        if !numBytesWritten.is_null() {
            // SAFETY: checked for null.
            unsafe { *numBytesWritten = n as int32 };
        }
        kResultOk
    }
    unsafe fn seek(&self, _pos: int64, _mode: int32, _result: *mut int64) -> tresult {
        kNotImplemented
    }
    unsafe fn tell(&self, _pos: *mut int64) -> tresult {
        kNotImplemented
    }
}

fn stream(bytes: &[u8]) -> (ComWrapper<MemStream>, ComPtr<IBStream>) {
    let w = ComWrapper::new(MemStream { data: RefCell::new(bytes.to_vec()), pos: Cell::new(0) });
    let p = w.to_com_ptr::<IBStream>().unwrap();
    (w, p)
}

/// One parameter's points as the host hands them out.
struct Queue {
    id: u32,
    points: Vec<(i32, f64)>,
    /// When not zero, the point count the queue claims to have (a host that lies).
    claim: i32,
    /// `getPoint` calls made (how far a plugin walked a lying queue).
    asked: Cell<u64>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        if self.claim != 0 {
            self.claim
        } else {
            self.points.len() as int32
        }
    }
    unsafe fn getPoint(&self, index: int32, sampleOffset: *mut int32, value: *mut ParamValue) -> tresult {
        self.asked.set(self.asked.get() + 1);
        match usize::try_from(index).ok().and_then(|i| self.points.get(i)) {
            Some((o, v)) => {
                // SAFETY: the plugin passes valid out-pointers.
                unsafe {
                    *sampleOffset = *o;
                    *value = *v;
                }
                kResultOk
            }
            None => kResultFalse,
        }
    }
    unsafe fn addPoint(&self, _sampleOffset: int32, _value: ParamValue, _index: *mut int32) -> tresult {
        kNotImplemented
    }
}

struct Changes {
    queues: Vec<ComPtr<IParamValueQueue>>,
    /// When not zero, the queue count the list claims to have.
    claim: i32,
    /// Index at which the host hands out no queue.
    hole: Option<usize>,
    /// `getParameterData` calls made.
    asked: Cell<u64>,
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        if self.claim != 0 {
            self.claim
        } else {
            self.queues.len() as int32
        }
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        self.asked.set(self.asked.get() + 1);
        if self.hole == usize::try_from(index).ok() {
            return std::ptr::null_mut();
        }
        usize::try_from(index).ok().and_then(|i| self.queues.get(i)).map(|q| q.as_ptr()).unwrap_or(std::ptr::null_mut())
    }
    unsafe fn addParameterData(&self, _id: *const ParamID, _index: *mut int32) -> *mut IParamValueQueue {
        std::ptr::null_mut()
    }
}

fn queue(id: u32, points: Vec<(i32, f64)>) -> ComPtr<IParamValueQueue> {
    ComWrapper::new(Queue { id, points, claim: 0, asked: Cell::new(0) }).to_com_ptr::<IParamValueQueue>().unwrap()
}

/// A change list of exactly these queues, in this order.
fn changes_of(queues: Vec<ComPtr<IParamValueQueue>>) -> ComPtr<IParameterChanges> {
    ComWrapper::new(Changes { queues, claim: 0, hole: None, asked: Cell::new(0) }).to_com_ptr::<IParameterChanges>().unwrap()
}

/// `(parameter ID, sample offset, normalized value)` grouped into one queue
/// per parameter. The queues are handed out in *descending* first-seen
/// order: VST3 promises no order between queues, so the adapter has to
/// merge them itself.
fn changes(points: &[(u32, i32, f64)]) -> ComPtr<IParameterChanges> {
    let mut order: Vec<u32> = Vec::new();
    for (id, _, _) in points.iter() {
        if !order.contains(id) {
            order.push(*id);
        }
    }
    order.reverse();
    changes_of(order.iter().map(|id| queue(*id, points.iter().filter(|p| p.0 == *id).map(|p| (p.1, p.2)).collect())).collect())
}

// ---- Loading ------------------------------------------------------------------

fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = if cfg!(windows) { "mutation_vst3.dll" } else { "libmutation_vst3.so" };
    let path = exe.parent().unwrap().join(name);
    assert!(path.is_file(), "plugin module not found at {}", path.display());
    path
}

struct Module {
    factory: ComPtr<IPluginFactory>,
    _lib: Option<libloading::Library>,
}

/// The same module, linked into this test executable instead of loaded
/// from the shared library.
///
/// A dynamically loaded Rust library carries its own allocator: what it
/// allocates never passes through this executable's counting allocator, so
/// a "no allocation" check through `dlopen` would observe nothing. The
/// adapter's code is therefore also linked statically (the crate is built
/// as a library too) and driven through the same `GetPluginFactory` and
/// the same COM interfaces; then every allocation and every free inside
/// `IAudioProcessor::process` is counted.
fn static_module() -> Module {
    // SAFETY: the crate's own factory function; it returns an owned reference.
    let factory = unsafe { ComPtr::from_raw(mutation_vst3::GetPluginFactory()) }.expect("in-process factory");
    Module { factory, _lib: None }
}

fn load_module() -> Module {
    // SAFETY: loads this repository's own freshly built VST3 module and
    // calls its documented entry points with the documented signatures.
    unsafe {
        let lib = libloading::Library::new(library_path()).expect("module must load");
        #[cfg(target_os = "linux")]
        {
            let entry: libloading::Symbol<unsafe extern "system" fn(*mut c_void) -> bool> =
                lib.get(b"ModuleEntry\0").expect("ModuleEntry export");
            // Hosts may pass NULL here; the module must not depend on the handle.
            assert!(entry(std::ptr::null_mut()));
            let _exit: libloading::Symbol<unsafe extern "system" fn() -> bool> = lib.get(b"ModuleExit\0").expect("ModuleExit export");
        }
        #[cfg(target_os = "windows")]
        {
            let entry: libloading::Symbol<unsafe extern "system" fn() -> bool> = lib.get(b"InitDll\0").expect("InitDll export");
            assert!(entry());
            let _exit: libloading::Symbol<unsafe extern "system" fn() -> bool> = lib.get(b"ExitDll\0").expect("ExitDll export");
        }
        let get: libloading::Symbol<unsafe extern "system" fn() -> *mut IPluginFactory> =
            lib.get(b"GetPluginFactory\0").expect("GetPluginFactory export");
        let factory = ComPtr::from_raw(get()).expect("factory");
        Module { factory, _lib: Some(lib) }
    }
}

fn iid<I: Interface>() -> FIDString {
    std::ptr::from_ref(&I::IID).cast()
}

fn create<I: Interface>(factory: &ComPtr<IPluginFactory>, cid: &TUID) -> Option<ComPtr<I>> {
    let mut obj: *mut c_void = std::ptr::null_mut();
    // SAFETY: valid class and interface IDs and a valid out-pointer.
    let r = unsafe { factory.createInstance(cid.as_ptr(), iid::<I>(), &mut obj) };
    if r != kResultOk {
        return None;
    }
    // SAFETY: on success `obj` is an owned reference to the requested interface.
    unsafe { ComPtr::from_raw(obj as *mut I) }
}

fn cstr(buf: &[c_char]) -> String {
    // SAFETY: the plugin NUL-terminates every fixed string it fills.
    unsafe { CStr::from_ptr(buf.as_ptr()) }.to_str().unwrap().to_owned()
}

fn wstr(buf: &[TChar]) -> String {
    let end = buf.iter().position(|c| *c == 0).unwrap_or(buf.len());
    String::from_utf16(&buf[..end]).unwrap()
}

struct Plugin {
    component: ComPtr<IComponent>,
    processor: ComPtr<IAudioProcessor>,
    controller: ComPtr<IEditController>,
}

fn instantiate(module: &Module) -> Plugin {
    let component = create::<IComponent>(&module.factory, &PROCESSOR_CID).expect("processor instance");
    let processor = component.cast::<IAudioProcessor>().expect("IAudioProcessor");
    // The host asks the component which controller class to create.
    let mut cid: TUID = [0; 16];
    // SAFETY: valid out-pointer.
    assert_eq!(unsafe { component.getControllerClassId(&mut cid) }, kResultOk);
    assert_eq!(cid, CONTROLLER_CID);
    let controller = create::<IEditController>(&module.factory, &cid).expect("controller instance");
    // SAFETY: plain lifecycle calls with a null host context.
    unsafe {
        assert_eq!(component.initialize(std::ptr::null_mut()), kResultOk);
        assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
    }
    Plugin { component, processor, controller }
}

fn arrangement(channels: usize) -> SpeakerArrangement {
    if channels == 1 {
        SpeakerArr::kMono
    } else {
        SpeakerArr::kStereo
    }
}

fn set_arrangement(p: &Plugin, input: SpeakerArrangement, output: SpeakerArrangement) -> tresult {
    let (mut i, mut o) = (input, output);
    // SAFETY: valid pointers to one arrangement each.
    unsafe { p.processor.setBusArrangements(&mut i, 1, &mut o, 1) }
}

fn setup(p: &Plugin, rate: f64, max_block: i32, sample_size: i32) -> tresult {
    let mut s = ProcessSetup {
        processMode: ProcessModes_::kRealtime as i32,
        symbolicSampleSize: sample_size,
        maxSamplesPerBlock: max_block,
        sampleRate: rate,
    };
    // SAFETY: valid pointer to a local.
    unsafe { p.processor.setupProcessing(&mut s) }
}

/// The activation sequence of a host for an insert effect: the arrangement
/// (mono to mono or stereo to stereo), 32-bit samples, real-time mode.
fn activate(p: &Plugin, rate: f64, max_block: i32, channels: usize) -> tresult {
    let r = set_arrangement(p, arrangement(channels), arrangement(channels));
    if r != kResultTrue {
        return kResultFalse;
    }
    // SAFETY: plain calls in the documented order.
    unsafe {
        if p.processor.canProcessSampleSize(K32) != kResultOk {
            return kResultFalse;
        }
        let r = setup(p, rate, max_block, K32);
        if r != kResultOk {
            return r;
        }
        assert_eq!(p.component.activateBus(MediaTypes_::kAudio as i32, BusDirections_::kInput as i32, 0, 1), kResultOk);
        assert_eq!(p.component.activateBus(MediaTypes_::kAudio as i32, BusDirections_::kOutput as i32, 0, 1), kResultOk);
        let r = p.component.setActive(1);
        if r != kResultOk {
            return r;
        }
        // The reference host requires exactly kResultOk here.
        assert_eq!(p.processor.setProcessing(1), kResultOk);
        kResultOk
    }
}

fn deactivate(p: &Plugin) {
    // SAFETY: plain lifecycle calls.
    unsafe {
        p.processor.setProcessing(0);
        assert_eq!(p.component.setActive(0), kResultOk);
    }
}

// ---- One process call -------------------------------------------------------

/// One `IAudioProcessor::process` call as the host builds it.
struct Raw {
    frames: i32,
    sample_size: i32,
    /// Channel pointers of the one input bus (`None`: no input bus at all).
    inputs: Option<Vec<*mut f32>>,
    /// Channel pointers of the one output bus (`None`: no output bus at all).
    outputs: Option<Vec<*mut f32>>,
    /// Channel counts the buses declare, when they are to differ from the pointers.
    declare_in: Option<i32>,
    declare_out: Option<i32>,
    /// The buses exist but carry no channel array.
    no_in_array: bool,
    no_out_array: bool,
    /// Input silence flags the host sets (a hint the plugin must not trust).
    in_flags: u64,
    changes: Option<ComPtr<IParameterChanges>>,
}

impl Raw {
    fn new(frames: i32) -> Raw {
        Raw {
            frames,
            sample_size: K32,
            inputs: None,
            outputs: None,
            declare_in: None,
            declare_out: None,
            no_in_array: false,
            no_out_array: false,
            in_flags: 0,
            changes: None,
        }
    }
}

/// Makes the call and returns the result, the output bus's silence flags,
/// and the heap activity inside `process` (meaningful for the statically
/// linked module only).
fn raw(proc_: &ComPtr<IAudioProcessor>, r: &mut Raw) -> (tresult, u64, HeapUse) {
    let bus = |ptrs: &mut Option<Vec<*mut f32>>, declare: Option<i32>, no_array: bool, flags: u64| {
        ptrs.as_mut().map(|v| AudioBusBuffers {
            numChannels: declare.unwrap_or(v.len() as i32),
            silenceFlags: flags,
            __field0: AudioBusBuffers__type0 { channelBuffers32: if no_array { std::ptr::null_mut() } else { v.as_mut_ptr() } },
        })
    };
    let mut input = bus(&mut r.inputs, r.declare_in, r.no_in_array, r.in_flags);
    // Stale flags: the plugin has to write them, not merely leave them.
    let mut output = bus(&mut r.outputs, r.declare_out, r.no_out_array, 0xdead);
    let mut data = ProcessData {
        processMode: ProcessModes_::kRealtime as i32,
        symbolicSampleSize: r.sample_size,
        numSamples: r.frames,
        numInputs: input.is_some() as i32,
        numOutputs: output.is_some() as i32,
        inputs: input.as_mut().map(|b| b as *mut _).unwrap_or(std::ptr::null_mut()),
        outputs: output.as_mut().map(|b| b as *mut _).unwrap_or(std::ptr::null_mut()),
        inputParameterChanges: r.changes.as_ref().map(|c| c.as_ptr()).unwrap_or(std::ptr::null_mut()),
        outputParameterChanges: std::ptr::null_mut(),
        inputEvents: std::ptr::null_mut(),
        outputEvents: std::ptr::null_mut(),
        processContext: std::ptr::null_mut(),
    };
    // SAFETY: every pointer in `data` refers to a live local or to buffers
    // the caller keeps alive for the duration of the call.
    let (result, heap) = alloc_guard::guarded(|| unsafe { proc_.process(&mut data) });
    (result, output.map(|o| o.silenceFlags).unwrap_or(0), heap)
}

/// How the host lays out its buffers.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Mode {
    /// Input and output are different buffers; the output starts as garbage.
    Separate,
    /// One buffer per channel, processed in place.
    InPlace,
    /// Stereo only: each input channel is the *other* channel's output buffer.
    Exchanged,
}

/// One call with samples. Returns the output channels, the result, the
/// silence flags and the heap activity.
fn block(
    proc_: &ComPtr<IAudioProcessor>,
    mode: Mode,
    input: &[&[f32]],
    points: Option<ComPtr<IParameterChanges>>,
) -> (Vec<Vec<f32>>, tresult, u64, HeapUse) {
    let frames = input[0].len();
    let channels = input.len();
    let mut a: Vec<Vec<f32>> = input.iter().map(|c| c.to_vec()).collect();
    let mut b: Vec<Vec<f32>> = (0..channels).map(|_| vec![9.0f32; frames]).collect();
    let mut r = Raw::new(frames as i32);
    r.changes = points;
    let in_ptrs: Vec<*mut f32> = a.iter_mut().map(|c| c.as_mut_ptr()).collect();
    r.outputs = Some(match mode {
        Mode::Separate => b.iter_mut().map(|c| c.as_mut_ptr()).collect(),
        Mode::InPlace => in_ptrs.clone(),
        Mode::Exchanged => {
            assert_eq!(channels, 2);
            vec![in_ptrs[1], in_ptrs[0]]
        }
    });
    r.inputs = Some(in_ptrs);
    let (result, flags, heap) = raw(proc_, &mut r);
    let out = match mode {
        Mode::Separate => b,
        Mode::InPlace => a,
        Mode::Exchanged => {
            a.swap(0, 1);
            a
        }
    };
    (out, result, flags, heap)
}

// ---- Canonical events and the engine reference --------------------------------

/// `(frame, parameter, plain value)`. The frame counts from the start of the
/// segment the event list belongs to.
type Ev = (usize, P, f64);

/// VST3 automation is normalized: the plain value the plugin ends up with
/// is `to_plain(n)`, and `to_plain(to_normalized(x))` can differ from `x` in
/// the last bit. The canonical events are written in values that survive
/// the wire exactly: a plain value `w` with `to_plain(to_normalized(w)) == w`
/// (found by going round until it stops moving), so the host's normalized
/// point maps back to exactly the plain value the engine reference is given.
fn wire(id: P, plain: f64) -> f64 {
    let d = id.desc();
    let round_trip = |v: f64| d.to_plain(d.to_normalized(v));
    let mut on_the_wire = round_trip(plain);
    for _ in 0..16 {
        let again = round_trip(on_the_wire);
        if again.to_bits() == on_the_wire.to_bits() {
            break;
        }
        on_the_wire = again;
    }
    assert_eq!(round_trip(on_the_wire).to_bits(), on_the_wire.to_bits(), "{}: {plain} has no exact wire value", d.key);
    // What the adapter stores for that normalized value is exactly this plain value.
    assert_eq!(d.sanitize_normalized(d.to_normalized(on_the_wire)), Some(on_the_wire), "{}", d.key);
    on_the_wire
}

/// The canonical order of a VST3 call: by frame, then parameter ID, the
/// points of one parameter at one frame in the order they were written.
/// Every value is replaced by its wire value.
fn canonical(mut events: Vec<Ev>) -> Vec<Ev> {
    for e in events.iter_mut() {
        e.2 = wire(e.1, e.2);
    }
    events.sort_by_key(|e| (e.0, e.1.id()));
    events
}

/// The host form of the events that fall into `pos .. pos + len`.
fn points_in(events: &[Ev], pos: usize, len: usize) -> Vec<(u32, i32, f64)> {
    events.iter().filter(|e| e.0 >= pos && e.0 < pos + len).map(|e| (e.1.id(), (e.0 - pos) as i32, e.1.desc().to_normalized(e.2))).collect()
}

/// The engine form of the same events.
fn timed_in(events: &[Ev], pos: usize, len: usize) -> Vec<TimedEvent> {
    events.iter().filter(|e| e.0 >= pos && e.0 < pos + len).map(|e| TimedEvent::new((e.0 - pos) as u32, e.1, e.2)).collect()
}

/// Renders `input` through an activated processor in the given block
/// sizes (cycled). Returns the output and, per call, its length and
/// silence flags.
fn run(
    proc_: &ComPtr<IAudioProcessor>,
    input: &[Vec<f32>],
    events: &[Ev],
    blocks: &[usize],
    mode: Mode,
) -> (Vec<Vec<f32>>, Vec<(usize, u64)>) {
    let frames = input[0].len();
    let mut out: Vec<Vec<f32>> = input.iter().map(|_| Vec::with_capacity(frames)).collect();
    let mut flags = Vec::new();
    let (mut pos, mut b) = (0usize, 0usize);
    while pos < frames {
        let len = blocks[b % blocks.len()].min(frames - pos);
        b += 1;
        let points = points_in(events, pos, len);
        assert!(points.len() <= MAX_EVENTS, "the test offers {} points in one call", points.len());
        let slices: Vec<&[f32]> = input.iter().map(|c| &c[pos..pos + len]).collect();
        let (got, result, silence, _) = block(proc_, mode, &slices, Some(changes(&points)));
        assert_eq!(result, kResultOk);
        for (o, g) in out.iter_mut().zip(got.iter()) {
            o.extend_from_slice(g);
        }
        flags.push((len, silence));
        pos += len;
    }
    (out, flags)
}

/// A core engine prepared like an activated processor.
fn engine(rate: f64, channels: usize, patch: &Patch) -> Engine {
    Engine::prepare(PrepareSpec { sample_rate: rate, channels, max_block: 1024 }, patch).unwrap()
}

/// The reference: the same input and the same per-call event sets through
/// `mut_core::Engine`, with separate input and output slices.
fn reference(e: &mut Engine, input: &[Vec<f32>], events: &[Ev], blocks: &[usize]) -> Vec<Vec<f32>> {
    let frames = input[0].len();
    let mut out: Vec<Vec<f32>> = input.iter().map(|_| vec![0.0f32; frames]).collect();
    let (mut pos, mut b) = (0usize, 0usize);
    while pos < frames {
        let len = blocks[b % blocks.len()].min(frames - pos);
        b += 1;
        let timed = timed_in(events, pos, len);
        let status = if input.len() == 2 {
            let (l, r) = out.split_at_mut(1);
            e.process(
                AudioBlock::Stereo {
                    in_left: &input[0][pos..pos + len],
                    in_right: &input[1][pos..pos + len],
                    out_left: &mut l[0][pos..pos + len],
                    out_right: &mut r[0][pos..pos + len],
                },
                &timed,
            )
        } else {
            e.process(AudioBlock::Mono { input: &input[0][pos..pos + len], output: &mut out[0][pos..pos + len] }, &timed)
        };
        assert!(!status.events_rejected && status.block_error.is_none(), "the reference refused a call the test meant to be valid");
        pos += len;
    }
    out
}

/// Bit-for-bit equality with a useful message.
#[track_caller]
fn assert_same(got: &[Vec<f32>], want: &[Vec<f32>], what: &str) {
    assert_eq!(got.len(), want.len(), "{what}: channel count");
    for (c, (g, w)) in got.iter().zip(want.iter()).enumerate() {
        assert_eq!(g.len(), w.len(), "{what}: length of channel {c}");
        if let Some(i) = (0..g.len()).find(|i| g[*i].to_bits() != w[*i].to_bits()) {
            panic!("{what}: channel {c} differs at frame {i}: plugin {:e}, engine {:e}", g[i], w[i]);
        }
    }
}

fn differs(a: &[Vec<f32>], b: &[Vec<f32>]) -> bool {
    a.iter().zip(b.iter()).any(|(x, y)| x.iter().zip(y.iter()).any(|(p, q)| p.to_bits() != q.to_bits()))
}

fn peak(x: &[Vec<f32>]) -> f32 {
    x.iter().flat_map(|c| c.iter()).fold(0.0f32, |m, v| m.max(v.abs()))
}

/// Broadband material with tones and a burst: something every operator
/// has work to do on.
fn program(frames: usize, seed: u64, channels: usize) -> Vec<Vec<f32>> {
    (0..channels)
        .map(|c| {
            let n = noise(seed + 17 * c as u64, frames, 0.2);
            let a = sine(frames, 220.0 + 3.0 * c as f64, FS, 0.3, 0.3 * c as f64);
            let b = sine(frames, 3_100.0, FS, 0.15, 1.0);
            (0..frames).map(|i| n[i] + a[i] + if (i / 3000) % 2 == 0 { b[i] } else { 0.0 }).collect()
        })
        .collect()
}

/// The costliest patch: every operator at work, Bend at full warp, the
/// widest diffusion, the feedback cap with drift.
fn worst() -> Patch {
    Patch::default()
        .with(P::WarpMode, 0.0)
        .with(P::WarpMix, 1.0)
        .with(P::WarpShape, 0.5)
        .with(P::Replication, 0.8)
        .with(P::Diffusion, 1.0)
        .with(P::RadiusBins, 12.0)
        .with(P::Erosion, 1.0)
        .with(P::Phase, 1.0)
        .with(P::Feedback, 0.96)
        .with(P::DriftBins, 3.0)
        .with(P::TransientProtect, 0.5)
}

/// Dense automation of every kind of parameter: runs with a point on every
/// sample, changes of the discrete selectors, toggles of Bypass, and
/// several points of one parameter on one sample. At most 4096 points fall
/// into any 4096 frames.
fn dense(frames: usize) -> Vec<Ev> {
    let mut ev: Vec<Ev> = Vec::new();
    let ramp = |ev: &mut Vec<Ev>, id: P, from: usize, to: usize, step: usize, a: f64, b: f64| {
        let mut at = from;
        while at < to.min(frames) {
            let t = (at - from) as f64 / (to - from) as f64;
            ev.push((at, id, a + (b - a) * t));
            at += step;
        }
    };
    ramp(&mut ev, P::Mix, 600, 1_400, 1, 1.0, 0.3);
    ramp(&mut ev, P::Feedback, 1_000, 1_800, 1, 0.96, 0.2);
    ramp(&mut ev, P::WarpShape, 0, 3_000, 3, 0.5, -1.0);
    ramp(&mut ev, P::PivotHz, 0, frames, 37, 300.0, 6_000.0);
    ramp(&mut ev, P::DriftBins, 5_000, 6_000, 1, 3.0, -8.0);
    ramp(&mut ev, P::WetGainDb, 5_500, 6_500, 1, 0.0, 9.0);
    ramp(&mut ev, P::Mix, 6_600, 7_200, 2, 0.3, 1.0);
    ramp(&mut ev, P::EvolutionHz, 0, frames, 101, 0.02, 4.0);
    ramp(&mut ev, P::IntervalSt, 2_000, 9_000, 53, 1.0, 24.0);
    ramp(&mut ev, P::RadiusBins, 0, frames, 211, 12.0, 1.0);
    ramp(&mut ev, P::Density, 3_000, 8_000, 97, 0.05, 0.95);
    ramp(&mut ev, P::TransientProtect, 0, frames, 151, 0.0, 1.0);
    ramp(&mut ev, P::Feedback, 8_000, 11_000, 7, 0.2, 0.96);
    for (at, id, v) in [
        (0, P::Erosion, 0.8),
        (2_048, P::WarpMode, 1.0),
        (2_049, P::WarpMode, 2.0),
        (3_000, P::Seed, 7.0),
        (3_001, P::Seed, 65_535.0),
        (4_095, P::Replication, 0.3),
        (4_096, P::Diffusion, 0.4),
        (4_096, P::Phase, 0.2),
        (4_097, P::WarpMix, 0.6),
        (6_000, P::WarpMode, 0.0),
        (7_000, P::Bypass, 1.0),
        (7_100, P::Bypass, 0.0),
        (7_101, P::Bypass, 1.0),
        (7_500, P::Seed, 0.0),
        (7_650, P::Bypass, 0.0),
        // Several points of one parameter on one sample: the last one stands.
        (9_000, P::Mix, 0.1),
        (9_000, P::Mix, 0.9),
        (9_000, P::Mix, 0.55),
        (9_500, P::Erosion, 0.0),
        (9_500, P::Diffusion, 1.0),
        (10_000, P::Replication, 0.8),
    ] {
        if at < frames {
            ev.push((at, id, v));
        }
    }
    canonical(ev)
}

fn set_component_state(p: &Plugin, patch: &Patch) -> tresult {
    let (_w, s) = stream(&state_to_bytes(patch));
    // SAFETY: valid stream for the call.
    unsafe { p.component.setState(s.as_ptr()) }
}

fn component_state(p: &Plugin) -> Vec<u8> {
    let (w, s) = stream(&[]);
    // SAFETY: valid stream for the call.
    assert_eq!(unsafe { p.component.getState(s.as_ptr()) }, kResultOk);
    let bytes = w.data.borrow().clone();
    bytes
}

fn saved(p: &Plugin) -> Patch {
    state_from_bytes(&component_state(p)).expect("the component writes a valid state")
}

fn controller_patch(p: &Plugin) -> Patch {
    let mut v = Patch::default();
    for d in DESCRIPTORS.iter() {
        // SAFETY: plain query.
        v.0[d.id.index()] = d.to_plain(unsafe { p.controller.getParamNormalized(d.id.id()) });
    }
    v
}

/// A parameter flush: no samples, no buffers.
fn flush(proc_: &ComPtr<IAudioProcessor>, points: &[(u32, i32, f64)]) -> tresult {
    let mut r = Raw::new(0);
    r.changes = Some(changes(points));
    raw(proc_, &mut r).0
}

// ---- Tests ----------------------------------------------------------------

/// The 16 bytes of a class ID given as four big-endian words, in the Linux
/// layout (the digits in order) and in the Windows (COM GUID) layout.
fn layouts(words: [u32; 4]) -> (String, String) {
    let be: Vec<u8> = words.iter().flat_map(|w| w.to_be_bytes()).collect();
    let mut com = be.clone();
    com[0..4].reverse();
    com[4..6].reverse();
    com[6..8].reverse();
    let hex = |b: &[u8]| b.iter().map(|x| format!("{x:02X}")).collect::<String>();
    (hex(&be), hex(&com))
}

#[test]
fn factory_exports_two_classes_with_the_stable_effect_identity() {
    let module = load_module();
    let f = &module.factory;
    // SAFETY: plain factory queries with valid out-pointers.
    unsafe {
        let mut info: PFactoryInfo = std::mem::zeroed();
        assert_eq!(f.getFactoryInfo(&mut info), kResultOk);
        assert_eq!(cstr(&info.vendor), "leo-aa88");
        assert_eq!(cstr(&info.vendor), mut_core::VENDOR);
        assert_eq!(cstr(&info.url), "https://github.com/rawdawg-audio/mutation");
        assert_eq!(f.countClasses(), 2);
        let mut c0: PClassInfo = std::mem::zeroed();
        let mut c1: PClassInfo = std::mem::zeroed();
        assert_eq!(f.getClassInfo(0, &mut c0), kResultOk);
        assert_eq!(f.getClassInfo(1, &mut c1), kResultOk);
        assert_eq!(c0.cid, PROCESSOR_CID);
        assert_eq!(c1.cid, CONTROLLER_CID);
        assert_eq!(cstr(&c0.category), "Audio Module Class");
        assert_eq!(cstr(&c1.category), "Component Controller Class");
        assert_eq!(cstr(&c0.name), "Mutation");
        assert_ne!(f.getClassInfo(2, &mut c0), kResultOk);
        assert_ne!(f.getClassInfo(-1, &mut c0), kResultOk);
        assert_ne!(f.getClassInfo(0, std::ptr::null_mut()), kResultOk);
        let f2 = f.cast::<IPluginFactory2>().expect("IPluginFactory2 (hosts read the sub-categories from it)");
        let mut i2: PClassInfo2 = std::mem::zeroed();
        assert_eq!(f2.getClassInfo2(0, &mut i2), kResultOk);
        let sub = cstr(&i2.subCategories);
        assert_eq!(sub, SUBCATEGORIES);
        assert_eq!(sub.split('|').next(), Some("Fx"), "an effect: the first sub-category is Fx");
        assert!(!sub.split('|').any(|t| t == "Instrument" || t == "Synth"), "not an instrument");
        assert_eq!(cstr(&i2.name), mut_core::PRODUCT_NAME);
        assert_eq!(cstr(&i2.version), mut_core::VERSION);
        assert_eq!(cstr(&i2.version), env!("CARGO_PKG_VERSION"));
        assert_eq!(cstr(&i2.vendor), "leo-aa88");
        assert!(cstr(&i2.sdkVersion).starts_with("VST 3."));
        assert_eq!(i2.cid, PROCESSOR_CID);
        assert_eq!(f2.getClassInfo2(1, &mut i2), kResultOk);
        assert_eq!(cstr(&i2.version), mut_core::VERSION);
        assert_eq!(cstr(&i2.subCategories), "");
        assert_eq!(i2.cid, CONTROLLER_CID);
    }
    // The class IDs are the core's constants, in the byte layout of this platform.
    let processor = layouts(mut_core::VST3_PROCESSOR_CID);
    let controller = layouts(mut_core::VST3_CONTROLLER_CID);
    assert_eq!(processor, ("CEEB768E753BEF1455CB6EBBE98DEA0F".to_owned(), "8E76EBCE3B7514EF55CB6EBBE98DEA0F".to_owned()));
    assert_eq!(controller, ("0C88D8EBC26B04EE3300AAF0F40AC3E6".to_owned(), "EBD8880C6BC2EE043300AAF0F40AC3E6".to_owned()));
    let hex = |cid: &TUID| cid.iter().map(|b| format!("{:02X}", *b as u8)).collect::<String>();
    if cfg!(windows) {
        assert_eq!((hex(&PROCESSOR_CID), hex(&CONTROLLER_CID)), (processor.1, controller.1), "Windows: COM GUID layout");
    } else {
        assert_eq!((hex(&PROCESSOR_CID), hex(&CONTROLLER_CID)), (processor.0, controller.0), "Linux: the digits in order");
    }
    assert_ne!(PROCESSOR_CID, CONTROLLER_CID);
    // Not a sibling's class IDs (Attractor, Mandelbrot, Event Horizon).
    for sibling in [
        vst3::uid(0x1CD9111E, 0x93BB470F, 0xB82722B8, 0xB3ABC044),
        vst3::uid(0x2697D44A, 0xE54047DB, 0x9B1E3E6B, 0xE6DAB6FA),
        vst3::uid(0x7F68D91F, 0x9BEB4C72, 0x92F650C3, 0xA016EF83),
        vst3::uid(0x27C5C640, 0x2B5141BD, 0xB621C5CE, 0x6E5AABC0),
        vst3::uid(0x00414361, 0x6AAF28E0, 0xB1A796E7, 0x250F1D1B),
        vst3::uid(0x637F70B6, 0x675F1420, 0x4F65D500, 0xEEF03D78),
    ] {
        assert!(PROCESSOR_CID != sibling && CONTROLLER_CID != sibling);
    }
    // An unknown class is refused.
    let unknown: TUID = [7; 16];
    assert!(create::<IComponent>(f, &unknown).is_none());
    // The processor does not pretend to be a controller and vice versa.
    assert!(create::<IEditController>(f, &PROCESSOR_CID).is_none());
    assert!(create::<IAudioProcessor>(f, &CONTROLLER_CID).is_none());
    // Distinct objects that find each other only through the class ID.
    let p = instantiate(&module);
    assert!(p.component.cast::<IEditController>().is_none());
    assert!(p.controller.cast::<IComponent>().is_none() && p.controller.cast::<IAudioProcessor>().is_none());
    assert!(p.component.cast::<IConnectionPoint>().is_some() && p.controller.cast::<IConnectionPoint>().is_some());
    assert!(p.component.cast::<IProcessContextRequirements>().is_some());
}

fn bus_info(p: &Plugin, media: i32, dir: i32, index: i32) -> Option<BusInfo> {
    // SAFETY: a zeroed `BusInfo` is a valid value of this plain C struct; valid out-pointer.
    unsafe {
        let mut info: BusInfo = std::mem::zeroed();
        (p.component.getBusInfo(media, dir, index, &mut info) == kResultOk).then_some(info)
    }
}

fn bus_arrangement(p: &Plugin, dir: i32) -> SpeakerArrangement {
    let mut arr: SpeakerArrangement = 0;
    // SAFETY: valid out-pointer.
    assert_eq!(unsafe { p.processor.getBusArrangement(dir, 0, &mut arr) }, kResultOk);
    arr
}

#[test]
fn one_audio_input_one_audio_output_mono_or_stereo_and_32_bit_only() {
    let module = load_module();
    let p = instantiate(&module);
    let (audio, event) = (MediaTypes_::kAudio as i32, MediaTypes_::kEvent as i32);
    let (input, output) = (BusDirections_::kInput as i32, BusDirections_::kOutput as i32);
    // SAFETY: plain queries.
    unsafe {
        assert_eq!(p.component.getBusCount(audio, input), 1);
        assert_eq!(p.component.getBusCount(audio, output), 1);
        assert_eq!(p.component.getBusCount(event, input), 0, "an effect: no event bus");
        assert_eq!(p.component.getBusCount(event, output), 0);
        assert_ne!(p.component.activateBus(event, input, 0, 1), kResultOk);
        assert_ne!(p.component.activateBus(audio, input, 1, 1), kResultOk);
    }
    for (dir, name) in [(input, "Input"), (output, "Output")] {
        let info = bus_info(&p, audio, dir, 0).unwrap();
        assert_eq!((wstr(&info.name).as_str(), info.channelCount, info.direction), (name, 2, dir), "stereo by default");
        assert_eq!(info.busType, BusTypes_::kMain as i32);
        assert_ne!(info.flags & BusInfo_::BusFlags_::kDefaultActive as u32, 0);
        assert_eq!(bus_arrangement(&p, dir), SpeakerArr::kStereo);
    }
    assert!(bus_info(&p, audio, input, 1).is_none() && bus_info(&p, event, input, 0).is_none());
    // SAFETY: null out-pointers are refused, not written.
    unsafe {
        assert_ne!(p.component.getBusInfo(audio, input, 0, std::ptr::null_mut()), kResultOk);
        assert_ne!(p.processor.getBusArrangement(input, 0, std::ptr::null_mut()), kResultOk);
        let mut arr: SpeakerArrangement = 0;
        assert_ne!(p.processor.getBusArrangement(input, 1, &mut arr), kResultOk);
    }

    // Mono to mono and stereo to stereo; the buses then say so.
    assert_eq!(set_arrangement(&p, SpeakerArr::kMono, SpeakerArr::kMono), kResultTrue);
    for dir in [input, output] {
        assert_eq!(bus_arrangement(&p, dir), SpeakerArr::kMono);
        assert_eq!(bus_info(&p, audio, dir, 0).unwrap().channelCount, 1);
    }
    // Everything else is refused and changes nothing.
    let surround: SpeakerArrangement = 0x3f; // L R C LFE Ls Rs
    for (i, o) in [
        (SpeakerArr::kMono, SpeakerArr::kStereo),
        (SpeakerArr::kStereo, SpeakerArr::kMono),
        (surround, surround),
        (SpeakerArr::kStereo, surround),
        (0, 0),
        (SpeakerArr::kStereoSurround, SpeakerArr::kStereoSurround),
    ] {
        assert_eq!(set_arrangement(&p, i, o), kResultFalse, "{i:#x} -> {o:#x}");
        assert_eq!((bus_arrangement(&p, input), bus_arrangement(&p, output)), (SpeakerArr::kMono, SpeakerArr::kMono));
    }
    // SAFETY: counts and pointers a host may get wrong; none is dereferenced beyond its count.
    unsafe {
        let mut two = [SpeakerArr::kStereo, SpeakerArr::kStereo];
        let mut one = SpeakerArr::kStereo;
        assert_eq!(p.processor.setBusArrangements(two.as_mut_ptr(), 2, &mut one, 1), kResultFalse, "two input buses");
        assert_eq!(p.processor.setBusArrangements(&mut one, 1, two.as_mut_ptr(), 2), kResultFalse, "two output buses");
        assert_eq!(p.processor.setBusArrangements(std::ptr::null_mut(), 0, &mut one, 1), kResultFalse, "no input bus");
        assert_eq!(p.processor.setBusArrangements(&mut one, 1, std::ptr::null_mut(), 0), kResultFalse, "no output bus");
        assert_eq!(p.processor.setBusArrangements(std::ptr::null_mut(), 1, &mut one, 1), kResultFalse);
        assert_eq!(p.processor.setBusArrangements(&mut one, 1, std::ptr::null_mut(), 1), kResultFalse);
    }
    assert_eq!(bus_arrangement(&p, input), SpeakerArr::kMono);
    assert_eq!(set_arrangement(&p, SpeakerArr::kStereo, SpeakerArr::kStereo), kResultTrue);
    assert_eq!(bus_arrangement(&p, output), SpeakerArr::kStereo);

    // 32-bit float only, and no 64-bit negotiation by the back door.
    // SAFETY: plain queries.
    unsafe {
        assert_eq!(p.processor.canProcessSampleSize(K32), kResultTrue);
        assert_eq!(p.processor.canProcessSampleSize(K64), kResultFalse);
        assert_eq!(p.processor.canProcessSampleSize(7), kResultFalse);
        assert_ne!(p.processor.setupProcessing(std::ptr::null_mut()), kResultOk);
    }
    assert_ne!(setup(&p, FS, 512, K64), kResultOk);
    for rate in [0.0, 8_000.0, 31_999.0, 192_001.0, 1e9, f64::NAN, f64::INFINITY, -48_000.0] {
        assert_ne!(setup(&p, rate, 512, K32), kResultOk, "sample rate {rate}");
    }
    for max_block in [0, -1, i32::MAX] {
        assert_ne!(setup(&p, FS, max_block, K32), kResultOk, "block size {max_block}");
    }
    for rate in [32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 192_000.0] {
        assert_eq!(setup(&p, rate, 1, K32), kResultOk, "sample rate {rate}");
    }

    // While active the layout the engine runs cannot be swapped under it.
    assert_eq!(activate(&p, FS, 256, 2), kResultOk);
    assert_eq!(set_arrangement(&p, SpeakerArr::kMono, SpeakerArr::kMono), kResultFalse);
    assert_eq!(bus_arrangement(&p, input), SpeakerArr::kStereo);
    assert_eq!(set_arrangement(&p, SpeakerArr::kStereo, SpeakerArr::kStereo), kResultTrue, "the same layout again is not a change");
    deactivate(&p);
    assert_eq!(set_arrangement(&p, SpeakerArr::kMono, SpeakerArr::kMono), kResultTrue);
}

fn parameter_info(p: &Plugin, index: i32) -> Option<ParameterInfo> {
    // SAFETY: a zeroed `ParameterInfo` is a valid value of this plain C struct; valid out-pointer.
    unsafe {
        let mut info: ParameterInfo = std::mem::zeroed();
        (p.controller.getParameterInfo(index, &mut info) == kResultOk).then_some(info)
    }
}

fn text_of(p: &Plugin, id: u32, normalized: f64) -> Option<String> {
    let mut s: String128 = [0; 128];
    // SAFETY: valid out-pointer.
    (unsafe { p.controller.getParamStringByValue(id, normalized, &mut s) } == kResultOk).then(|| wstr(&s))
}

fn value_of(p: &Plugin, id: u32, text: &str) -> Option<f64> {
    let mut wide: Vec<u16> = text.encode_utf16().chain(std::iter::once(0)).collect();
    let mut n = -1.0f64;
    // SAFETY: NUL-terminated string and a valid out-pointer.
    (unsafe { p.controller.getParamValueByString(id, wide.as_mut_ptr(), &mut n) } == kResultOk).then_some(n)
}

#[test]
fn the_nineteen_parameters_are_the_schema_with_truthful_flags_text_and_steps() {
    let module = load_module();
    let p = instantiate(&module);
    // SAFETY: plain query.
    assert_eq!(unsafe { p.controller.getParameterCount() }, 19);
    assert_eq!(PARAM_COUNT, 19);
    let (automate, bypass, list) = (
        ParameterInfo_::ParameterFlags_::kCanAutomate as i32,
        ParameterInfo_::ParameterFlags_::kIsBypass as i32,
        ParameterInfo_::ParameterFlags_::kIsList as i32,
    );
    for (i, d) in DESCRIPTORS.iter().enumerate() {
        let info = parameter_info(&p, i as i32).unwrap();
        assert_eq!(info.id, 100 + i as u32, "stable IDs 100 … 118 in schema order");
        assert_eq!(info.id, d.id.id());
        assert_eq!(wstr(&info.title), d.name);
        assert_eq!(wstr(&info.shortTitle), d.name);
        assert_eq!(wstr(&info.units), d.unit);
        assert_eq!(info.stepCount, d.step_count() as i32, "{}", d.key);
        assert_eq!(info.defaultNormalizedValue.to_bits(), d.to_normalized(d.default).to_bits(), "{}", d.key);
        assert_eq!(info.unitId, kRootUnitId);
        let want = automate | if d.id == P::Bypass { bypass } else { 0 } | if d.id == P::WarpMode { list } else { 0 };
        assert_eq!(info.flags, want, "{}: every parameter is automatable; Bypass is the bypass; Warp Mode is a list", d.key);
        // A fresh controller shows the defaults.
        // SAFETY: plain query.
        assert_eq!(unsafe { p.controller.getParamNormalized(info.id) }.to_bits(), d.to_normalized(d.default).to_bits());
    }
    let steps = |id: P| parameter_info(&p, id.index() as i32).unwrap().stepCount;
    assert_eq!((steps(P::WarpMode), steps(P::Seed), steps(P::Bypass), steps(P::Mix)), (2, 65_535, 1, 0));
    assert!(parameter_info(&p, 19).is_none() && parameter_info(&p, -1).is_none());
    // SAFETY: a null out-pointer is refused.
    assert_ne!(unsafe { p.controller.getParameterInfo(0, std::ptr::null_mut()) }, kResultOk);

    // Normalized <-> plain is the schema's one mapping, on every parameter.
    let mut rng = Rng::new(3);
    for d in DESCRIPTORS.iter() {
        let id = d.id.id();
        for k in 0..=400 {
            let n = if k <= 200 { k as f64 / 200.0 } else { rng.unit() };
            // SAFETY: plain conversions.
            let (plain, back) = unsafe {
                let plain = p.controller.normalizedParamToPlain(id, n);
                (plain, p.controller.plainParamToNormalized(id, plain))
            };
            assert_eq!(plain.to_bits(), d.to_plain(n).to_bits(), "{} at {n}", d.key);
            assert_eq!(back.to_bits(), d.to_normalized(plain).to_bits(), "{} at {n}", d.key);
            assert!(plain >= d.min && plain <= d.max);
            if d.is_stepped() {
                assert_eq!(plain.fract(), 0.0);
            }
        }
    }
    // Seed: every one of its 65 536 values survives the normalized round
    // trip through the controller, with the step mapping a host uses
    // (`value = step / stepCount`).
    let seed = P::Seed.id();
    for v in 0..=65_535u32 {
        // SAFETY: plain conversions.
        unsafe {
            let n = p.controller.plainParamToNormalized(seed, v as f64);
            assert_eq!(n.to_bits(), (v as f64 / 65_535.0).to_bits(), "seed {v}: the host's own step formula");
            assert_eq!(p.controller.normalizedParamToPlain(seed, n), v as f64, "seed {v}");
        }
    }
    for (id, values) in [(P::WarpMode, 3u32), (P::Bypass, 2)] {
        for v in 0..values {
            // SAFETY: plain conversions.
            unsafe {
                let n = p.controller.plainParamToNormalized(id.id(), v as f64);
                assert_eq!(p.controller.normalizedParamToPlain(id.id(), n), v as f64);
            }
        }
    }

    // Text: the value without the unit the host is given separately, and
    // every text parses back to the value it was made from.
    assert_eq!(text_of(&p, P::WarpMode.id(), 1.0).as_deref(), Some("Mirror"));
    assert_eq!(text_of(&p, P::WarpMode.id(), 0.5).as_deref(), Some("Translate"));
    assert_eq!(text_of(&p, P::Bypass.id(), 1.0).as_deref(), Some("On"));
    assert_eq!(text_of(&p, P::Seed.id(), 2026.0 / 65_535.0).as_deref(), Some("2026"));
    assert_eq!(text_of(&p, P::Mix.id(), 0.5).as_deref(), Some("50.0 %"));
    assert_eq!(text_of(&p, P::PivotHz.id(), 0.5).as_deref(), Some("800.0"), "the unit (Hz) is in `units`, not repeated in the text");
    assert_eq!(text_of(&p, P::WetGainDb.id(), 0.75).as_deref(), Some("+0.0"));
    for d in DESCRIPTORS.iter() {
        for k in 0..=20 {
            let n = d.to_normalized(d.to_plain(k as f64 / 20.0));
            let text = text_of(&p, d.id.id(), n).unwrap();
            let shown = if d.unit.is_empty() { text.clone() } else { format!("{text} {}", d.unit) };
            assert_eq!(shown, d.format_normalized(n), "{}: text plus unit is the schema's text", d.key);
            // Both what the plugin wrote and what a host shows are accepted back.
            for typed in [&text, &shown] {
                let back = value_of(&p, d.id.id(), typed).unwrap_or_else(|| panic!("{}: {typed:?} does not parse", d.key));
                let want = d.to_normalized(d.parse_plain(typed).unwrap());
                assert_eq!(back.to_bits(), want.to_bits(), "{}: {typed:?}", d.key);
                let tolerance = match d.id {
                    P::PivotHz | P::WetGainDb => 0.051,
                    _ => 0.00051 * (d.max - d.min).abs().max(1.0),
                };
                assert!((d.to_plain(back) - d.to_plain(n)).abs() <= tolerance, "{}: {n} -> {typed:?} -> {back}", d.key);
            }
        }
    }
    for v in [0u32, 1, 2026, 40_000, 65_534, 65_535] {
        let n = v as f64 / 65_535.0;
        let text = text_of(&p, seed, n).unwrap();
        assert_eq!(text, v.to_string());
        assert_eq!(value_of(&p, seed, &text).unwrap().to_bits(), n.to_bits());
    }
    assert_eq!(value_of(&p, P::WarpMode.id(), "mirror"), Some(1.0));
    assert_eq!(value_of(&p, P::Mix.id(), "25 %"), Some(0.25));
    assert_eq!(value_of(&p, P::WetGainDb.id(), "+99 dB"), Some(1.0), "finite out-of-range text is clamped");
    assert_eq!(value_of(&p, P::Mix.id(), "loud"), None);
    assert_eq!(value_of(&p, P::Mix.id(), ""), None);
    // Unknown IDs and non-finite values are refused.
    assert_eq!(text_of(&p, 99, 0.5), None);
    assert_eq!(text_of(&p, 119, 0.5), None);
    assert_eq!(text_of(&p, P::Mix.id(), f64::NAN), None);
    assert_eq!(value_of(&p, 4242, "1"), None);
    // SAFETY: plain calls; null pointers are refused.
    unsafe {
        assert_ne!(p.controller.setParamNormalized(99, 0.5), kResultOk);
        assert_ne!(p.controller.setParamNormalized(P::Mix.id(), f64::NAN), kResultOk);
        assert_ne!(p.controller.setParamNormalized(P::Mix.id(), f64::INFINITY), kResultOk);
        assert_eq!(p.controller.getParamNormalized(P::Mix.id()), 1.0, "a refused value changes nothing");
        assert_eq!(p.controller.getParamNormalized(99), 0.0);
        assert_ne!(p.controller.getParamStringByValue(P::Mix.id(), 0.5, std::ptr::null_mut()), kResultOk);
        let mut n = 0.0;
        assert_ne!(p.controller.getParamValueByString(P::Mix.id(), std::ptr::null_mut(), &mut n), kResultOk);
        // Finite out-of-range host values are clamped; stepped values land on a step.
        assert_eq!(p.controller.setParamNormalized(P::Mix.id(), -3.0), kResultOk);
        assert_eq!(p.controller.getParamNormalized(P::Mix.id()), 0.0);
        assert_eq!(p.controller.setParamNormalized(P::WarpMode.id(), 0.74), kResultOk);
        assert_eq!(p.controller.getParamNormalized(P::WarpMode.id()), 0.5);
    }

    // The processor takes the same mapping: seeds sent as normalized points
    // arrive as exactly the integer that was meant.
    assert_eq!(activate(&p, FS, 256, 2), kResultOk);
    let mut spot: Vec<u32> = (0..=65_535).step_by(257).collect();
    spot.extend([1, 2, 255, 256, 2_026, 32_767, 32_768, 65_534, 65_535]);
    for v in spot {
        assert_eq!(flush(&p.processor, &[(seed, 0, v as f64 / 65_535.0)]), kResultOk);
        assert_eq!(saved(&p).get(P::Seed), v as f64, "seed {v} through the processor");
    }
    deactivate(&p);
}

#[test]
fn latency_is_the_fft_size_always_and_the_tail_is_the_finite_bound() {
    let module = load_module();
    let p = instantiate(&module);
    // SAFETY: plain queries.
    let report = |p: &Plugin| unsafe { (p.processor.getLatencySamples(), p.processor.getTailSamples()) };
    assert_eq!(mut_core::LATENCY_FRAMES, 2_048);
    assert_eq!(mut_core::TAIL_FRAMES, 512 * 512 + 3 * 2_048);
    assert_eq!(report(&p), (2_048, mut_core::TAIL_FRAMES), "before activation");
    assert!(report(&p).1 != kNoTail && report(&p).1 != kInfiniteTail, "a finite tail");
    // SAFETY: plain query.
    assert_eq!(unsafe { p.component.cast::<IProcessContextRequirements>().unwrap().getProcessContextRequirements() }, 0);
    for (rate, channels) in [(32_000.0, 1), (44_100.0, 2), (48_000.0, 2), (96_000.0, 1), (192_000.0, 2)] {
        for patch in [Patch::default(), worst(), Patch::default().with(P::Mix, 0.0), Patch::default().with(P::Bypass, 1.0)] {
            assert_eq!(set_component_state(&p, &patch), kResultOk);
            assert_eq!(activate(&p, rate, 512, channels), kResultOk);
            assert_eq!(report(&p), (2_048, mut_core::TAIL_FRAMES), "{rate} Hz, {channels} channels");
            deactivate(&p);
        }
    }
    // And the report is true: an impulse comes out 2048 frames later, at
    // full Mix (the wet path), at Mix 0 and when bypassed (the dry path).
    for patch in [Patch::default(), Patch::default().with(P::Mix, 0.0), Patch::default().with(P::Bypass, 1.0)] {
        assert_eq!(set_component_state(&p, &patch), kResultOk);
        assert_eq!(activate(&p, FS, 512, 2), kResultOk);
        let mut input = vec![vec![0.0f32; 6_000]; 2];
        input[0][100] = 0.5;
        input[1][333] = -0.25;
        let (out, _) = run(&p.processor, &input, &[], &[512], Mode::Separate);
        for (c, at, value) in [(0usize, 100usize, 0.5f32), (1, 333, -0.25)] {
            let loudest = (0..6_000).max_by(|a, b| out[c][*a].abs().total_cmp(&out[c][*b].abs())).unwrap();
            assert_eq!(loudest, at + LATENCY, "channel {c}: the impulse is delayed by the reported latency");
            assert!((out[c][loudest] - value).abs() < 2e-6);
        }
        if patch.get(P::Mix) == 0.0 || patch.get(P::Bypass) == 1.0 {
            // The dry endpoint: the input bit for bit, 2048 frames late.
            for c in 0..2 {
                assert!(out[c][..LATENCY].iter().all(|x| *x == 0.0));
                assert!(out[c][LATENCY..].iter().zip(input[c].iter()).all(|(o, i)| o.to_bits() == i.to_bits()));
            }
        }
        deactivate(&p);
    }
}

#[test]
fn audio_matches_the_engine_bit_for_bit_for_every_layout_and_block_size() {
    let module = load_module();
    let frames = 12_288;
    let events = dense(frames);
    assert!(events.len() > 5_000, "dense automation: {} points", events.len());
    let partitions: [&[usize]; 4] = [&[1024], &[7, 64, 127, 256, 511, 512, 1024, 1, 4096], &[4096], &[333]];
    for (name, patch) in [("neutral", Patch::default()), ("worst stack", worst())] {
        for channels in [2usize, 1] {
            let input = program(frames, 11, channels);
            let want = reference(&mut engine(FS, channels, &patch), &input, &events, &[512]);
            assert!(peak(&want) > 0.05, "{name}: the reference is audible");
            // The engine does not depend on how the stream is cut; the plugin must not either.
            for (blocks, mode) in [
                (partitions[0], Mode::Separate),
                (partitions[0], Mode::InPlace),
                (partitions[1], Mode::Separate),
                (partitions[1], Mode::InPlace),
                (partitions[2], Mode::Separate),
                (partitions[3], Mode::InPlace),
            ] {
                let p = instantiate(&module);
                assert_eq!(set_component_state(&p, &patch), kResultOk);
                // 4096-frame calls with a declared maximum of 1024: valid, and processed whole.
                assert_eq!(activate(&p, FS, 1024, channels), kResultOk);
                let (got, _) = run(&p.processor, &input, &events, blocks, mode);
                // The reference is fed the same per-call sets.
                assert_same(
                    &got,
                    &reference(&mut engine(FS, channels, &patch), &input, &events, blocks),
                    &format!("{name}, {channels} ch, {blocks:?}, {mode:?}"),
                );
                assert_same(&got, &want, &format!("{name}, {channels} ch, {blocks:?}, {mode:?} against one partition"));
                deactivate(&p);
            }
        }
        // One frame per call, automation on every call.
        let short = 3_000;
        let input = program(short, 5, 2);
        let events = dense(short);
        let p = instantiate(&module);
        assert_eq!(set_component_state(&p, &patch), kResultOk);
        assert_eq!(activate(&p, FS, 1024, 2), kResultOk);
        let (got, _) = run(&p.processor, &input, &events, &[1], Mode::InPlace);
        assert_same(&got, &reference(&mut engine(FS, 2, &patch), &input, &events, &[1]), &format!("{name}, one frame per call"));
        deactivate(&p);
    }
    // Stereo, the channels exchanged between input and output buffers.
    let input = program(frames, 23, 2);
    let p = instantiate(&module);
    assert_eq!(set_component_state(&p, &worst()), kResultOk);
    assert_eq!(activate(&p, FS, 1024, 2), kResultOk);
    let (got, _) = run(&p.processor, &input, &events, &[7, 1500, 1024, 2048, 1025], Mode::Exchanged);
    assert_same(&got, &reference(&mut engine(FS, 2, &worst()), &input, &events, &[512]), "exchanged channels");
    deactivate(&p);
    // Other sample rates take the same path.
    for rate in [44_100.0, 96_000.0] {
        let p = instantiate(&module);
        assert_eq!(set_component_state(&p, &worst()), kResultOk);
        assert_eq!(activate(&p, rate, 512, 2), kResultOk);
        let (got, _) = run(&p.processor, &input, &events, &[512], Mode::Separate);
        assert_same(&got, &reference(&mut engine(rate, 2, &worst()), &input, &events, &[512]), &format!("{rate} Hz"));
        deactivate(&p);
    }
}

/// Statically linked objects of the same classes, connected the way a host
/// connects them, with the editor's port.
struct Linked {
    plugin: Plugin,
    port: Arc<dyn HostPort>,
    shared: Arc<ControllerShared>,
    link: Arc<ProcLink>,
    connections: (ComPtr<IConnectionPoint>, ComPtr<IConnectionPoint>),
}

fn linked() -> Linked {
    let processor = ComWrapper::new(mutation_vst3::Processor::new());
    let controller = ComWrapper::new(mutation_vst3::Controller::new());
    let component = processor.to_com_ptr::<IComponent>().unwrap();
    let plugin = Plugin {
        processor: component.cast::<IAudioProcessor>().unwrap(),
        component,
        controller: controller.to_com_ptr::<IEditController>().unwrap(),
    };
    let early = mutation_vst3::editor_port(controller.shared());
    assert!(
        early.meter().is_none() && early.telemetry().is_none() && early.sample_rate().is_none(),
        "not connected yet: no telemetry path"
    );
    let a = plugin.component.cast::<IConnectionPoint>().expect("processor IConnectionPoint");
    let b = plugin.controller.cast::<IConnectionPoint>().expect("controller IConnectionPoint");
    // SAFETY: valid connection points; the order a host uses.
    unsafe {
        assert_eq!(a.connect(b.as_ptr()), kResultOk);
        assert_eq!(b.connect(a.as_ptr()), kResultOk);
        assert_ne!(a.connect(std::ptr::null_mut()), kResultOk);
    }
    let port = mutation_vst3::editor_port(controller.shared());
    assert!(port.meter().is_some() && port.telemetry().is_some(), "connected: the editor has a telemetry path");
    assert!(early.telemetry().is_none(), "a port keeps the link it was made with (the editor is opened after connecting)");
    Linked { plugin, port, shared: controller.shared().clone(), link: processor.link().clone(), connections: (a, b) }
}

/// The meter as the editor reads it.
fn meter(port: &Arc<dyn HostPort>) -> mut_core::engine::Meter {
    port.meter().expect("a linked port has a meter").expect("no publish is in progress in a single-threaded test").0
}

#[test]
fn queues_are_merged_by_offset_then_id_and_the_later_point_of_a_queue_wins() {
    let Linked { plugin: p, port, .. } = linked();
    let patch = worst();
    let input = program(1_024, 2, 2);
    let slices = |range: std::ops::Range<usize>| -> Vec<Vec<f32>> { input.iter().map(|c| c[range.clone()].to_vec()).collect() };
    let n = |id: P, plain: f64| id.desc().to_normalized(wire(id, plain));
    // One call, queues in an order no sort would leave them in: the last
    // queue holds the earliest offset, and Mix has three points on one
    // sample and a point *before* them later in its queue's neighbours.
    let queues = vec![
        queue(P::Mix.id(), vec![(200, n(P::Mix, 0.9)), (200, n(P::Mix, 0.1)), (200, n(P::Mix, 0.6)), (400, n(P::Mix, 1.0))]),
        queue(P::Feedback.id(), vec![(100, n(P::Feedback, 0.3)), (300, n(P::Feedback, 0.9))]),
        queue(P::WarpMode.id(), vec![(0, n(P::WarpMode, 2.0)), (511, n(P::WarpMode, 1.0))]),
        queue(P::Seed.id(), vec![(50, n(P::Seed, 99.0))]),
    ];
    // The canonical order of the same points.
    let canonical_points = |mix_at_200: [f64; 3]| -> Vec<TimedEvent> {
        let w = wire;
        vec![
            TimedEvent::new(0, P::WarpMode, 2.0),
            TimedEvent::new(50, P::Seed, 99.0),
            TimedEvent::new(100, P::Feedback, w(P::Feedback, 0.3)),
            TimedEvent::new(200, P::Mix, w(P::Mix, mix_at_200[0])),
            TimedEvent::new(200, P::Mix, w(P::Mix, mix_at_200[1])),
            TimedEvent::new(200, P::Mix, w(P::Mix, mix_at_200[2])),
            TimedEvent::new(300, P::Feedback, w(P::Feedback, 0.9)),
            TimedEvent::new(400, P::Mix, 1.0),
            TimedEvent::new(511, P::WarpMode, 1.0),
        ]
    };
    assert_eq!(set_component_state(&p, &patch), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    // Dry signal has to be in the delay for the Mix points to be heard: one call of lead-in.
    let lead = program(4_096, 9, 2);
    let lead_in = |e: &mut Engine| reference(e, &lead, &[], &[512]);
    run(&p.processor, &lead, &[], &[512], Mode::Separate);
    let first: Vec<&[f32]> = input.iter().map(|c| &c[..512]).collect();
    let second: Vec<&[f32]> = input.iter().map(|c| &c[512..]).collect();
    let (a, result, _, _) = block(&p.processor, Mode::Separate, &first, Some(changes_of(queues)));
    assert_eq!(result, kResultOk);
    let (b, _, _, _) = block(&p.processor, Mode::Separate, &second, None);
    let got: Vec<Vec<f32>> = a
        .into_iter()
        .zip(b)
        .map(|(mut x, y)| {
            x.extend(y);
            x
        })
        .collect();
    assert_eq!(meter(&port).rejected_event_sets, 0, "the merged set is ordered: the engine admitted it");

    let with_lead = |events: &[TimedEvent]| {
        let mut e = engine(FS, 2, &patch);
        lead_in(&mut e);
        let mut out = slices(0..1_024);
        let (l, r) = out.split_at_mut(1);
        assert!(!e.process(AudioBlock::StereoInPlace { left: &mut l[0][..512], right: &mut r[0][..512] }, events).events_rejected);
        e.process(AudioBlock::StereoInPlace { left: &mut l[0][512..], right: &mut r[0][512..] }, &[]);
        (out, *e.patch())
    };
    let (want, patch_after) = with_lead(&canonical_points([0.9, 0.1, 0.6]));
    assert_same(&got, &want, "queues merged into the canonical order");
    assert_eq!(saved(&p), patch_after, "the stored values are what the engine holds");
    assert_eq!(saved(&p).get(P::Mix), 1.0);
    // The order of the three points on one sample is audible, so the test can tell.
    let (other, _) = with_lead(&canonical_points([0.6, 0.1, 0.9]));
    assert!(differs(&want, &other), "the test would not notice a wrong winner");
    deactivate(&p);

    // The winner on its own: three points on one sample of one queue, nothing after them.
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let q = vec![queue(P::Mix.id(), vec![(7, n(P::Mix, 0.25)), (7, n(P::Mix, 0.75)), (7, n(P::Mix, 0.5))])];
    assert_eq!(block(&p.processor, Mode::InPlace, &first, Some(changes_of(q))).1, kResultOk);
    assert_eq!(saved(&p).get(P::Mix), 0.5, "the later point of a queue at one offset wins");
    deactivate(&p);
}

#[test]
fn an_offset_equal_to_the_block_length_is_the_next_blocks_first_sample() {
    let Linked { plugin: p, port, .. } = linked();
    // Not the neutral patch: there the wet signal is the dry signal and Mix is inaudible.
    let patch = Patch::default().with(P::Erosion, 1.0).with(P::Feedback, 0.5);
    let input = program(6_144, 4, 2);
    let mix = wire(P::Mix, 0.0);
    let n = P::Mix.desc().to_normalized(mix);
    // Mix acts on every sample of the dry path, so where the point lands is audible to the sample.
    let at = 4_096usize;
    let plugin_with = |offset: i32, in_block: usize| {
        assert_eq!(set_component_state(&p, &patch), kResultOk);
        assert_eq!(activate(&p, FS, 512, 2), kResultOk);
        let mut out: Vec<Vec<f32>> = vec![Vec::new(), Vec::new()];
        let mut results = Vec::new();
        for b in 0..12 {
            let slices: Vec<&[f32]> = input.iter().map(|c| &c[b * 512..(b + 1) * 512]).collect();
            let points = (b == in_block).then(|| changes(&[(P::Mix.id(), offset, n)]));
            let (got, result, _, _) = block(&p.processor, Mode::Separate, &slices, points);
            results.push(result);
            for (o, g) in out.iter_mut().zip(got) {
                o.extend(g);
            }
        }
        let state = saved(&p);
        let rejected = meter(&port).rejected_event_sets;
        deactivate(&p);
        (out, results, state, rejected)
    };
    let engine_with = |events: &[Ev]| reference(&mut engine(FS, 2, &patch), &input, events, &[512]);

    // Offset 512 of the call that ends at frame 4096 …
    let (boundary, results, state, rejected) = plugin_with(512, at / 512 - 1);
    assert!(results.iter().all(|r| *r == kResultOk));
    assert_eq!((state.get(P::Mix), rejected), (mix, 0), "admitted, and already the stored value when the call returns");
    // … is the same audio as offset 0 of the call that starts there,
    let (next, _, _, _) = plugin_with(0, at / 512);
    assert_same(&boundary, &next, "offset == numSamples against offset 0 of the next call");
    assert_same(&boundary, &engine_with(&[(at, P::Mix, mix)]), "offset == numSamples against the engine");
    // and not the same as the call's own first or last sample (the test can tell them apart).
    assert!(differs(&boundary, &engine_with(&[(at - 512, P::Mix, mix)])), "an event moved to the block start would not be noticed");
    assert!(differs(&boundary, &engine_with(&[(at - 1, P::Mix, mix)])));
    assert!(differs(&boundary, &engine_with(&[])));

    // One frame beyond the boundary, and a negative offset, are outside the
    // call: the set is rejected whole and audio continues as if it had not come.
    for offset in [513, 600, i32::MAX, -1, i32::MIN] {
        let (out, results, state, rejected) = plugin_with(offset, 3);
        assert!(results.iter().all(|r| *r == kResultOk), "offset {offset}: a rejected set is not a failed call");
        assert_eq!((state.get(P::Mix), rejected), (1.0, 1), "offset {offset}");
        assert_same(&out, &engine_with(&[]), &format!("offset {offset}: audio continues with the previous patch"));
    }
}

#[test]
fn a_call_without_samples_is_a_flush_and_takes_no_time() {
    let Linked { plugin: p, port, .. } = linked();
    let input = program(8_192, 6, 2);
    let (half_a, half_b): (Vec<Vec<f32>>, Vec<Vec<f32>>) =
        (input.iter().map(|c| c[..4_096].to_vec()).collect(), input.iter().map(|c| c[4_096..].to_vec()).collect());
    let patch = worst();
    assert_eq!(set_component_state(&p, &patch), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let (mut got, _) = run(&p.processor, &half_a, &[], &[512], Mode::Separate);
    // The flush the reference host makes for parameter sets: no buffers at
    // all, every offset zero, three parameters and two points of one.
    let w = |id: P, v: f64| (id, wire(id, v));
    let sets = [w(P::Mix, 0.4), w(P::Feedback, 0.5), w(P::WarpMode, 2.0), w(P::Mix, 0.7)];
    let points: Vec<(u32, i32, f64)> = sets.iter().map(|(id, v)| (id.id(), 0, id.desc().to_normalized(*v))).collect();
    for _ in 0..3 {
        // Repeating it changes nothing: no time passes.
        assert_eq!(flush(&p.processor, &points), kResultOk);
    }
    let after = saved(&p);
    assert_eq!(
        (after.get(P::Mix), after.get(P::Feedback), after.get(P::WarpMode)),
        (wire(P::Mix, 0.7), 0.5, 2.0),
        "the state query sees the flushed values at once"
    );
    // A flush with buffers offered and zero samples does not touch them.
    let mut untouched = vec![vec![0.25f32; 64]; 2];
    let mut r = Raw::new(0);
    r.outputs = Some(untouched.iter_mut().map(|c| c.as_mut_ptr()).collect());
    assert_eq!(raw(&p.processor, &mut r).0, kResultOk);
    assert!(untouched.iter().all(|c| c.iter().all(|x| *x == 0.25)));
    // An empty flush (no change list at all) is fine too.
    assert_eq!(raw(&p.processor, &mut Raw::new(0)).0, kResultOk);
    let (rest, _) = run(&p.processor, &half_b, &[], &[512], Mode::Separate);
    for (g, r) in got.iter_mut().zip(rest) {
        g.extend(r);
    }
    // The engine: the same values set between the two halves, nothing else.
    let mut e = engine(FS, 2, &patch);
    let mut want = reference(&mut e, &half_a, &[], &[512]);
    let timed: Vec<TimedEvent> = sets.iter().map(|(id, v)| TimedEvent::new(0, *id, *v)).collect();
    let mut sorted = timed.clone();
    sorted.sort_by_key(|t| t.id);
    assert!(!e.flush(&sorted).events_rejected);
    for (w, r) in want.iter_mut().zip(reference(&mut e, &half_b, &[], &[512])) {
        w.extend(r);
    }
    assert_same(&got, &want, "a flush between two calls");
    assert_eq!(meter(&port).rejected_event_sets, 0);

    // In a flush every offset is zero: anything else is outside the call.
    let before = saved(&p);
    assert_eq!(flush(&p.processor, &[(P::Mix.id(), 0, 0.1), (P::Erosion.id(), 1, 0.3)]), kResultOk);
    assert_eq!(saved(&p), before, "rejected whole: not even the point at offset zero is applied");
    assert_eq!(meter(&port).rejected_event_sets, 1);
    deactivate(&p);

    // The reference host's way of delivering sets to an inactive plugin:
    // activate at its own rate and block size without buffers, flush, deactivate.
    assert_eq!(setup(&p, 48_000.0, 64, K32), kResultOk);
    // SAFETY: plain lifecycle calls.
    unsafe {
        assert_eq!(p.component.setActive(1), kResultOk);
        assert_eq!(p.processor.setProcessing(1), kResultOk);
    }
    assert_eq!(flush(&p.processor, &[(P::Seed.id(), 0, 4_242.0 / 65_535.0)]), kResultOk);
    deactivate(&p);
    assert_eq!(saved(&p).get(P::Seed), 4_242.0);
    assert_eq!(saved(&p), before.with(P::Seed, 4_242.0), "nothing else moved");
}

#[test]
fn over_budget_and_malformed_sets_are_rejected_whole_and_counted() {
    let Linked { plugin: p, port, .. } = linked();
    let patch = Patch::default().with(P::Feedback, 0.5).with(P::Erosion, 0.4);
    let input = program(512 * 40, 8, 2);
    assert_eq!(set_component_state(&p, &patch), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let mut e = engine(FS, 2, &patch);
    let mut cursor = 0usize;
    let mut rejected = 0u32;
    // One call of 512 frames with this change list; the engine is given `events`.
    let mut call = |list: Option<ComPtr<IParameterChanges>>, events: &[TimedEvent], what: &str| {
        let slices: Vec<&[f32]> = input.iter().map(|c| &c[cursor..cursor + 512]).collect();
        let (got, result, _, _) = block(&p.processor, Mode::Separate, &slices, list);
        assert_eq!(result, kResultOk, "{what}: a rejected set is not a failed call");
        let mut want: Vec<Vec<f32>> = slices.iter().map(|c| c.to_vec()).collect();
        let (l, r) = want.split_at_mut(1);
        e.process(AudioBlock::StereoInPlace { left: &mut l[0], right: &mut r[0] }, events);
        assert_same(&got, &want, what);
        assert_eq!(saved(&p), *e.patch(), "{what}: the stored values");
        cursor += 512;
    };
    let mix = |v: f64| P::Mix.desc().to_normalized(wire(P::Mix, v));
    let list = |queues: Vec<Queue>| -> (Vec<ComWrapper<Queue>>, ComPtr<IParameterChanges>) {
        let wrappers: Vec<ComWrapper<Queue>> = queues.into_iter().map(ComWrapper::new).collect();
        let ptrs = wrappers.iter().map(|w| w.to_com_ptr::<IParamValueQueue>().unwrap()).collect();
        (wrappers, changes_of(ptrs))
    };
    let q = |id: u32, points: Vec<(i32, f64)>| Queue { id, points, claim: 0, asked: Cell::new(0) };

    // Exactly the budget: 4096 points are admitted, every one applied.
    let full: Vec<(i32, f64)> = (0..4_096).map(|i| ((i / 8) as i32, mix(0.2 + 0.6 * (i % 97) as f64 / 97.0))).collect();
    let timed: Vec<TimedEvent> = full.iter().map(|(o, v)| TimedEvent::new(*o as u32, P::Mix, P::Mix.desc().to_plain(*v))).collect();
    call(Some(list(vec![q(P::Mix.id(), full.clone())]).1), &timed, "4096 points");
    assert_eq!(meter(&port).rejected_event_sets, rejected);

    // One more: nothing of the set is applied, not its first point and not a truncated 4096.
    let mut over = full.clone();
    over.push((511, mix(0.0)));
    call(Some(list(vec![q(P::Mix.id(), over)]).1), &[], "4097 points in one queue");
    rejected += 1;
    assert_eq!(meter(&port).rejected_event_sets, rejected);
    // The same across queues, the excess in a parameter that would be audible at once.
    let split = list(vec![
        q(P::Feedback.id(), vec![(0, 0.1); 2_048]),
        q(P::Erosion.id(), vec![(1, 0.9); 2_048]),
        q(P::Bypass.id(), vec![(2, 1.0)]),
    ]);
    call(Some(split.1), &[], "4097 points over three queues");
    rejected += 1;
    assert_eq!(meter(&port).rejected_event_sets, rejected);

    // A queue that claims far more points than it can hand out: the walk is bounded.
    let (wrappers, lying) = list(vec![Queue { id: P::Mix.id(), points: vec![(0, mix(0.3))], claim: i32::MAX, asked: Cell::new(0) }]);
    call(Some(lying), &[], "a queue that lies about its length");
    rejected += 1;
    assert_eq!(meter(&port).rejected_event_sets, rejected);
    assert!(wrappers[0].asked.get() <= MAX_EVENTS as u64 + 1, "{} points examined", wrappers[0].asked.get());
    // A list that claims far more queues than it has.
    let many = ComWrapper::new(Changes {
        queues: vec![queue(P::Mix.id(), vec![(0, mix(0.3))])],
        claim: i32::MAX,
        hole: None,
        asked: Cell::new(0),
    });
    call(Some(many.to_com_ptr::<IParameterChanges>().unwrap()), &[], "a list that lies about its length");
    rejected += 1;
    assert_eq!(meter(&port).rejected_event_sets, rejected);
    assert!(many.asked.get() <= MAX_EVENTS as u64, "{} queues examined", many.asked.get());
    // More queues than the budget, all of them real and empty but one.
    let mut crowd: Vec<ComPtr<IParamValueQueue>> = (0..4_100).map(|_| queue(9_999, Vec::new())).collect();
    crowd.push(queue(P::Mix.id(), vec![(0, mix(0.3))]));
    call(Some(changes_of(crowd)), &[], "4101 queues");
    rejected += 1;
    assert_eq!(meter(&port).rejected_event_sets, rejected);

    // Malformed members: each rejects the whole set, the valid points with it.
    let valid = || q(P::Erosion.id(), vec![(0, 0.9)]);
    let cases: Vec<(&str, Vec<Queue>, i32, Option<usize>)> = vec![
        ("a NaN value", vec![valid(), q(P::Mix.id(), vec![(3, f64::NAN)])], 0, None),
        ("an infinite value", vec![q(P::Mix.id(), vec![(3, f64::INFINITY)]), valid()], 0, None),
        ("a NaN for a parameter this build does not have", vec![valid(), q(4_242, vec![(3, f64::NAN)])], 0, None),
        ("a negative offset", vec![valid(), q(P::Mix.id(), vec![(-5, 0.5)])], 0, None),
        ("an offset beyond the call", vec![valid(), q(P::Mix.id(), vec![(513, 0.5)])], 0, None),
        (
            "a queue with a negative point count",
            vec![valid(), Queue { id: P::Mix.id(), points: vec![], claim: -3, asked: Cell::new(0) }],
            0,
            None,
        ),
        ("a queue the host does not hand out", vec![valid(), q(P::Mix.id(), vec![(3, 0.5)])], 0, Some(1)),
        ("a negative queue count", vec![valid()], -1, None),
    ];
    for (what, queues, claim, hole) in cases {
        let wrappers: Vec<ComWrapper<Queue>> = queues.into_iter().map(ComWrapper::new).collect();
        let ptrs = wrappers.iter().map(|w| w.to_com_ptr::<IParamValueQueue>().unwrap()).collect();
        let list = ComWrapper::new(Changes { queues: ptrs, claim, hole, asked: Cell::new(0) }).to_com_ptr::<IParameterChanges>().unwrap();
        call(Some(list), &[], what);
        rejected += 1;
        assert_eq!(meter(&port).rejected_event_sets, rejected, "{what}");
    }
    // The same in a flush.
    let before = saved(&p);
    assert_eq!(flush(&p.processor, &[(P::Erosion.id(), 0, 0.9), (P::Mix.id(), 0, f64::NAN)]), kResultOk);
    rejected += 1;
    assert_eq!((saved(&p), meter(&port).rejected_event_sets), (before, rejected));

    // Well-formed but not ours: ignored and counted, the rest of the set applied.
    let ignored = meter(&port).ignored_events;
    let foreign = list(vec![q(4_242, vec![(0, 0.5), (9, 0.25)]), q(P::Erosion.id(), vec![(4, 0.75)]), q(99, vec![(2, 7.5)])]);
    call(
        Some(foreign.1),
        &[
            TimedEvent { offset: 0, id: 4_242, value: 0.5 },
            TimedEvent { offset: 2, id: 99, value: 7.5 },
            TimedEvent::new(4, P::Erosion, 0.75),
            TimedEvent { offset: 9, id: 4_242, value: 0.25 },
        ],
        "points of unknown parameters",
    );
    assert_eq!((meter(&port).ignored_events, meter(&port).rejected_event_sets), (ignored + 3, rejected));
    assert_eq!(saved(&p).get(P::Erosion), 0.75);
    // Finite out-of-range values are clamped, not rejected.
    call(
        Some(list(vec![q(P::Mix.id(), vec![(0, -4.0)]), q(P::Seed.id(), vec![(0, 7.0)])]).1),
        &[TimedEvent::new(0, P::Seed, 65_535.0), TimedEvent::new(0, P::Mix, 0.0)],
        "out-of-range values",
    );
    assert_eq!(meter(&port).rejected_event_sets, rejected);
    assert_eq!((saved(&p).get(P::Mix), saved(&p).get(P::Seed)), (0.0, 65_535.0));
    deactivate(&p);
}

#[test]
fn state_is_the_core_document_in_both_streams_and_rejections_change_nothing() {
    let module = load_module();
    let p = instantiate(&module);
    assert_eq!(component_state(&p), state_to_bytes(&Patch::default()), "component state bytes are the core state document");
    assert!(String::from_utf8(component_state(&p)).unwrap().contains("\"kind\": \"mutation-state\""));
    // The same bytes a CLAP instance saves: one format for both plugin formats.
    let mut patches: Vec<(String, Patch)> = FACTORY.iter().map(|f| (f.name.to_owned(), f.patch())).collect();
    patches.push(("worst stack".into(), worst()));
    patches.push((
        "awkward floats".into(),
        Patch::default().with(P::PivotHz, 1_234.567_890_123_456_7).with(P::Mix, 0.1 + 0.2).with(P::Seed, 65_535.0),
    ));
    for (name, patch) in patches.iter() {
        let doc = state_to_bytes(patch);
        assert_eq!(set_component_state(&p, patch), kResultOk, "{name}");
        assert_eq!(component_state(&p), doc, "{name}: component state does not round-trip bit for bit");
        assert_eq!(saved(&p), *patch);
        // Host hand-off: the component's state goes to the controller.
        let (_w, s) = stream(&doc);
        // SAFETY: valid stream for the call.
        assert_eq!(unsafe { p.controller.setComponentState(s.as_ptr()) }, kResultOk);
        for d in DESCRIPTORS.iter() {
            // SAFETY: plain query.
            let shown = unsafe { p.controller.getParamNormalized(d.id.id()) };
            assert_eq!(shown.to_bits(), d.to_normalized(patch.get(d.id)).to_bits(), "{name} {}: what the controller shows", d.key);
        }
        // The controller's own stream is the same document.
        let (w, s) = stream(&[]);
        // SAFETY: valid stream for the call.
        assert_eq!(unsafe { p.controller.getState(s.as_ptr()) }, kResultOk);
        assert_eq!(*w.data.borrow(), doc, "{name}: controller state bytes");
        let (_w, s) = stream(&doc);
        // SAFETY: valid stream for the call.
        assert_eq!(unsafe { p.controller.setState(s.as_ptr()) }, kResultOk);
    }
    // Rejections on every entry point: nothing changes.
    let good = component_state(&p);
    let shown = controller_patch(&p);
    let text = String::from_utf8(good.clone()).unwrap();
    let mut oversized = good.clone();
    oversized.resize(64 * 1024 + 1, b' ');
    let replaced = |from: &str, to: &str| {
        assert!(text.contains(from), "the test's edit `{from}` does not apply");
        text.replacen(from, to, 1).into_bytes()
    };
    let bad: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"not json".to_vec(),
        good[..good.len() - 9].to_vec(),
        oversized,
        replaced("\"version\": 1", "\"version\": 2"),
        replaced("\"version\": 1", "\"version\": 1.0"),
        replaced("mutation-state", "attractor-state"),
        replaced("mutation-state", "mutation-preset"),
        Preset::new("A preset", "", &worst()).unwrap().to_bytes(),
        replaced("\"mix\"", "\"blend\""),
        replaced("\"params\": {", "\"params\": {\n    \"extra\": 1,"),
        replaced("\"wet_gain_db\": ", "\"wet_gain_db\": 1e9, \"wet_gain_db\": "),
        replaced("\"wet_gain_db\": ", "\"wet_gain_db\": 60"),
        replaced("\"warp_mode\": ", "\"warp_mode\": 0.5, \"was\": "),
        replaced("\"seed\": ", "\"seed\": 65536, \"was\": "),
        replaced("\"feedback\": ", "\"feedback\": null, \"was\": "),
        replaced("\"bypass\": ", "\"bypass\": true, \"was\": "),
        [good.as_slice(), b"{}"].concat(),
        vec![0xff, 0xfe, 0x00],
    ];
    for (i, doc) in bad.iter().enumerate() {
        assert!(state_from_bytes(doc).is_err(), "bad document {i} is not bad");
        for target in 0..3 {
            let (_w, s) = stream(doc);
            // SAFETY: valid stream for each call.
            let r = unsafe {
                match target {
                    0 => p.component.setState(s.as_ptr()),
                    1 => p.controller.setComponentState(s.as_ptr()),
                    _ => p.controller.setState(s.as_ptr()),
                }
            };
            assert_ne!(r, kResultOk, "bad document {i} accepted by entry point {target}");
        }
        assert_eq!(component_state(&p), good, "bad document {i} changed the component");
        assert_eq!(controller_patch(&p), shown, "bad document {i} changed the controller");
    }
    // SAFETY: null streams are refused, not dereferenced.
    unsafe {
        assert_ne!(p.component.setState(std::ptr::null_mut()), kResultOk);
        assert_ne!(p.component.getState(std::ptr::null_mut()), kResultOk);
        assert_ne!(p.controller.setComponentState(std::ptr::null_mut()), kResultOk);
        assert_ne!(p.controller.setState(std::ptr::null_mut()), kResultOk);
        assert_ne!(p.controller.getState(std::ptr::null_mut()), kResultOk);
    }
    // The controller's own `setState` validates and does nothing else: the
    // patch belongs to the component.
    let (_w, s) = stream(&state_to_bytes(&Patch::default()));
    // SAFETY: valid stream for the call.
    assert_eq!(unsafe { p.controller.setState(s.as_ptr()) }, kResultOk);
    assert_eq!(controller_patch(&p), shown);

    // A rejected document while audio runs: the audio does not notice either.
    let input = program(4_096, 12, 2);
    let patch = saved(&p);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let mut got: Vec<Vec<f32>> = vec![Vec::new(), Vec::new()];
    for b in 0..8 {
        let (_w, s) = stream(&bad[b % bad.len()]);
        // SAFETY: valid stream for the call.
        assert_ne!(unsafe { p.component.setState(s.as_ptr()) }, kResultOk);
        let slices: Vec<&[f32]> = input.iter().map(|c| &c[b * 512..(b + 1) * 512]).collect();
        for (o, g) in got.iter_mut().zip(block(&p.processor, Mode::Separate, &slices, None).0) {
            o.extend(g);
        }
    }
    assert_same(&got, &reference(&mut engine(FS, 2, &patch), &input, &[], &[512]), "invalid states during playback");
    deactivate(&p);
}

#[test]
fn a_state_loaded_while_processing_keeps_the_history_and_is_ordered_against_automation() {
    let module = load_module();
    let p = instantiate(&module);
    let first = worst();
    let second =
        Patch::default().with(P::WarpMode, 2.0).with(P::WarpMix, 0.8).with(P::Feedback, 0.6).with(P::Seed, 9.0).with(P::WetGainDb, -6.0);
    let third = Patch::default().with(P::Erosion, 1.0).with(P::Mix, 0.5);
    // Sound, then silence: what is heard after the load is the history alone.
    let mut a = program(8_192, 21, 2);
    for c in a.iter_mut() {
        c[6_144..].fill(0.0);
    }
    let silent = vec![vec![0.0f32; 4_096]; 2];
    let b = program(4_096, 22, 2);
    assert_eq!(set_component_state(&p, &first), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let mut e = engine(FS, 2, &first);
    let (got, _) = run(&p.processor, &a, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut e, &a, &[], &[512]), "before the load");

    // A pending parameter set (a flush) is older than the state that follows it: superseded.
    assert_eq!(flush(&p.processor, &[(P::Mix.id(), 0, 0.25)]), kResultOk);
    assert!(!e.flush(&[TimedEvent::new(0, P::Mix, 0.25)]).events_rejected);
    assert_eq!(saved(&p).get(P::Mix), 0.25);
    assert_eq!(set_component_state(&p, &second), kResultOk);
    assert_eq!(saved(&p), second, "a state query right after the load sees the loaded patch, whole");
    // The engine: one coherent set at the next call boundary, nothing reset.
    e.load_patch(&second);
    let (got, _) = run(&p.processor, &silent, &[], &[512], Mode::Separate);
    let want = reference(&mut e, &silent, &[], &[512]);
    assert_same(&got, &want, "after a live load");
    assert!(peak(&got) > 1e-3, "the delay, the overlap and the feedback memory continued through the load (peak {})", peak(&got));
    // A fresh engine with the second patch is silent on silence: the sound above is history.
    assert_eq!(peak(&reference(&mut engine(FS, 2, &second), &silent, &[], &[512])), 0.0);
    assert_eq!(saved(&p), second);

    // Automation delivered after a load wins over it, in the very call that takes the load.
    assert_eq!(set_component_state(&p, &third), kResultOk);
    e.load_patch(&third);
    let events = canonical(vec![(0, P::Mix, 0.9), (0, P::Seed, 77.0), (300, P::Erosion, 0.2)]);
    let (got, _) = run(&p.processor, &b, &events, &[512], Mode::InPlace);
    assert_same(&got, &reference(&mut e, &b, &events, &[512]), "a load and automation in one call");
    assert_eq!(saved(&p), third.with(P::Mix, wire(P::Mix, 0.9)).with(P::Seed, 77.0).with(P::Erosion, wire(P::Erosion, 0.2)));

    // Two loads between two calls: the later one is the patch.
    assert_eq!(set_component_state(&p, &first), kResultOk);
    assert_eq!(set_component_state(&p, &second), kResultOk);
    e.load_patch(&second);
    let (got, _) = run(&p.processor, &b, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut e, &b, &[], &[512]), "two loads, one call");

    // A load no call ever took is not lost when the host deactivates: the
    // next activation starts from it. Automation published by the last
    // call must not survive in its place.
    let events = canonical(vec![(100, P::Feedback, 0.11)]);
    let (got, _) = run(&p.processor, &b, &events, &[4_096], Mode::Separate);
    assert_same(&got, &reference(&mut e, &b, &events, &[4_096]), "the last call before the load");
    assert_eq!(set_component_state(&p, &third), kResultOk);
    deactivate(&p);
    assert_eq!(saved(&p), third);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let (got, _) = run(&p.processor, &a, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut engine(FS, 2, &third), &a, &[], &[512]), "a fresh engine from the untaken load");
    assert_eq!(saved(&p), third);
    deactivate(&p);

    // A load while inactive is simply the patch of the next activation.
    assert_eq!(set_component_state(&p, &second), kResultOk);
    assert_eq!(activate(&p, 44_100.0, 256, 1), kResultOk);
    let mono = program(6_000, 30, 1);
    let (got, _) = run(&p.processor, &mono, &[], &[256], Mode::Separate);
    assert_same(&got, &reference(&mut engine(44_100.0, 1, &second), &mono, &[], &[256]), "a new rate and layout build a new engine");
    deactivate(&p);
}

/// A queue that lets something else happen while the plugin reads it: the
/// test's stand-in for another thread getting its turn in the middle of a
/// `process` call.
struct Interrupting {
    id: u32,
    point: (i32, f64),
    interruption: RefCell<Option<Box<dyn FnOnce()>>>,
}

impl Class for Interrupting {
    type Interfaces = (IParamValueQueue,);
}

impl IParamValueQueueTrait for Interrupting {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        1
    }
    unsafe fn getPoint(&self, index: int32, sampleOffset: *mut int32, value: *mut ParamValue) -> tresult {
        if index != 0 {
            return kResultFalse;
        }
        let interruption = self.interruption.borrow_mut().take();
        if let Some(run) = interruption {
            run();
        }
        // SAFETY: the plugin passes valid out-pointers.
        unsafe {
            *sampleOffset = self.point.0;
            *value = self.point.1;
        }
        kResultOk
    }
    unsafe fn addPoint(&self, _sampleOffset: int32, _value: ParamValue, _index: *mut int32) -> tresult {
        kNotImplemented
    }
}

#[test]
fn a_state_loaded_in_the_middle_of_a_call_is_not_lost_to_that_calls_automation() {
    // The main thread may load a state while the audio thread is inside
    // `process`: after that call took its patch and before it publishes the
    // values it applied. The call then finishes on the old patch, and what
    // it publishes must not replace the loaded patch for good.
    let module = load_module();
    let first = worst();
    let loaded = Patch::default().with(P::Erosion, 1.0).with(P::Mix, 0.5).with(P::Seed, 31.0);
    let mix = wire(P::Mix, 0.9);
    let input = program(4_096, 33, 2);
    let part = |from: usize, to: usize| -> Vec<Vec<f32>> { input.iter().map(|c| c[from..to].to_vec()).collect() };
    for keeps_running in [true, false] {
        let p = instantiate(&module);
        assert_eq!(set_component_state(&p, &first), kResultOk);
        assert_eq!(activate(&p, FS, 512, 2), kResultOk);
        let mut e = engine(FS, 2, &first);
        let (got, _) = run(&p.processor, &part(0, 2_048), &[], &[512], Mode::Separate);
        assert_same(&got, &reference(&mut e, &part(0, 2_048), &[], &[512]), "before the interrupted call");

        let component = p.component.clone();
        let interruption: Box<dyn FnOnce()> = Box::new(move || {
            let (_w, s) = stream(&state_to_bytes(&loaded));
            // SAFETY: valid stream for the call.
            assert_eq!(unsafe { component.setState(s.as_ptr()) }, kResultOk, "a state load does not wait for the audio thread");
        });
        let q = ComWrapper::new(Interrupting {
            id: P::Mix.id(),
            point: (100, P::Mix.desc().to_normalized(mix)),
            interruption: RefCell::new(Some(interruption)),
        });
        let middle = part(2_048, 2_560);
        let slices: Vec<&[f32]> = middle.iter().map(|c| c.as_slice()).collect();
        let (got, result, _, _) =
            block(&p.processor, Mode::Separate, &slices, Some(changes_of(vec![q.to_com_ptr::<IParamValueQueue>().unwrap()])));
        assert_eq!(result, kResultOk, "no audio is skipped because the main thread is in a state call");
        assert!(q.interruption.borrow().is_none(), "the load happened inside the call");
        // That call ran on the patch it had taken, with its own automation.
        assert_same(&got, &reference(&mut e, &middle, &[(100, P::Mix, mix)], &[512]), "the interrupted call");
        // A project saved now holds the load, whole: what that call published is older than it.
        assert_eq!(saved(&p), loaded, "the interrupted call's automation shows in a state saved after the load");
        let rest = part(2_560, 4_096);
        if keeps_running {
            // The next call takes the load, whole: the interrupted call's automation is older than it.
            e.load_patch(&loaded);
            let (got, _) = run(&p.processor, &rest, &[], &[512], Mode::Separate);
            assert_same(&got, &reference(&mut e, &rest, &[], &[512]), "the call after the load");
            assert_eq!(saved(&p), loaded);
            deactivate(&p);
        } else {
            // No further call comes: the host deactivates. The load is still the patch.
            deactivate(&p);
            assert_eq!(saved(&p), loaded, "a load no call took survives deactivation, whole");
            assert_eq!(activate(&p, FS, 512, 2), kResultOk);
            let (got, _) = run(&p.processor, &rest, &[], &[512], Mode::Separate);
            assert_same(&got, &reference(&mut engine(FS, 2, &loaded), &rest, &[], &[512]), "the next activation starts from the load");
            deactivate(&p);
        }
    }
}

#[test]
fn silence_flags_follow_the_tail_and_never_cover_sound() {
    let module = load_module();
    for channels in [2usize, 1] {
        let all = if channels == 2 { 0b11u64 } else { 0b1 };
        let p = instantiate(&module);
        // A long feedback tail.
        let patch = Patch::default().with(P::Feedback, 0.96).with(P::Diffusion, 0.5);
        assert_eq!(set_component_state(&p, &patch), kResultOk);
        assert_eq!(activate(&p, FS, 512, channels), kResultOk);
        let sound = 9_600usize;
        let tail = mut_core::TAIL_FRAMES as usize;
        let total = sound + tail + 8 * 512;
        let mut input = program(total, 40, channels);
        for c in input.iter_mut() {
            c[sound..].fill(0.0);
        }
        // The host's input silence flags are a hint the plugin must not act
        // on: here they claim silence while the buffers hold sound.
        let mut e = engine(FS, channels, &patch);
        let (mut first_silent, mut last_sound) = (None, 0usize);
        let mut pos = 0usize;
        while pos < total {
            let len = 512.min(total - pos);
            let mut a: Vec<Vec<f32>> = input.iter().map(|c| c[pos..pos + len].to_vec()).collect();
            let mut b: Vec<Vec<f32>> = (0..channels).map(|_| vec![9.0f32; len]).collect();
            let mut r = Raw::new(len as i32);
            r.inputs = Some(a.iter_mut().map(|c| c.as_mut_ptr()).collect());
            r.outputs = Some(b.iter_mut().map(|c| c.as_mut_ptr()).collect());
            r.in_flags = all;
            let (result, flags, _) = raw(&p.processor, &mut r);
            assert_eq!(result, kResultOk);
            let segment: Vec<Vec<f32>> = input.iter().map(|c| c[pos..pos + len].to_vec()).collect();
            assert_same(&b, &reference(&mut e, &segment, &[], &[512]), "the input's silence flags do not replace its samples");
            assert_eq!(flags & !all, 0, "no flag for a channel that does not exist");
            for (c, channel) in b.iter().enumerate() {
                let zero = channel.iter().all(|x| *x == 0.0);
                if flags & (1 << c) != 0 {
                    assert!(zero, "frame {pos}: channel {c} is flagged silent and holds sound");
                }
                if !zero {
                    last_sound = pos + len;
                }
            }
            if pos == 0 {
                // The first call is all zeros (nothing has come through the
                // window yet), and still not "silent": the plugin is full of
                // sound that has yet to come out.
                assert!(b.iter().all(|c| c.iter().all(|x| *x == 0.0)), "the first call is all zeros");
            }
            if pos < sound {
                assert_eq!(flags, 0, "frame {pos}: flagged silent while input is arriving");
            }
            if flags == all && first_silent.is_none() {
                first_silent = Some(pos);
            }
            if first_silent.is_some() {
                assert_eq!(flags, all, "frame {pos}: once quiet, every call is flagged until input returns");
            }
            pos += len;
        }
        let first_silent = first_silent.expect("the plugin never flagged silence");
        assert!(last_sound > sound + LATENCY + 20_000, "the patch has a real tail (last sound at frame {last_sound})");
        assert!(first_silent >= last_sound, "flagged at {first_silent}, sound until {last_sound}");
        assert!(first_silent <= sound + tail, "quiet by the reported tail: flagged at {first_silent}, input ended at {sound}, tail {tail}");
        // Input returns: the flags go at once, whatever this call's samples are.
        let again = program(512, 41, channels);
        let slices: Vec<&[f32]> = again.iter().map(|c| c.as_slice()).collect();
        let (_, _, flags, _) = block(&p.processor, Mode::Separate, &slices, None);
        assert_eq!(flags, 0, "new input: not silent");
        deactivate(&p);
        // An inactive processor overwrites what it is given and says so.
        let (out, result, flags, _) = block(&p.processor, Mode::Separate, &slices, None);
        assert_eq!((result, peak(&out), flags), (kResultOk, 0.0, all));
    }
}

#[test]
fn non_finite_and_huge_input_is_sanitized_like_the_engine_does() {
    let module = load_module();
    let p = instantiate(&module);
    let patch = worst();
    let mut input = program(8_192, 50, 2);
    for (i, bad) in
        [f32::NAN, f32::INFINITY, f32::NEG_INFINITY, 1e30, -1e30, 9.0, -8.5, f32::MAX, f32::MIN_POSITIVE / 2.0].iter().enumerate()
    {
        input[i % 2][700 + 311 * i] = *bad;
        input[(i + 1) % 2][5_000 + 97 * i] = *bad;
    }
    assert_eq!(set_component_state(&p, &patch), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let (got, _) = run(&p.processor, &input, &[], &[512, 64, 1024], Mode::InPlace);
    assert!(got.iter().all(|c| c.iter().all(|x| x.is_finite() && x.abs() <= 8.0)), "output is finite and inside the input limit");
    assert_same(&got, &reference(&mut engine(FS, 2, &patch), &input, &[], &[512]), "hostile samples");
    assert!(peak(&got) > 0.1);
    deactivate(&p);
    // Dry at Mix 0: the admitted input (clamped, zeros for non-finite), 2048 frames late.
    assert_eq!(set_component_state(&p, &Patch::default().with(P::Mix, 0.0)), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let (got, _) = run(&p.processor, &input, &[], &[512], Mode::Separate);
    for c in 0..2 {
        for i in LATENCY..8_192 {
            let admitted = mut_core::engine::sanitize_input(input[c][i - LATENCY]).0;
            assert_eq!(got[c][i].to_bits(), admitted.to_bits(), "channel {c} frame {i}");
        }
    }
    deactivate(&p);
}

#[test]
fn unusable_buffers_fail_the_call_silence_what_is_writable_and_leave_the_engine_alone() {
    let module = load_module();
    let p = instantiate(&module);
    let patch = worst();
    let input = program(8_192, 60, 2);
    assert_eq!(set_component_state(&p, &patch), kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let mut e = engine(FS, 2, &patch);
    let half: Vec<Vec<f32>> = input.iter().map(|c| c[..4_096].to_vec()).collect();
    let (got, _) = run(&p.processor, &half, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut e, &half, &[], &[512]), "before the bad calls");
    let state = saved(&p);
    // Every bad call carries a point that would be audible and visible if it were applied.
    let poison = || Some(changes(&[(P::Mix.id(), 0, 0.0), (P::Seed.id(), 0, 0.5)]));
    let frames = 64usize;
    let fresh = || (vec![vec![0.5f32; frames]; 2], vec![vec![0.5f32; frames]; 2]);
    let ptrs = |v: &mut [Vec<f32>]| -> Vec<*mut f32> { v.iter_mut().map(|c| c.as_mut_ptr()).collect() };
    let zeroed = |v: &[Vec<f32>]| v.iter().all(|c| c.iter().all(|x| *x == 0.0));

    // No output bus at all.
    let (mut a, _) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.changes = poison();
    assert_ne!(raw(&p.processor, &mut r).0, kResultOk, "no output bus");
    // An output bus without a channel array.
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.outputs = Some(ptrs(&mut b));
    r.no_out_array = true;
    r.changes = poison();
    assert_ne!(raw(&p.processor, &mut r).0, kResultOk, "no output channel array");
    // One output channel for a stereo engine: refused, the one channel silenced and flagged.
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.outputs = Some(vec![b[0].as_mut_ptr()]);
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "a mono output bus for a stereo engine");
    assert!(b[0].iter().all(|x| *x == 0.0) && b[1].iter().all(|x| *x == 0.5) && flags == 0b1);
    // Three output channels.
    let (mut a, mut b) = fresh();
    let mut third = vec![0.5f32; frames];
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.outputs = Some(vec![b[0].as_mut_ptr(), b[1].as_mut_ptr(), third.as_mut_ptr()]);
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "three output channels");
    assert!(zeroed(&b) && third.iter().all(|x| *x == 0.0) && flags == 0b111);
    // A null output channel: the other one is still silenced.
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.outputs = Some(vec![b[0].as_mut_ptr(), std::ptr::null_mut()]);
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "a null output channel");
    assert!(b[0].iter().all(|x| *x == 0.0) && flags == 0b1);
    // Both output channels in one buffer.
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    r.outputs = Some(vec![b[0].as_mut_ptr(), b[0].as_mut_ptr()]);
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "one buffer for both output channels");
    assert!(b[0].iter().all(|x| *x == 0.0) && flags == 0b11);
    // Output channels that overlap by half.
    let mut long = vec![0.5f32; frames + frames / 2];
    let (mut a, _) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(ptrs(&mut a));
    // SAFETY: the second pointer stays inside `long` for `frames` samples.
    r.outputs = Some(vec![long.as_mut_ptr(), unsafe { long.as_mut_ptr().add(frames / 2) }]);
    r.changes = poison();
    assert_ne!(raw(&p.processor, &mut r).0, kResultOk, "overlapping output channels");
    assert!(long.iter().all(|x| *x == 0.0));
    // An input that shares part of an output without being it.
    let mut long = vec![0.5f32; 2 * frames];
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    // SAFETY: the pointer stays inside `long` for `frames` samples.
    r.inputs = Some(vec![unsafe { long.as_mut_ptr().add(8) }, a[1].as_mut_ptr()]);
    r.outputs = Some(vec![long.as_mut_ptr(), b[1].as_mut_ptr()]);
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "an input shifted against its output");
    assert!(long[..frames].iter().all(|x| *x == 0.0) && b[1].iter().all(|x| *x == 0.0) && flags == 0b11);
    // A mono input bus for a stereo engine.
    let (mut a, mut b) = fresh();
    let mut r = Raw::new(frames as i32);
    r.inputs = Some(vec![a[0].as_mut_ptr()]);
    r.outputs = Some(ptrs(&mut b));
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "a mono input bus for a stereo engine");
    assert!(zeroed(&b) && flags == 0b11);
    // 64-bit samples were never negotiated: refused, and the 64-bit buffers do not keep stale sound.
    let mut wide = [vec![0.5f64; frames], vec![0.5f64; frames]];
    let mut r = Raw::new(frames as i32);
    r.sample_size = K64;
    r.outputs = Some(wide.iter_mut().map(|c| c.as_mut_ptr() as *mut f32).collect());
    r.changes = poison();
    let (result, flags, _) = raw(&p.processor, &mut r);
    assert_ne!(result, kResultOk, "64-bit samples");
    assert!(wide.iter().all(|c| c.iter().all(|x| *x == 0.0)) && flags == 0b11);
    // An unknown sample size and a negative length: refused, nothing touched.
    let (mut a, mut b) = fresh();
    for (size, length) in [(5, frames as i32), (K32, -1), (K32, i32::MIN)] {
        let mut r = Raw::new(length);
        r.sample_size = size;
        r.inputs = Some(ptrs(&mut a));
        r.outputs = Some(ptrs(&mut b));
        r.changes = poison();
        assert_ne!(raw(&p.processor, &mut r).0, kResultOk, "sample size {size}, {length} frames");
        assert!(b.iter().all(|c| c.iter().all(|x| *x == 0.5)));
    }
    // SAFETY: a null `ProcessData` is refused.
    assert_ne!(unsafe { p.processor.process(std::ptr::null_mut()) }, kResultOk);

    // None of that reached the engine: no point was applied and no time passed.
    assert_eq!(saved(&p), state);
    let rest: Vec<Vec<f32>> = input.iter().map(|c| c[4_096..].to_vec()).collect();
    let (got, _) = run(&p.processor, &rest, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut e, &rest, &[], &[512]), "after the bad calls");

    // A missing input is not a bad call: it is silence in, and the call's points count.
    let silent = vec![vec![0.0f32; 512]; 2];
    let events = canonical(vec![(0, P::Mix, 0.5), (100, P::Seed, 12.0)]);
    for variant in 0..4 {
        let (mut a, mut b) = (vec![vec![0.5f32; 512]; 2], vec![vec![9.0f32; 512]; 2]);
        let mut r = Raw::new(512);
        r.outputs = Some(ptrs(&mut b));
        r.changes = Some(changes(&points_in(&events, 0, 512)));
        match variant {
            0 => {}
            1 => {
                r.inputs = Some(ptrs(&mut a));
                r.no_in_array = true;
            }
            2 => {
                r.inputs = Some(ptrs(&mut a));
                r.declare_in = Some(0);
            }
            _ => r.inputs = Some(vec![std::ptr::null_mut(), std::ptr::null_mut()]),
        }
        assert_eq!(raw(&p.processor, &mut r).0, kResultOk, "missing input, variant {variant}");
        assert_same(&b, &reference(&mut e, &silent, &events, &[512]), &format!("missing input, variant {variant}"));
        assert_eq!(saved(&p), *e.patch());
    }
    // One channel missing: that channel is silent, the other is heard.
    let one = program(512, 61, 2);
    let (mut a, mut b) = (one.clone(), vec![vec![9.0f32; 512]; 2]);
    let mut r = Raw::new(512);
    r.inputs = Some(vec![std::ptr::null_mut(), a[1].as_mut_ptr()]);
    r.outputs = Some(ptrs(&mut b));
    assert_eq!(raw(&p.processor, &mut r).0, kResultOk);
    assert_same(&b, &reference(&mut e, &[vec![0.0; 512], one[1].clone()], &[], &[512]), "one input channel missing");
    // Both input channels from one buffer (a host feeding mono to both sides) is fine.
    let (mut a, mut b) = (one.clone(), vec![vec![9.0f32; 512]; 2]);
    let mut r = Raw::new(512);
    r.inputs = Some(vec![a[0].as_mut_ptr(), a[0].as_mut_ptr()]);
    r.outputs = Some(ptrs(&mut b));
    assert_eq!(raw(&p.processor, &mut r).0, kResultOk);
    assert_same(&b, &reference(&mut e, &[one[0].clone(), one[0].clone()], &[], &[512]), "one buffer for both input channels");
    deactivate(&p);
}

#[test]
fn two_instances_run_side_by_side_without_hearing_each_other() {
    let module = load_module();
    let (a, b) = (instantiate(&module), instantiate(&module));
    let (patch_a, patch_b) =
        (worst(), Patch::default().with(P::WarpMode, 1.0).with(P::WarpMix, 1.0).with(P::WarpShape, 0.25).with(P::Seed, 3.0));
    let (in_a, in_b) = (program(8_192, 70, 2), program(8_192, 71, 1));
    let (ev_a, ev_b) =
        (dense(8_192), canonical(vec![(100, P::Mix, 0.5), (3_000, P::WarpShape, -0.5), (3_000, P::Bypass, 1.0), (5_000, P::Bypass, 0.0)]));
    assert_eq!(set_component_state(&a, &patch_a), kResultOk);
    assert_eq!(set_component_state(&b, &patch_b), kResultOk);
    assert_eq!(saved(&a), patch_a, "a state set on one instance stays there");
    assert_eq!(saved(&b), patch_b);
    assert_eq!(activate(&a, FS, 512, 2), kResultOk);
    assert_eq!(activate(&b, 44_100.0, 256, 1), kResultOk);
    // Interleaved call by call, different rates, layouts and block sizes.
    let (mut out_a, mut out_b): (Vec<Vec<f32>>, Vec<Vec<f32>>) = (vec![Vec::new(); 2], vec![Vec::new(); 1]);
    let (mut pos_a, mut pos_b) = (0usize, 0usize);
    while pos_a < 8_192 || pos_b < 8_192 {
        if pos_a < 8_192 {
            let slices: Vec<&[f32]> = in_a.iter().map(|c| &c[pos_a..pos_a + 512]).collect();
            let (got, result, _, _) = block(&a.processor, Mode::InPlace, &slices, Some(changes(&points_in(&ev_a, pos_a, 512))));
            assert_eq!(result, kResultOk);
            out_a.iter_mut().zip(got).for_each(|(o, g)| o.extend(g));
            pos_a += 512;
        }
        for _ in 0..2 {
            if pos_b < 8_192 {
                let slices: Vec<&[f32]> = in_b.iter().map(|c| &c[pos_b..pos_b + 256]).collect();
                let (got, result, _, _) = block(&b.processor, Mode::Separate, &slices, Some(changes(&points_in(&ev_b, pos_b, 256))));
                assert_eq!(result, kResultOk);
                out_b.iter_mut().zip(got).for_each(|(o, g)| o.extend(g));
                pos_b += 256;
            }
        }
    }
    assert_same(&out_a, &reference(&mut engine(FS, 2, &patch_a), &in_a, &ev_a, &[512]), "instance A");
    assert_same(&out_b, &reference(&mut engine(44_100.0, 1, &patch_b), &in_b, &ev_b, &[256]), "instance B");
    assert!(peak(&out_a) > 0.05 && peak(&out_b) > 0.05);
    assert_ne!(saved(&a), saved(&b));
    deactivate(&a);
    deactivate(&b);
    // Many create/destroy cycles, connected and released in every order:
    // nothing leaks into later instances and nothing crashes on release.
    for round in 0..40 {
        let p = instantiate(&module);
        let (pc, cc) = (p.component.cast::<IConnectionPoint>().unwrap(), p.controller.cast::<IConnectionPoint>().unwrap());
        // SAFETY: plain lifecycle calls on valid objects.
        unsafe {
            assert_eq!(pc.connect(cc.as_ptr()), kResultOk);
            assert_eq!(cc.connect(pc.as_ptr()), kResultOk);
        }
        assert_eq!(saved(&p), Patch::default(), "round {round}: a new instance starts from the defaults");
        assert_eq!(activate(&p, FS, 64, 1 + round % 2), kResultOk);
        if round % 2 == 0 {
            let x = program(128, round as u64, 1 + round % 2);
            assert_eq!(run(&p.processor, &x, &[], &[64], Mode::InPlace).0[0].len(), 128);
        }
        if round % 3 != 0 {
            deactivate(&p);
        }
        // SAFETY: plain lifecycle calls.
        unsafe {
            if round % 4 < 2 {
                pc.disconnect(cc.as_ptr());
                cc.disconnect(pc.as_ptr());
            }
            if round % 2 == 0 {
                p.controller.terminate();
                p.component.terminate();
            } else {
                p.component.terminate();
                p.controller.terminate();
            }
        }
        let Plugin { component, processor, controller } = p;
        if round % 3 == 0 {
            drop((controller, cc, pc, processor, component));
        } else {
            drop((pc, processor, component, cc, controller));
        }
    }
}

/// Releases one reference through the object's own vtable and returns the count it reports.
///
/// # Safety
/// `ptr` must be a counted reference to a live COM object; it is consumed.
unsafe fn release<I: Interface>(ptr: ComPtr<I>) -> u32 {
    let raw = ptr.into_raw() as *mut FUnknown;
    // SAFETY: every VST3 interface starts with the `FUnknown` vtable.
    unsafe { ((*(*raw).vtbl).release)(raw) }
}

/// A host object that tells when the plugin has let go of it.
struct Tracked {
    dropped: Arc<AtomicBool>,
}

impl Drop for Tracked {
    fn drop(&mut self) {
        self.dropped.store(true, Ordering::Release);
    }
}

struct TrackedHandler(#[allow(dead_code)] Tracked);

impl Class for TrackedHandler {
    type Interfaces = (IComponentHandler,);
}

impl IComponentHandlerTrait for TrackedHandler {
    unsafe fn beginEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn performEdit(&self, _id: ParamID, _valueNormalized: ParamValue) -> tresult {
        kResultOk
    }
    unsafe fn endEdit(&self, _id: ParamID) -> tresult {
        kResultOk
    }
    unsafe fn restartComponent(&self, _flags: int32) -> tresult {
        kResultOk
    }
}

#[test]
fn reference_counts_return_to_zero_and_host_objects_are_let_go() {
    let module = load_module();
    for with_activation in [false, true] {
        let component = create::<IComponent>(&module.factory, &PROCESSOR_CID).unwrap();
        let controller = create::<IEditController>(&module.factory, &CONTROLLER_CID).unwrap();
        // Every interface of an object is one more reference to the same object.
        let processor = component.cast::<IAudioProcessor>().unwrap();
        let point = component.cast::<IConnectionPoint>().unwrap();
        let base = component.cast::<IPluginBase>().unwrap();
        let unknown = component.cast::<FUnknown>().unwrap();
        let control_point = controller.cast::<IConnectionPoint>().unwrap();
        let p = Plugin { component: component.clone(), processor: processor.clone(), controller: controller.clone() };
        // SAFETY: plain lifecycle calls.
        unsafe {
            assert_eq!(component.initialize(std::ptr::null_mut()), kResultOk);
            assert_eq!(controller.initialize(std::ptr::null_mut()), kResultOk);
            assert_eq!(point.connect(control_point.as_ptr()), kResultOk);
            assert_eq!(control_point.connect(point.as_ptr()), kResultOk);
        }
        // The plugin holds host objects only while it is told to.
        let gone = Arc::new(AtomicBool::new(false));
        let handler = ComWrapper::new(TrackedHandler(Tracked { dropped: gone.clone() })).to_com_ptr::<IComponentHandler>().unwrap();
        // SAFETY: valid handler pointer.
        assert_eq!(unsafe { controller.setComponentHandler(handler.as_ptr()) }, kResultOk);
        if with_activation {
            assert_eq!(activate(&p, FS, 256, 2), kResultOk);
            let x = program(1_024, 80, 2);
            run(&p.processor, &x, &dense(1_024), &[256], Mode::InPlace);
            // A view that is created and never attached is released like any object.
            // SAFETY: a NUL-terminated name; the result is an owned reference or null.
            let view = unsafe { ComPtr::from_raw(controller.createView(c"editor".as_ptr())) }.expect("the editor view");
            // SAFETY: consumed, counted reference.
            assert_eq!(unsafe { release(view) }, 0);
            // SAFETY: other view names are not offered.
            assert!(unsafe { controller.createView(c"settings".as_ptr()) }.is_null());
            // SAFETY: a null name is refused.
            assert!(unsafe { controller.createView(std::ptr::null()) }.is_null());
            deactivate(&p);
        }
        drop(handler);
        assert!(!gone.load(Ordering::Acquire), "the controller holds the handler it was given");
        // SAFETY: plain lifecycle calls.
        unsafe {
            assert_eq!(controller.setComponentHandler(std::ptr::null_mut()), kResultOk);
        }
        assert!(gone.load(Ordering::Acquire), "replacing the handler releases it");
        // SAFETY: plain lifecycle calls.
        unsafe {
            point.disconnect(control_point.as_ptr());
            control_point.disconnect(point.as_ptr());
            assert_eq!(controller.terminate(), kResultOk);
            assert_eq!(component.terminate(), kResultOk);
        }
        drop(p);
        // SAFETY: each pointer is a counted reference to a live object; the
        // counts the object reports go down to zero, one per reference.
        unsafe {
            assert_eq!(release(unknown), 4);
            assert_eq!(release(base), 3);
            assert_eq!(release(point), 2);
            assert_eq!(release(processor), 1);
            assert_eq!(release(component), 0, "the processor is gone with its last reference");
            assert_eq!(release(control_point), 1);
            assert_eq!(release(controller), 0, "the controller is gone with its last reference");
        }
    }
    // The factory itself.
    // SAFETY: the module's exported function; counted references.
    unsafe {
        let factory = module.factory.clone();
        let second = factory.cast::<IPluginFactory2>().unwrap();
        assert_eq!(release(second), 2);
        assert_eq!(release(factory), 1, "the module's own reference remains");
    }
}

#[test]
fn the_allocation_guard_observes_the_statically_linked_adapter() {
    // Positive control: activation allocates (engine, FFT plans) and the guard sees it.
    let module = static_module();
    let p = instantiate(&module);
    let (r, heap) = alloc_guard::guarded(|| activate(&p, FS, 256, 2));
    assert_eq!(r, kResultOk);
    assert!(heap.allocs > 1, "activation must be seen allocating: {heap:?}");
    let (_, heap) = alloc_guard::guarded(|| deactivate(&p));
    assert!(heap.frees > 1, "deactivation must be seen freeing: {heap:?}");
    // And it is the same plugin as the shared library: same audio.
    let input = program(6_144, 90, 2);
    let events = dense(6_144);
    let render_with = |module: &Module| {
        let p = instantiate(module);
        assert_eq!(set_component_state(&p, &worst()), kResultOk);
        assert_eq!(activate(&p, FS, 512, 2), kResultOk);
        let (out, _) = run(&p.processor, &input, &events, &[512], Mode::Separate);
        deactivate(&p);
        out
    };
    let a = render_with(&module);
    assert_same(&a, &render_with(&load_module()), "statically linked against the shared library");
    assert!(peak(&a) > 0.05);
    // The objects the next tests build directly are the same class again.
    let Linked { plugin: direct, .. } = linked();
    assert_eq!(set_component_state(&direct, &worst()), kResultOk);
    assert_eq!(activate(&direct, FS, 512, 2), kResultOk);
    assert_same(&run(&direct.processor, &input, &events, &[512], Mode::Separate).0, &a, "objects built directly");
    deactivate(&direct);
}

#[test]
fn process_does_not_allocate_or_free_under_worst_case_load() {
    // The worst spectral stack with the feedback at its cap, the editor's
    // telemetry on and never drained (so its ring fills and drops), dense
    // automation of every parameter, flushes, rejected sets, refused
    // layouts, state loads taken by the audio thread, every buffer layout.
    let Linked { plugin: p, port, link, .. } = linked();
    assert_eq!(set_component_state(&p, &worst()), kResultOk);
    assert_eq!(activate(&p, FS, 1024, 2), kResultOk);
    let ring = port.telemetry().expect("the editor's ring");
    ring.set_enabled(true);
    assert_eq!(port.sample_rate(), Some(FS));
    let mut rng = Rng::new(5);
    let input = program(4_096, 91, 2);
    let (mut rejected_sets, mut flushes, mut refused, mut loads, mut frames_done) = (0u32, 0, 0, 0, 0usize);
    for round in 0..160 {
        // Oversized-but-valid buffers too: 4096 frames with a declared maximum of 1024.
        let frames = [1usize, 7, 64, 127, 256, 1024, 0, 4096, 512, 513][round % 10];
        // Build the host objects outside the guarded call.
        let count = match round % 12 {
            11 => 4_500,
            5 => 3_900,
            _ => 40 + 8 * round,
        };
        let mut queues: Vec<Vec<(i32, f64)>> = vec![Vec::new(); PARAM_COUNT + 2];
        let mut offsets: Vec<i32> = (0..count).map(|_| rng.below(frames.max(1)) as i32).collect();
        offsets.sort();
        for at in offsets {
            let q = rng.below(PARAM_COUNT + 2);
            queues[q].push((at, rng.unit()));
        }
        if round % 17 == 16 {
            queues[3].push((0, f64::NAN));
        }
        let list: Vec<ComPtr<IParamValueQueue>> = queues
            .into_iter()
            .enumerate()
            .filter(|(_, pts)| !pts.is_empty())
            .map(|(i, pts)| queue(if i < PARAM_COUNT { 100 + i as u32 } else { 7_000 + i as u32 }, pts))
            .collect();
        let mut a: Vec<Vec<f32>> = input.iter().map(|c| c[..frames].to_vec()).collect();
        let mut b: Vec<Vec<f32>> = vec![vec![9.0f32; frames]; 2];
        let mut r = Raw::new(frames as i32);
        r.changes = Some(changes_of(list));
        let in_ptrs: Vec<*mut f32> = a.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let out_ptrs: Vec<*mut f32> = b.iter_mut().map(|c| c.as_mut_ptr()).collect();
        let layout = round % 7;
        r.outputs = Some(match layout {
            0 | 4 => out_ptrs.clone(),
            1 | 5 => in_ptrs.clone(),
            2 => vec![in_ptrs[1], in_ptrs[0]],
            3 => out_ptrs.clone(),
            // A refused layout: one buffer for both output channels.
            _ => vec![out_ptrs[0], out_ptrs[0]],
        });
        r.inputs = if layout == 3 { None } else { Some(in_ptrs) };
        if round % 9 == 4 {
            // A state load from the main thread: taken inside the next call.
            assert_eq!(set_component_state(&p, &if loads % 2 == 0 { FACTORY[1 + loads % 16].patch() } else { worst() }), kResultOk);
            loads += 1;
        }
        let before = meter(&port).rejected_event_sets;
        let (result, _, heap) = raw(&p.processor, &mut r);
        assert_eq!(
            heap,
            HeapUse::NONE,
            "round {round}: {frames} frames, {count} points, layout {layout}: the audio callback touched the heap"
        );
        if frames > 0 && layout == 6 {
            assert_ne!(result, kResultOk);
            refused += 1;
        } else {
            assert_eq!(result, kResultOk);
            frames_done += frames;
            if frames == 0 {
                flushes += 1;
            }
            rejected_sets += meter(&port).rejected_event_sets - before;
        }
        // `setProcessing` may come on the audio thread too.
        // SAFETY: plain call.
        let (_, heap) = alloc_guard::guarded(|| unsafe { p.processor.setProcessing((round % 2) as u8) });
        assert_eq!(heap, HeapUse::NONE);
    }
    assert!(
        rejected_sets >= 10 && flushes >= 10 && refused >= 10 && loads >= 10,
        "{rejected_sets} rejected, {flushes} flushes, {refused} refused, {loads} loads"
    );
    assert!(frames_done > 60_000);
    assert!(ring.dropped() > 0, "the telemetry ring filled and dropped: the pressure was real");
    assert_eq!(link.skipped_blocks.load(Ordering::Relaxed), 0);
    // Frames did arrive, in order, from the production engine.
    let mut last = None;
    let mut popped = 0;
    while let Some(frame) = ring.pop() {
        if let Some(previous) = last {
            assert!(frame.frame_index > previous);
        }
        last = Some(frame.frame_index);
        popped += 1;
    }
    assert_eq!(popped, ring.capacity(), "a full ring of {} frames", ring.capacity());
    assert_eq!(ring.capacity(), 64);
    deactivate(&p);
}

// ---- The controller's editor path, in process -----------------------------
//
// The editor port is not part of the VST3 ABI, so these tests use the same
// classes through the crate's library target: real COM objects with a real
// `IComponentHandler` attached.

struct Handler {
    log: Arc<Mutex<Vec<String>>>,
    /// Calls straight back into the controller from inside the handler, as some hosts do.
    reenter: RefCell<Option<ComPtr<IEditController>>>,
}

impl Class for Handler {
    type Interfaces = (IComponentHandler,);
}

impl Handler {
    fn note(&self, line: String) {
        self.log.lock().unwrap().push(line);
        if let Some(c) = self.reenter.borrow().as_ref() {
            let (_w, s) = stream(&[]);
            // SAFETY: valid stream; a re-entrant call a host is allowed to make.
            assert_eq!(unsafe { c.getState(s.as_ptr()) }, kResultOk, "getState from inside the handler must not deadlock");
        }
    }
}

impl IComponentHandlerTrait for Handler {
    unsafe fn beginEdit(&self, id: ParamID) -> tresult {
        self.note(format!("begin {id}"));
        kResultOk
    }
    unsafe fn performEdit(&self, id: ParamID, valueNormalized: ParamValue) -> tresult {
        self.note(format!("perform {id} {valueNormalized:.6}"));
        kResultOk
    }
    unsafe fn endEdit(&self, id: ParamID) -> tresult {
        self.note(format!("end {id}"));
        kResultOk
    }
    unsafe fn restartComponent(&self, flags: int32) -> tresult {
        self.note(format!("restart {flags}"));
        kResultOk
    }
}

fn attach_handler(controller: &ComPtr<IEditController>) -> (ComWrapper<Handler>, Arc<Mutex<Vec<String>>>) {
    let log = Arc::new(Mutex::new(Vec::new()));
    let handler = ComWrapper::new(Handler { log: log.clone(), reenter: RefCell::new(Some(controller.clone())) });
    let handler_ptr = handler.to_com_ptr::<IComponentHandler>().unwrap();
    // SAFETY: valid handler pointer.
    assert_eq!(unsafe { controller.setComponentHandler(handler_ptr.as_ptr()) }, kResultOk);
    (handler, log)
}

fn detach_handler(controller: &ComPtr<IEditController>, handler: &ComWrapper<Handler>) {
    // Break the reference cycle of the test fixture before it is dropped.
    *handler.reenter.borrow_mut() = None;
    // SAFETY: plain lifecycle calls.
    unsafe {
        controller.setComponentHandler(std::ptr::null_mut());
        controller.terminate();
    }
}

#[test]
fn editor_edits_reach_the_host_as_gestures_and_a_restore_supersedes_queued_ones() {
    let wrapper = ComWrapper::new(mutation_vst3::Controller::new());
    let shared = wrapper.shared().clone();
    let controller = wrapper.to_com_ptr::<IEditController>().unwrap();
    let (handler, log) = attach_handler(&controller);
    let port = mutation_vst3::editor_port(&shared);
    let take = || std::mem::take(&mut *log.lock().unwrap());

    // A gesture: nothing reaches the host from inside begin/set/end, everything at frame_done, each exactly once.
    assert!(port.begin(P::PivotHz));
    port.set(P::PivotHz, 2_500.0);
    port.end(P::PivotHz);
    assert!(take().is_empty(), "the port only queues: the host is never called while the editor is mid-frame");
    assert_eq!(port.param(P::PivotHz), 2_500.0, "the editor sees its own value at once");
    port.frame_done();
    let n = P::PivotHz.desc().to_normalized(2_500.0);
    assert_eq!(take(), vec!["begin 103".to_owned(), format!("perform 103 {n:.6}"), "end 103".to_owned()]);
    port.frame_done();
    assert!(take().is_empty(), "delivered once");
    // A discrete parameter travels as the normalized value of its whole number.
    assert!(port.begin(P::WarpMode));
    port.set(P::WarpMode, 1.7);
    port.end(P::WarpMode);
    port.frame_done();
    assert_eq!(take(), vec!["begin 100".to_owned(), "perform 100 1.000000".to_owned(), "end 100".to_owned()]);
    assert_eq!(port.param(P::WarpMode), 2.0);
    // A non-finite value from the editor is not an edit.
    assert!(port.begin(P::Mix));
    port.set(P::Mix, f64::NAN);
    port.end(P::Mix);
    port.frame_done();
    assert_eq!(take(), vec!["begin 116".to_owned(), "end 116".to_owned()]);
    assert_eq!(port.param(P::Mix), 1.0);

    // An edit queued before a component state arrives must not override it.
    assert!(port.begin(P::Feedback));
    port.set(P::Feedback, 0.85);
    let (_w, s) = stream(&state_to_bytes(&Patch::default().with(P::Feedback, 0.1)));
    // SAFETY: valid stream for the call.
    assert_eq!(unsafe { controller.setComponentState(s.as_ptr()) }, kResultOk);
    assert_eq!(port.restore_generation(), 1);
    port.end(P::Feedback);
    port.frame_done();
    assert_eq!(take(), vec!["begin 113".to_owned(), "end 113".to_owned()], "the stale value is dropped, the gesture still closes");
    assert_eq!(port.param(P::Feedback), 0.1, "the restored value stands");
    // SAFETY: plain query.
    assert_eq!(unsafe { controller.getParamNormalized(P::Feedback.id()) }.to_bits(), P::Feedback.desc().to_normalized(0.1).to_bits());
    // A rejected state is not a restore.
    let (_w, s) = stream(b"{}");
    // SAFETY: valid stream for the call.
    assert_ne!(unsafe { controller.setComponentState(s.as_ptr()) }, kResultOk);
    assert_eq!(port.restore_generation(), 1);

    // Host automation (setParamNormalized) is shown by the editor and never echoed.
    // SAFETY: plain call.
    assert_eq!(unsafe { controller.setParamNormalized(P::Erosion.id(), 1.0) }, kResultOk);
    assert_eq!(port.param(P::Erosion), 1.0);
    port.frame_done();
    assert!(take().is_empty());

    // A flood with no delivery: bounded, counted, gestures whole.
    let mut accepted = 0;
    for i in 0..20_000 {
        if port.begin(P::Diffusion) {
            accepted += 1;
            port.set(P::Diffusion, (i % 50) as f64 / 50.0);
            port.end(P::Diffusion);
        }
    }
    assert!(accepted > 500 && accepted < 20_000 && port.rejected_edits() > 0);
    port.frame_done();
    let lines = take();
    assert_eq!(lines.iter().filter(|l| l.starts_with("begin")).count(), accepted);
    assert_eq!(lines.iter().filter(|l| l.starts_with("end")).count(), accepted);
    let mut open = false;
    for line in lines.iter() {
        match line.split(' ').next().unwrap() {
            "begin" => {
                assert!(!open);
                open = true;
            }
            "perform" => assert!(open, "a value outside a gesture"),
            _ => {
                assert!(open);
                open = false;
            }
        }
    }
    assert!(!open);
    // What the editor holds is what the controller tells the host.
    for d in DESCRIPTORS.iter() {
        // SAFETY: plain query.
        let shown = unsafe { controller.getParamNormalized(d.id.id()) };
        assert_eq!(shown.to_bits(), d.to_normalized(mutation_vst3::controller_values(&shared).get(d.id)).to_bits(), "{}", d.key);
        assert_eq!(port.param(d.id), mutation_vst3::controller_values(&shared).get(d.id));
    }
    detach_handler(&controller, &handler);
}

/// The gestures in a host log as `(parameter ID, normalized value)`, checking
/// that each is a whole `begin / perform / end` of one parameter.
fn gestures(lines: &[String]) -> Vec<(u32, f64)> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let words = |l: &str| l.split(' ').map(str::to_owned).collect::<Vec<_>>();
        let (b, v, e) = (words(&lines[i]), words(&lines[i + 1]), words(&lines[i + 2]));
        assert_eq!((b[0].as_str(), v[0].as_str(), e[0].as_str()), ("begin", "perform", "end"), "{lines:?}");
        assert!(b[1] == v[1] && v[1] == e[1], "{lines:?}");
        out.push((b[1].parse().unwrap(), v[2].parse().unwrap()));
        i += 3;
    }
    out
}

#[test]
fn a_patch_loaded_in_the_editor_reaches_the_engine_as_one_set_and_the_host_hears_every_change() {
    let Linked { plugin: p, port, shared, link, connections } = linked();
    let (handler, log) = attach_handler(&p.controller);
    let take = || std::mem::take(&mut *log.lock().unwrap());
    let start = worst();
    let preset = FACTORY.iter().find(|f| f.name == "Percussive Ruin").expect("a factory preset").patch();
    assert!(DESCRIPTORS.iter().filter(|d| preset.get(d.id) != start.get(d.id)).count() >= 10, "a load that moves many parameters");
    // The host loads a project: component state, then the hand-off to the controller.
    assert_eq!(set_component_state(&p, &start), kResultOk);
    let (_w, s) = stream(&component_state(&p));
    // SAFETY: valid stream for the call.
    assert_eq!(unsafe { p.controller.setComponentState(s.as_ptr()) }, kResultOk);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    assert_eq!(port.sample_rate(), Some(FS), "the editor knows the active rate through the link");
    let generation = port.restore_generation();
    let mut e = engine(FS, 2, &start);
    let a = program(4_096, 100, 2);
    let silent = vec![vec![0.0f32; 4_096]; 2];
    let (got, _) = run(&p.processor, &a, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut e, &a, &[], &[512]), "before the load");

    // The editor loads a preset (from its own thread; it only queues and posts).
    assert!(port.load_patch(&preset));
    assert!(take().is_empty(), "the host is not called from inside the port");
    assert_eq!(port.restore_generation(), generation, "an editor load is not a host restore: the editor keeps its state");
    for d in DESCRIPTORS.iter() {
        assert_eq!(port.param(d.id), preset.get(d.id), "{}: the editor shows the loaded value at once", d.key);
    }
    assert_eq!(saved(&p), preset, "a project saved now holds the loaded patch, whole");
    assert_eq!(link.patch(), preset);

    // The audio thread takes it at its next call boundary, as one set. The
    // host has not delivered anything yet.
    e.load_patch(&preset);
    let (got, _) = run(&p.processor, &silent[..].iter().map(|c| c[..512].to_vec()).collect::<Vec<_>>(), &[], &[512], Mode::Separate);
    let want = reference(&mut e, &[vec![0.0; 512], vec![0.0; 512]], &[], &[512]);
    assert_same(&got, &want, "the call that takes the loaded patch");
    assert!(peak(&got) > 1e-3, "the history continued through the load");

    // The UI thread tells the host: one whole gesture per changed parameter, nothing for the others.
    port.frame_done();
    let told = gestures(&take());
    let changed: Vec<(u32, f64)> = DESCRIPTORS
        .iter()
        .filter(|d| preset.get(d.id).to_bits() != start.get(d.id).to_bits())
        .map(|d| (d.id.id(), d.to_normalized(preset.get(d.id))))
        .collect();
    assert_eq!(told.len(), changed.len());
    for ((id, n), (want_id, want_n)) in told.iter().zip(changed.iter()) {
        assert_eq!(id, want_id, "in parameter order, changed parameters only");
        assert!((n - want_n).abs() < 1e-6);
    }
    port.frame_done();
    assert!(take().is_empty(), "told once");

    // The host hands the values back as parameter points, as it does with
    // every edit. They are the values the engine already holds: nothing moves.
    let echo: Vec<(u32, i32, f64)> = changed.iter().map(|(id, n)| (*id, 0, *n)).collect();
    for d in DESCRIPTORS.iter() {
        assert_eq!(
            d.to_plain(d.to_normalized(preset.get(d.id))),
            preset.get(d.id),
            "{}: the preset survives the normalized round trip",
            d.key
        );
    }
    let rest: Vec<Vec<f32>> = silent.iter().map(|c| c[512..].to_vec()).collect();
    let slices: Vec<&[f32]> = rest.iter().map(|c| &c[..512]).collect();
    let (first, result, _, _) = block(&p.processor, Mode::Separate, &slices, Some(changes(&echo)));
    assert_eq!(result, kResultOk);
    let tail: Vec<Vec<f32>> = rest.iter().map(|c| c[512..].to_vec()).collect();
    let (more, _) = run(&p.processor, &tail, &[], &[512], Mode::Separate);
    let got: Vec<Vec<f32>> = first
        .into_iter()
        .zip(more)
        .map(|(mut x, y)| {
            x.extend(y);
            x
        })
        .collect();
    assert_same(&got, &reference(&mut e, &rest, &[], &[512]), "the host's echo of the load changes nothing");
    assert_eq!(saved(&p), preset);
    assert_eq!(meter(&port).rejected_event_sets, 0);

    // A load is refused while a gesture is open, and then nothing changes anywhere.
    assert!(port.begin(P::Mix));
    port.set(P::Mix, 0.5);
    let rejected = port.rejected_edits();
    assert!(!port.load_patch(&Patch::default()));
    assert_eq!(port.rejected_edits(), rejected + 1);
    assert_eq!((saved(&p), port.param(P::Seed)), (preset, preset.get(P::Seed)));
    port.end(P::Mix);
    port.frame_done();
    assert_eq!(gestures(&take()), vec![(P::Mix.id(), 0.5)]);

    // An edit still queued when a load is made stays in front of it: the
    // host hears the edit, then the load's value for that parameter.
    assert!(port.begin(P::Erosion));
    port.set(P::Erosion, 0.123);
    port.end(P::Erosion);
    let reference_patch = Patch::default();
    assert!(port.load_patch(&reference_patch));
    port.frame_done();
    let told = gestures(&take());
    assert_eq!(told[0], (P::Erosion.id(), 0.123));
    assert!(told[1..].contains(&(P::Erosion.id(), 0.0)), "the load's value for the edited parameter follows the edit");
    assert_eq!(saved(&p), reference_patch);
    // Loading what is already there announces nothing and still succeeds.
    assert!(port.load_patch(&reference_patch));
    port.frame_done();
    assert!(take().is_empty());

    // A host restore that arrives after a load, before the UI thread ran:
    // the restore is newer, the load's values are not announced over it.
    assert!(port.load_patch(&preset));
    let (_w, s) = stream(&state_to_bytes(&start));
    // SAFETY: valid stream for the call.
    assert_eq!(unsafe { p.controller.setComponentState(s.as_ptr()) }, kResultOk);
    port.frame_done();
    assert!(take().iter().all(|l| !l.starts_with("perform")), "superseded values are not sent");
    assert_eq!(mutation_vst3::controller_values(&shared), start);

    // A load while the processor is not active is the patch of the next activation.
    deactivate(&p);
    assert_eq!(port.sample_rate(), None);
    assert!(port.load_patch(&preset));
    assert_eq!(saved(&p), preset);
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let (got, _) = run(&p.processor, &a, &[], &[512], Mode::Separate);
    assert_same(&got, &reference(&mut engine(FS, 2, &preset), &a, &[], &[512]), "activation after an editor load");
    deactivate(&p);
    port.frame_done();
    take();

    // Without the link only the per-parameter path is left: the load is
    // still taken and announced, and the component is not touched.
    // SAFETY: plain lifecycle calls.
    unsafe {
        connections.0.disconnect(connections.1.as_ptr());
        connections.1.disconnect(connections.0.as_ptr());
    }
    assert!(port.meter().is_none() && port.telemetry().is_none() && port.sample_rate().is_none());
    assert!(port.load_patch(&worst()));
    assert_eq!(saved(&p), preset, "no link: the component hears of it only through the host");
    port.frame_done();
    let told = gestures(&take());
    assert_eq!(
        told.len(),
        DESCRIPTORS.iter().filter(|d| worst().get(d.id) != preset.get(d.id)).count(),
        "against what the controller held"
    );
    assert!(told.len() >= 10);
    // What the host would now deliver brings the component to the same patch.
    assert_eq!(activate(&p, FS, 512, 2), kResultOk);
    let all: Vec<(u32, i32, f64)> = DESCRIPTORS.iter().map(|d| (d.id.id(), 0, d.to_normalized(worst().get(d.id)))).collect();
    assert_eq!(flush(&p.processor, &all), kResultOk);
    assert_eq!(saved(&p), worst());
    deactivate(&p);
    detach_handler(&p.controller, &handler);
}

#[test]
fn loads_queries_and_audio_on_four_threads_never_show_half_a_patch() {
    // The audio thread processes, the host's main thread loads states, the
    // editor's thread (its own thread on X11) loads presets, and a fourth
    // thread saves: every saved state is one of the patches that were
    // loaded, whole. Every party does a fixed amount of its own work, so
    // the test does not depend on how many cores there are.
    let Linked { plugin: p, port, .. } = linked();
    // Four patches that differ from each other and from the default in nearly every parameter.
    let patches: Vec<Patch> = (1..=4)
        .map(|k| {
            let mut patch = Patch::default();
            for d in DESCRIPTORS.iter() {
                let steps = d.step_count().max(1) as f64;
                let n = if d.is_stepped() { ((k as f64) % (steps + 1.0)) / steps } else { 0.11 + 0.19 * k as f64 };
                patch.set(d.id, wire(d.id, d.to_plain(n)));
            }
            patch
        })
        .collect();
    for (i, a) in patches.iter().enumerate() {
        // Any mixture of two of them (or of one and the default) is none of them.
        for b in patches[..i].iter().chain(std::iter::once(&Patch::default())) {
            let differing = DESCRIPTORS.iter().filter(|d| a.get(d.id) != b.get(d.id)).count();
            assert!(differing >= 16, "two of the test's patches differ in {differing} parameters only");
        }
    }
    let docs: Vec<Vec<u8>> = patches.iter().map(state_to_bytes).collect();
    assert_eq!(activate(&p, FS, 64, 2), kResultOk);
    let input = program(64, 120, 2);
    let start = std::sync::Barrier::new(4);
    let (host_states, editor_states): (Vec<Patch>, Vec<Patch>) = (vec![patches[0], patches[1]], vec![patches[2], patches[3]]);
    // Every thread does at least this much of its own work and then goes on
    // until the reader has seen loads arrive: nothing here depends on how
    // many cores there are or who is scheduled first.
    const LEAST: usize = 2_000;
    let done = AtomicBool::new(false);
    let turns = |i: usize| i < LEAST || !done.load(Ordering::Acquire);
    // Uneven pauses, so that on one core the threads do not fall into a fixed rotation.
    let pause = |rng: &mut Rng| (0..=rng.below(3)).for_each(|_| std::thread::yield_now());
    let (seen, shown, reads) = std::thread::scope(|scope| {
        let audio = scope.spawn(|| {
            start.wait();
            let (mut calls, mut rng) = (0, Rng::new(1));
            while turns(calls) {
                let slices: Vec<&[f32]> = input.iter().map(|c| c.as_slice()).collect();
                let (out, result, _, _) = block(&p.processor, Mode::InPlace, &slices, None);
                assert_eq!(result, kResultOk);
                assert!(out.iter().all(|c| c.iter().all(|x| x.is_finite())));
                calls += 1;
                pause(&mut rng);
            }
        });
        let main = scope.spawn(|| {
            start.wait();
            let (mut loads, mut rng) = (0, Rng::new(2));
            while turns(loads) {
                let (_w, s) = stream(&docs[loads % 2]);
                // SAFETY: valid stream for the call.
                assert_eq!(unsafe { p.component.setState(s.as_ptr()) }, kResultOk);
                // The UI thread's other job: hand the editor's queued gestures to the host.
                port.frame_done();
                loads += 1;
                pause(&mut rng);
            }
        });
        let editor = scope.spawn(|| {
            start.wait();
            let (mut tries, mut taken, mut rng) = (0, 0, Rng::new(3));
            while turns(tries) {
                // Refused while the UI thread has not drained the previous announcements.
                taken += port.load_patch(&editor_states[taken % 2]) as usize;
                tries += 1;
                pause(&mut rng);
            }
            taken
        });
        start.wait();
        // The other threads stop when the reader is done, also when it is done by failing.
        struct Stop<'a>(&'a AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let stop = Stop(&done);
        let mut seen = std::collections::BTreeSet::new();
        let mut shown = std::collections::BTreeSet::new();
        let (mut reads, mut rng) = (0usize, Rng::new(4));
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(60);
        // Until loads have been seen in the component and in the controller.
        while reads < LEAST || seen.is_empty() || shown.is_empty() {
            assert!(std::time::Instant::now() < deadline, "after {reads} reads the component showed {seen:?} and the controller {shown:?}");
            let got = saved(&p);
            match patches.iter().position(|x| *x == got) {
                Some(k) => {
                    seen.insert(k);
                }
                // Until the first load lands the state is the default, and never again after it.
                None if seen.is_empty() && got == Patch::default() => {}
                None => panic!("a saved state is none of the loaded patches: {got:?}"),
            }
            let (w, s) = stream(&[]);
            // SAFETY: valid stream for the call.
            assert_eq!(unsafe { p.controller.getState(s.as_ptr()) }, kResultOk);
            let held = state_from_bytes(&w.data.borrow()).expect("the controller writes a valid state");
            match editor_states.iter().position(|x| *x == held) {
                Some(k) => {
                    shown.insert(k);
                }
                None if shown.is_empty() && held == Patch::default() => {}
                None => panic!("the controller holds none of the patches loaded in the editor: {held:?}"),
            }
            reads += 1;
            pause(&mut rng);
        }
        drop(stop);
        audio.join().unwrap();
        main.join().unwrap();
        assert!(editor.join().unwrap() >= 2, "the editor's loads were taken");
        (seen, shown, reads)
    });
    assert!(!seen.is_empty() && !shown.is_empty() && reads >= LEAST);
    assert!(host_states.contains(&saved(&p)) || editor_states.contains(&saved(&p)));
    // Whatever was loaded last is what the engine holds after its next call, and the store agrees.
    let last = saved(&p);
    let slices: Vec<&[f32]> = input.iter().map(|c| c.as_slice()).collect();
    assert_eq!(block(&p.processor, Mode::InPlace, &slices, None).1, kResultOk);
    assert_eq!(saved(&p), last);
    assert_eq!(meter(&port).rejected_event_sets, 0);
    deactivate(&p);
    assert_eq!(saved(&p), last);
}

#[test]
fn telemetry_and_the_meter_cross_the_link_only_while_the_editor_asks() {
    let Linked { plugin: p, port, connections, .. } = linked();
    assert_eq!(set_component_state(&p, &worst()), kResultOk);
    assert_eq!(port.sample_rate(), None, "not active: no rate");
    assert_eq!(activate(&p, 44_100.0, 256, 2), kResultOk);
    assert_eq!(port.sample_rate(), Some(44_100.0));
    let ring = port.telemetry().unwrap();
    let input = program(8_192, 110, 2);
    // Editor closed: nothing is published.
    let (_, before) = port.meter().unwrap().unwrap();
    run(&p.processor, &input, &[], &[256], Mode::Separate);
    assert!(ring.pop().is_none(), "no editor, no frames");
    let (m, after) = port.meter().unwrap().unwrap();
    assert_eq!(after.wrapping_sub(before), 32, "the meter is published once per call");
    assert!(m.input_peak[0] > 0.1 && m.output_peak[0] > 0.0 && !m.quiet);
    // Editor open: one frame per hop, from the production engine.
    ring.set_enabled(true);
    let mut frames = Vec::new();
    for chunk in 0..4 {
        let part: Vec<Vec<f32>> = input.iter().map(|c| c[chunk * 2_048..(chunk + 1) * 2_048].to_vec()).collect();
        run(&p.processor, &part, &[], &[256], Mode::InPlace);
        while let Some(f) = ring.pop() {
            frames.push(f);
        }
    }
    assert_eq!(frames.len(), 16, "8192 frames are 16 hops");
    assert!(frames.windows(2).all(|w| w[1].frame_index == w[0].frame_index + 1), "consecutive frames, no gap");
    assert!(frames.iter().all(|f| f.input.iter().any(|x| *x > 0.0) && f.output.iter().any(|x| *x > 0.0)), "real spectra");
    assert!(frames.iter().any(|f| f.feedback_norm > 0.0));
    assert_eq!(ring.dropped(), 0);
    // Disconnected: the editor is told there is nothing, not shown the last picture.
    // SAFETY: plain lifecycle calls.
    unsafe {
        connections.1.disconnect(connections.0.as_ptr());
    }
    assert!(port.meter().is_none() && port.telemetry().is_none() && port.sample_rate().is_none());
    deactivate(&p);
}
