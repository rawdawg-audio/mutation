//! A minimal CLAP host for the MUT-09 tests (clack-host): it loads the
//! built plugin library through its real `clap_entry`, counts what the
//! plugin asks of it, wires audio buffers the ways a host may (separate, in
//! place, overlapping), puts canonical events on the wire and collects what
//! comes back. Nothing here calls the engine except to compute expected
//! output.
#![allow(dead_code)]
#![allow(clippy::unnecessary_mut_passed)] // host extension wrappers differ in which calls take `&mut`

use clack_extensions::audio_ports_config::PluginAudioPortsConfig;
use clack_extensions::params::{
    HostParams, HostParamsImplMainThread, HostParamsImplShared, ParamClearFlags, ParamRescanFlags, PluginParams,
};
use clack_extensions::state::{HostState, HostStateImpl, PluginState};
use clack_host::events::event_types::ParamValueEvent;
use clack_host::events::io::EventBuffer;
use clack_host::events::spaces::CoreEventSpace;
use clack_host::events::Pckn;
use clack_host::prelude::*;
use clack_host::utils::ClapId;
use mut_core::analysis;
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS};
use mut_core::state::state_to_bytes;
use mut_core::{AudioBlock, Engine, PrepareSpec, TimedEvent};
use std::ffi::CString;
use std::path::PathBuf;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::ThreadId;

/// What the plugin asked of the host.
#[derive(Default)]
pub struct Counters {
    pub callbacks: AtomicU32,
    pub flushes: AtomicU32,
    pub processes: AtomicU32,
    pub restarts: AtomicU32,
    pub rescans: AtomicU32,
    pub dirty: AtomicU32,
    /// Main-thread-only host functions called from another thread.
    pub off_thread: AtomicU32,
}

impl Counters {
    pub fn get(&self, counter: &AtomicU32) -> u32 {
        counter.load(Ordering::Relaxed)
    }
}

pub struct HostShared(pub Arc<Counters>);

impl<'a> SharedHandler<'a> for HostShared {
    fn request_restart(&self) {
        self.0.restarts.fetch_add(1, Ordering::Relaxed);
    }
    fn request_process(&self) {
        self.0.processes.fetch_add(1, Ordering::Relaxed);
    }
    fn request_callback(&self) {
        self.0.callbacks.fetch_add(1, Ordering::Relaxed);
    }
}

impl HostParamsImplShared for HostShared {
    fn request_flush(&self) {
        self.0.flushes.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct HostMain(pub Arc<Counters>, pub ThreadId);

impl HostMain {
    fn on_main(&self) {
        if std::thread::current().id() != self.1 {
            self.0.off_thread.fetch_add(1, Ordering::Relaxed);
        }
    }
}

impl<'a> MainThreadHandler<'a> for HostMain {}

impl HostParamsImplMainThread for HostMain {
    fn rescan(&self, flags: ParamRescanFlags) {
        self.on_main();
        assert_eq!(flags, ParamRescanFlags::VALUES, "only the values ever change");
        self.0.rescans.fetch_add(1, Ordering::Relaxed);
    }
    fn clear(&self, _param_id: ClapId, _flags: ParamClearFlags) {}
}

impl HostStateImpl for HostMain {
    fn mark_dirty(&self) {
        self.on_main();
        self.0.dirty.fetch_add(1, Ordering::Relaxed);
    }
}

pub struct HostAudio(pub Arc<Counters>);

impl<'a> AudioProcessorHandler<'a> for HostAudio {}

pub struct TestHost;

impl HostHandlers for TestHost {
    type Shared<'a> = HostShared;
    type MainThread<'a> = HostMain;
    type AudioProcessor<'a> = HostAudio;

    fn declare_extensions(builder: &mut HostExtensions<Self>, _shared: &Self::Shared<'_>) {
        builder.register::<HostParams>().register::<HostState>();
    }
}

/// Path of the plugin library that Cargo built for this test run. It sits
/// next to the test executable (`target/<profile>/deps`); the copy one
/// level up is only refreshed by `cargo build` and may be stale.
pub fn library_path() -> PathBuf {
    let exe = std::env::current_exe().unwrap();
    let name = if cfg!(windows) { "mutation_clap.dll" } else { "libmutation_clap.so" };
    let path = exe.parent().unwrap().join(name);
    assert!(path.is_file(), "plugin library not found at {}", path.display());
    path
}

/// The shared library, loaded with `dlopen` through its exported `clap_entry`.
pub fn load_entry() -> PluginEntry {
    // SAFETY: loads this repository's own freshly built CLAP library.
    unsafe { PluginEntry::load(library_path()) }.expect("clap_entry must load")
}

/// The same plugin, linked into the test executable instead of loaded from
/// the shared library.
///
/// A dynamically loaded Rust library carries its own allocator and its own
/// statics: what it allocates never passes through the test executable's
/// counting allocator, and its instances' cores cannot be reached. The
/// adapter's code is therefore also linked statically (the crate is built
/// as a library too) and driven through the very same `clap_entry`
/// descriptor and C function table.
pub fn static_entry() -> PluginEntry {
    // SAFETY: the descriptor is this crate's own exported entry, compiled into this executable.
    unsafe { PluginEntry::load_from_raw(&mutation_clap::clap_entry, c"/in-process/Mutation.clap") }.expect("in-process clap_entry")
}

pub struct Instance {
    pub counters: Arc<Counters>,
    pub plugin: PluginInstance<TestHost>,
}

pub fn instantiate(entry: &PluginEntry) -> Instance {
    let counters = Arc::new(Counters::default());
    let info = HostInfo::new("mut-test-host", "mutation", "https://example.invalid", "0.0.0").unwrap();
    let id = CString::new(mut_core::CLAP_ID).unwrap();
    let (c1, c2) = (counters.clone(), counters.clone());
    let main = std::thread::current().id();
    let plugin =
        PluginInstance::<TestHost>::new(move |_| HostShared(c1), move |_| HostMain(c2, main), entry, &id, &info).expect("create plugin");
    Instance { counters, plugin }
}

/// Serializes the creation of statically linked instances, so the core of a
/// new one can be told from every other in `mutation_clap::live_cores`.
static CREATING: Mutex<()> = Mutex::new(());

/// A statically linked instance together with its core: what the editor
/// window of that instance would be given.
pub fn instantiate_static() -> (Instance, Arc<mutation_clap::Core>) {
    let _one_at_a_time = CREATING.lock().unwrap_or_else(|p| p.into_inner());
    let before = mutation_clap::live_cores();
    let inst = instantiate(&static_entry());
    let mut new: Vec<_> = mutation_clap::live_cores().into_iter().filter(|c| !before.iter().any(|b| Arc::ptr_eq(b, c))).collect();
    assert_eq!(new.len(), 1, "exactly one core belongs to the instance just created");
    (inst, new.remove(0))
}

pub const FS: f64 = 48_000.0;

pub fn config(rate: f64, max: u32) -> PluginAudioConfiguration {
    PluginAudioConfiguration { sample_rate: rate, min_frames_count: 1, max_frames_count: max }
}

/// Selects the mono-to-mono (1) or stereo-to-stereo (2) port configuration.
pub fn select_channels(inst: &mut Instance, channels: usize) -> bool {
    let mut handle = inst.plugin.plugin_handle();
    let ext = handle.get_extension::<PluginAudioPortsConfig>().expect("audio-ports-config extension");
    ext.select(&mut handle, ClapId::new(channels as u32)).is_ok()
}

pub fn save_state(inst: &mut Instance) -> Vec<u8> {
    let mut handle = inst.plugin.plugin_handle();
    let state = handle.get_extension::<PluginState>().expect("state extension");
    let mut bytes = Vec::new();
    state.save(&mut handle, &mut bytes).expect("state.save");
    bytes
}

pub fn load_state(inst: &mut Instance, bytes: &[u8]) -> bool {
    let mut handle = inst.plugin.plugin_handle();
    let state = handle.get_extension::<PluginState>().expect("state extension");
    state.load(&mut handle, &mut std::io::Cursor::new(bytes)).is_ok()
}

/// Every parameter as the host reads it back.
pub fn values_of(inst: &mut Instance) -> Patch {
    let mut h = inst.plugin.plugin_handle();
    let params = h.get_extension::<PluginParams>().unwrap();
    Patch(std::array::from_fn(|i| params.get_value(&mut h, ClapId::new(DESCRIPTORS[i].id.id())).unwrap()))
}

/// Loads `patch` through the state extension.
pub fn set_patch(inst: &mut Instance, patch: &Patch) {
    assert!(load_state(inst, &state_to_bytes(patch)), "state.load");
}

pub fn start_at(inst: &mut Instance, rate: f64, max: u32) -> StartedPluginAudioProcessor<TestHost> {
    let c = inst.counters.clone();
    inst.plugin.activate(move |_, _| HostAudio(c), config(rate, max)).expect("activate").start_processing().expect("start_processing")
}

pub fn start(inst: &mut Instance, max: u32) -> StartedPluginAudioProcessor<TestHost> {
    start_at(inst, FS, max)
}

// ---- Patches, signals, events ---------------------------------------------

/// Every operator at once, as hard as it goes (the load of MUT-06).
pub fn worst() -> Patch {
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

/// Audio as one `Vec` per channel.
pub type Channels = Vec<Vec<f32>>;

pub fn silence(channels: usize, frames: usize) -> Channels {
    vec![vec![0.0; frames]; channels]
}

/// Noise with two tones, different in each channel, well below the ceiling.
pub fn test_input(channels: usize, frames: usize) -> Channels {
    (0..channels)
        .map(|c| {
            let noise = analysis::noise(11 + c as u64, frames, 0.25);
            let tone = analysis::sine(frames, 440.0 * (c + 1) as f64, FS, 0.2, 0.3);
            noise.iter().zip(tone.iter()).map(|(a, b)| a + b).collect()
        })
        .collect()
}

pub fn peak(audio: &Channels) -> f32 {
    audio.iter().flat_map(|c| c.iter()).fold(0.0f32, |m, v| m.max(v.abs()))
}

/// `true` if every sample is exactly zero.
pub fn silent(audio: &Channels) -> bool {
    audio.iter().flat_map(|c| c.iter()).all(|v| *v == 0.0)
}

/// The first sample at which two signals differ in any bit.
pub fn first_difference(a: &Channels, b: &Channels) -> Option<(usize, usize, f32, f32)> {
    assert_eq!(a.len(), b.len(), "channel counts");
    for (c, (x, y)) in a.iter().zip(b.iter()).enumerate() {
        assert_eq!(x.len(), y.len(), "lengths");
        if let Some(i) = (0..x.len()).find(|i| x[*i].to_bits() != y[*i].to_bits()) {
            return Some((c, i, x[i], y[i]));
        }
    }
    None
}

pub fn bit_equal(a: &Channels, b: &Channels) -> bool {
    first_difference(a, b).is_none()
}

/// One canonical timed parameter event: plain value, absolute frame.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Ev {
    pub at: usize,
    pub id: u32,
    pub value: f64,
}

pub fn ev(at: usize, id: P, value: f64) -> Ev {
    Ev { at, id: id.id(), value }
}

pub fn param_event(time: u32, id: u32, value: f64) -> ParamValueEvent {
    ParamValueEvent::new(time, ClapId::new(id), Pckn::match_all(), value)
}

/// Dense automation over a stream of `frames` frames: two events on every
/// sample of a 1536-frame stretch (two of them on the same parameter now and
/// then, so the order inside a sample matters), and one every 97 frames
/// elsewhere, including mode, seed and bypass changes. Fewer than 4096
/// events in all, so any block of the stream is inside the budget.
pub fn dense_automation(frames: usize, seed: u64) -> Vec<Ev> {
    let mut rng = analysis::Rng::new(seed);
    let continuous: Vec<P> = P::ALL.iter().copied().filter(|id| !id.desc().is_stepped()).collect();
    let mut events = Vec::new();
    let one = |rng: &mut analysis::Rng, at: usize, events: &mut Vec<Ev>| {
        let id = continuous[rng.below(continuous.len())];
        events.push(ev(at, id, id.desc().to_plain(rng.unit())));
    };
    let dense = 2048.min(frames / 2)..(2048 + 1536).min(frames);
    for at in 0..frames {
        if dense.contains(&at) {
            one(&mut rng, at, &mut events);
            if at % 5 == 0 {
                // The same parameter twice on one sample: the later one wins.
                let last = *events.last().unwrap();
                events.push(Ev { value: P::from_id(last.id).unwrap().desc().to_plain(rng.unit()), ..last });
            } else {
                one(&mut rng, at, &mut events);
            }
        } else if at % 97 == 0 {
            match (at / 97) % 9 {
                0 => events.push(ev(at, P::WarpMode, rng.below(3) as f64)),
                3 => events.push(ev(at, P::Seed, rng.below(65_536) as f64)),
                6 => events.push(ev(at, P::Bypass, rng.below(2) as f64)),
                _ => one(&mut rng, at, &mut events),
            }
        }
    }
    assert!(events.len() <= 4096, "the automation must fit one call: {}", events.len());
    events
}

/// The events of `pos .. pos + len` as the wire events of that block.
pub fn wire(events: &[Ev], next: &mut usize, pos: usize, len: usize) -> EventBuffer {
    let mut buf = EventBuffer::new();
    while *next < events.len() && events[*next].at < pos + len {
        let e = events[*next];
        buf.push(&param_event((e.at - pos) as u32, e.id, e.value));
        *next += 1;
    }
    buf
}

// ---- Calls ----------------------------------------------------------------

/// What the plugin sent back.
#[derive(Default, Debug)]
pub struct Returned {
    /// `(parameter, plain value)` of every PARAM_VALUE.
    pub values: Vec<(P, f64)>,
    /// `(is begin, parameter)` of every gesture event.
    pub gestures: Vec<(bool, P)>,
    /// The status of every call and the frame it started at.
    pub statuses: Vec<(usize, ProcessStatus)>,
    /// The output constant mask after every call (same order).
    pub masks: Vec<u64>,
}

/// Sorts what one call returned into `back`.
pub fn collect(out_buf: &EventBuffer, back: &mut Returned) {
    for e in out_buf.iter() {
        assert_eq!(e.header().time(), 0, "the plugin reports editor edits at the start of the block");
        match e.as_core_event() {
            Some(CoreEventSpace::ParamValue(v)) => back.values.push((P::from_id(v.param_id().unwrap().get()).unwrap(), v.value())),
            Some(CoreEventSpace::ParamGestureBegin(g)) => back.gestures.push((true, P::from_id(g.param_id().unwrap().get()).unwrap())),
            Some(CoreEventSpace::ParamGestureEnd(g)) => back.gestures.push((false, P::from_id(g.param_id().unwrap().get()).unwrap())),
            other => panic!("the plugin sent an event it does not declare: {other:?}"),
        }
    }
}

/// One audio port as the host describes it: the two channel pointer tables
/// and the channel count.
#[derive(Clone, Copy)]
pub struct PortSpec {
    pub data32: *mut *mut f32,
    pub data64: *mut *mut f64,
    pub channels: u32,
}

/// Builds the host's port structures by hand and runs `f` with them (`f`
/// makes the `process` call). Returns what `f` returned and the output
/// port's constant mask afterwards.
///
/// # Safety
///
/// Every channel pointer a port offers must be valid for `frames` samples,
/// or the test must expect the plugin to refuse the block without touching
/// that channel.
pub unsafe fn with_ports<R>(
    input: Option<PortSpec>,
    output: Option<PortSpec>,
    frames: usize,
    f: impl FnOnce(&InputAudioBuffers, &mut OutputAudioBuffers) -> R,
) -> (R, u64) {
    // A port structure to start from (its type is clap-sys's, which this
    // crate does not name): clack-host builds one for a dummy buffer.
    let mut ports = AudioPorts::with_capacity(1, 1);
    let mut dummy = [0.0f32; 1];
    let template = {
        let mut made =
            ports.with_output_buffers([AudioPortBuffer { latency: 0, channels: AudioPortBufferType::f32_output_only([&mut dummy[..]]) }]);
        made.as_raw_buffers()[0]
    };
    let fill = |spec: PortSpec| {
        let mut port = template;
        port.data32 = spec.data32;
        port.data64 = spec.data64;
        port.channel_count = spec.channels;
        port.latency = 0;
        // A stale mask from the host's side: the plugin has to write its own.
        port.constant_mask = STALE_MASK;
        port
    };
    let in_ports: Vec<_> = input.into_iter().map(fill).collect();
    let mut out_ports: Vec<_> = output.into_iter().map(fill).collect();
    let result = {
        // SAFETY: the structures above are complete; the validity of the
        // channel pointers is the caller's contract.
        let (inputs, mut outputs) = unsafe {
            (
                InputAudioBuffers::from_raw_buffers(&in_ports, frames as u32),
                OutputAudioBuffers::from_raw_buffers(&mut out_ports, frames as u32),
            )
        };
        f(&inputs, &mut outputs)
    };
    (result, out_ports.first().map_or(0, |p| p.constant_mask))
}

/// What the output port's constant mask holds before the plugin is called.
pub const STALE_MASK: u64 = 0b1000;

/// One `process` call with hand-made port structures. Returns the status
/// and the output port's constant mask after the call.
///
/// # Safety
///
/// As [`with_ports`].
pub unsafe fn call_ports(
    proc_: &mut StartedPluginAudioProcessor<TestHost>,
    input: Option<PortSpec>,
    output: Option<PortSpec>,
    frames: usize,
    ev: &EventBuffer,
    out_buf: &mut EventBuffer,
) -> (Result<ProcessStatus, PluginInstanceError>, u64) {
    // SAFETY: the caller's contract is this function's.
    unsafe {
        with_ports(input, output, frames, |inputs, outputs| {
            proc_.process(inputs, outputs, &InputEvents::from_buffer(ev), &mut OutputEvents::from_buffer(out_buf), None, None)
        })
    }
}

/// How the host wires the input buffers to the output buffers of a block.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Wiring {
    /// Different buffers for input and output.
    Separate,
    /// Every channel is processed in its own buffer.
    InPlace,
    /// No input port at all (silence in).
    NoInput,
    /// Stereo: the left input is the right output's buffer and the right
    /// input the left output's.
    Swapped,
    /// Stereo: the left channel in place, the right one in separate buffers.
    HalfShared,
    /// Every channel's output starts this many samples *below* its input in
    /// one buffer (output written now never reaches input still to come).
    OutputBelow(usize),
    /// Every channel's output starts this many samples *above* its input in
    /// one buffer (output written now overwrites input still to come).
    OutputAbove(usize),
}

/// One `process` call of `input`'s length with the given wiring. Returns
/// the output, the status and the constant mask.
pub fn call(
    proc_: &mut StartedPluginAudioProcessor<TestHost>,
    input: &Channels,
    wiring: Wiring,
    ev: &EventBuffer,
    out_buf: &mut EventBuffer,
) -> (Channels, Result<ProcessStatus, PluginInstanceError>, u64) {
    let channels = input.len();
    let frames = input[0].len();
    // Garbage where the plugin has to write.
    let garbage = |n: usize| vec![7.5f32; n];
    let shift = match wiring {
        Wiring::OutputBelow(k) | Wiring::OutputAbove(k) => k,
        _ => 0,
    };
    // Storage: per channel an input-side and an output-side buffer; which
    // pointers the plugin is given depends on the wiring.
    let mut a: Channels = (0..channels)
        .map(|c| {
            let mut buf = garbage(frames + shift);
            let at = if matches!(wiring, Wiring::OutputBelow(_)) { shift } else { 0 };
            buf[at..at + frames].copy_from_slice(&input[c]);
            buf
        })
        .collect();
    let mut b: Channels = (0..channels).map(|_| garbage(frames)).collect();
    let pa: Vec<*mut f32> = a.iter_mut().map(|v| v.as_mut_ptr()).collect();
    let pb: Vec<*mut f32> = b.iter_mut().map(|v| v.as_mut_ptr()).collect();
    // SAFETY: `shift` samples into the `frames + shift` samples of each buffer of `a`.
    let shifted: Vec<*mut f32> = pa.iter().map(|p| unsafe { p.add(shift) }).collect();
    let (mut ins, mut outs): (Vec<*mut f32>, Vec<*mut f32>) = match wiring {
        Wiring::Separate | Wiring::NoInput => (pa.clone(), pb.clone()),
        Wiring::InPlace => (pa.clone(), pa.clone()),
        Wiring::Swapped => {
            assert_eq!(channels, 2);
            (pa.clone(), vec![pa[1], pa[0]])
        }
        Wiring::HalfShared => {
            assert_eq!(channels, 2);
            (pa.clone(), vec![pa[0], pb[1]])
        }
        Wiring::OutputBelow(_) => (shifted.clone(), pa.clone()),
        Wiring::OutputAbove(_) => (pa.clone(), shifted.clone()),
    };
    let input_port = (wiring != Wiring::NoInput).then_some(PortSpec {
        data32: ins.as_mut_ptr(),
        data64: std::ptr::null_mut(),
        channels: channels as u32,
    });
    let output_port = PortSpec { data32: outs.as_mut_ptr(), data64: std::ptr::null_mut(), channels: channels as u32 };
    // SAFETY: every pointer is inside a live buffer of at least `frames` samples.
    let (status, mask) = unsafe { call_ports(proc_, input_port, Some(output_port), frames, ev, out_buf) };
    // SAFETY: the output pointers are still valid for `frames` samples; the plugin is done with them.
    let out: Channels = outs.iter().map(|p| unsafe { std::slice::from_raw_parts(*p, frames) }.to_vec()).collect();
    (out, status, mask)
}

/// Renders `input` through an activated processor, cut into blocks cycling
/// through `blocks`, each event at its sample offset inside its block.
pub fn run(
    proc_: &mut StartedPluginAudioProcessor<TestHost>,
    input: &Channels,
    events: &[Ev],
    blocks: &[usize],
    wiring: Wiring,
) -> (Channels, Returned) {
    let frames = input[0].len();
    let mut out: Channels = input.iter().map(|_| Vec::with_capacity(frames)).collect();
    let mut back = Returned::default();
    let (mut pos, mut b, mut next) = (0usize, 0usize, 0usize);
    while pos < frames {
        let len = blocks[b % blocks.len()].min(frames - pos);
        b += 1;
        let ev_buf = wire(events, &mut next, pos, len);
        let mut out_buf = EventBuffer::new();
        let block: Channels = input.iter().map(|c| c[pos..pos + len].to_vec()).collect();
        let (got, status, mask) = call(proc_, &block, wiring, &ev_buf, &mut out_buf);
        for (all, part) in out.iter_mut().zip(got.iter()) {
            all.extend_from_slice(part);
        }
        back.statuses.push((pos, status.expect("process must succeed")));
        back.masks.push(mask);
        collect(&out_buf, &mut back);
        pos += len;
    }
    (out, back)
}

// ---- The engine as the reference ------------------------------------------

/// The same stream rendered by an engine that already exists (in place, in
/// blocks cycling through `blocks`).
pub fn reference_into(engine: &mut Engine, input: &Channels, events: &[Ev], blocks: &[usize]) -> Channels {
    let frames = input[0].len();
    let mut out = input.clone();
    let (mut pos, mut b, mut next) = (0usize, 0usize, 0usize);
    while pos < frames {
        let len = blocks[b % blocks.len()].min(frames - pos);
        b += 1;
        let mut timed = Vec::new();
        while next < events.len() && events[next].at < pos + len {
            timed.push(TimedEvent { offset: (events[next].at - pos) as u32, id: events[next].id, value: events[next].value });
            next += 1;
        }
        let status = match out.as_mut_slice() {
            [mono] => engine.process(AudioBlock::MonoInPlace(&mut mono[pos..pos + len]), &timed),
            [left, right] => {
                engine.process(AudioBlock::StereoInPlace { left: &mut left[pos..pos + len], right: &mut right[pos..pos + len] }, &timed)
            }
            _ => panic!("one or two channels"),
        };
        assert!(!status.events_rejected && status.block_error.is_none(), "the canonical stream is admitted");
        pos += len;
    }
    out
}

pub fn engine_at(rate: f64, channels: usize, patch: &Patch) -> Engine {
    Engine::prepare(PrepareSpec { sample_rate: rate, channels, max_block: 512 }, patch).expect("prepare")
}

/// The same stream rendered directly by a fresh engine, in blocks of 512
/// frames whatever the host's partition is.
pub fn reference_at(rate: f64, patch: &Patch, input: &Channels, events: &[Ev]) -> Channels {
    reference_into(&mut engine_at(rate, input.len(), patch), input, events, &[512])
}

pub fn reference(patch: &Patch, input: &Channels, events: &[Ev]) -> Channels {
    reference_at(FS, patch, input, events)
}
