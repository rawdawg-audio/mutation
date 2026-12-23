//! Three ways to run Mutation, behind one interface: the production engine
//! in this process, a CLAP binary through `clap_entry`, and a VST3 binary
//! through `GetPluginFactory`. The benchmark, the soak run and the ABI smoke
//! test drive all three with the same canonical events
//! (`mut_core::TimedEvent`, plain values) and the same audio.
//!
//! The two plugin drivers are a minimal host: they load the binary from
//! disk the way a host does and call only documented entry points, in the
//! documented order, on one thread.
#![allow(clippy::unnecessary_cast)] // binding integer types differ per platform

use crate::Res;
use clack_extensions::audio_ports::{AudioPortInfoBuffer, PluginAudioPorts};
use clack_extensions::audio_ports_config::{AudioPortsConfigBuffer, PluginAudioPortsConfig};
use clack_extensions::state::PluginState as ClapState;
use clack_host::events::event_types::ParamValueEvent;
use clack_host::events::io::EventBuffer;
use clack_host::events::Pckn;
use clack_host::prelude::*;
use clack_host::process::StartedPluginAudioProcessor;
use clack_host::utils::ClapId;
use mut_core::engine::{AudioBlock, Engine, Meter, PrepareSpec};
use mut_core::events::TimedEvent;
use mut_core::params::{ParamId, Patch};
use mut_core::rt::TelemetryRing;
use std::ffi::{c_void, CString};
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;
use std::time::Instant;
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;
use vst3::{Class, ComPtr, ComWrapper, Interface};

/// What a driver reports about one processed block.
#[derive(Clone, Copy, Debug)]
pub struct BlockReport {
    /// Wall-clock seconds spent inside the engine's or the plugin's own
    /// process call (the host-side preparation of buffers and event lists
    /// is outside).
    pub seconds: f64,
    /// `true` if the driver said that nothing is left to sound: the
    /// engine's `quiet`, CLAP's `CLAP_PROCESS_SLEEP`, VST3's silence flags
    /// on every output channel.
    pub quiet: bool,
}

/// One running instance of Mutation.
pub trait Driver {
    /// `core`, `CLAP` or `VST3`.
    fn kind(&self) -> &'static str;
    fn channels(&self) -> usize;
    /// Processes one block. `left` and `right` hold the input and receive
    /// the output (`right` is ignored by a mono instance). `events` are
    /// canonical: plain values, offsets below the block length, sorted by
    /// offset.
    fn process(&mut self, left: &mut [f32], right: &mut [f32], events: &[TimedEvent]) -> Res<BlockReport>;
    /// The events as this driver's protocol delivers them to the engine:
    /// what a reference engine must be fed to produce the same audio.
    /// CLAP delivers plain values in the given order; VST3 delivers
    /// normalized values in per-parameter queues, which the adapter merges
    /// by offset and parameter ID.
    fn canonical(&self, events: &[TimedEvent]) -> Vec<TimedEvent>;
    /// Loads a state document; `Err` if the plugin refused it.
    fn load_state(&mut self, bytes: &[u8]) -> Res<()>;
    fn save_state(&mut self) -> Res<Vec<u8>>;
    /// The engine's meter (only the in-process engine can be asked).
    fn meter(&mut self) -> Option<Meter>;
    /// Analysis frames completed so far (in-process engine only).
    fn frames_done(&self) -> Option<u64>;
    /// Bytes of audio-path memory of the engine (in-process engine only).
    fn memory_bytes(&self) -> Option<usize>;
}

/// Where instances come from.
pub enum Source {
    Core,
    Clap(ClapLibrary),
    Vst3(Vst3Library),
}

impl Source {
    pub fn kind(&self) -> &'static str {
        match self {
            Source::Core => "core",
            Source::Clap(_) => "CLAP",
            Source::Vst3(_) => "VST3",
        }
    }

    /// A new, activated instance at `rate` with `channels` channels,
    /// starting from `patch`. With `telemetry`, the in-process engine
    /// publishes display frames as with an open editor (the plugin
    /// binaries only do that while their editor is open, which a headless
    /// run cannot do).
    pub fn open(&self, rate: f64, channels: usize, max_block: usize, patch: &Patch, telemetry: bool) -> Res<Box<dyn Driver>> {
        Ok(match self {
            Source::Core => Box::new(CoreDriver::new(rate, channels, max_block, patch, telemetry)?),
            Source::Clap(lib) => Box::new(lib.open(rate, channels, max_block, Some(patch))?),
            Source::Vst3(lib) => Box::new(lib.open(rate, channels, max_block, Some(patch))?),
        })
    }
}

/// The libraries of a package directory, or of explicit paths.
pub fn clap_path(package: &Path) -> PathBuf {
    package.join(crate::package::CLAP_NAME)
}

pub fn vst3_path(package: &Path) -> PathBuf {
    package.join(crate::package::VST3_NAME)
}

// ---- the engine in this process ----------------------------------------------

pub struct CoreDriver {
    engine: Engine,
    ring: Option<Arc<TelemetryRing>>,
    channels: usize,
    /// Display frames read back from the ring.
    pub telemetry_frames: u64,
}

impl CoreDriver {
    pub fn new(rate: f64, channels: usize, max_block: usize, patch: &Patch, telemetry: bool) -> Res<CoreDriver> {
        let mut engine = Engine::prepare(PrepareSpec { sample_rate: rate, channels, max_block }, patch)?;
        let ring = telemetry.then(|| {
            let ring = Arc::new(TelemetryRing::new(64));
            ring.set_enabled(true);
            ring
        });
        engine.set_telemetry(ring.clone());
        Ok(CoreDriver { engine, ring, channels, telemetry_frames: 0 })
    }
}

impl Driver for CoreDriver {
    fn kind(&self) -> &'static str {
        "core"
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn process(&mut self, left: &mut [f32], right: &mut [f32], events: &[TimedEvent]) -> Res<BlockReport> {
        let block = if self.channels == 2 { AudioBlock::StereoInPlace { left, right } } else { AudioBlock::MonoInPlace(left) };
        let start = Instant::now();
        let status = self.engine.process(block, events);
        let seconds = start.elapsed().as_secs_f64();
        if let Some(e) = status.block_error {
            return Err(format!("the engine refused a block: {e:?}").into());
        }
        if status.events_rejected {
            return Err("the engine rejected an event set".into());
        }
        // The reader side of the telemetry ring, as an open editor would drain it.
        if let Some(ring) = &self.ring {
            while ring.pop().is_some() {
                self.telemetry_frames += 1;
            }
        }
        Ok(BlockReport { seconds, quiet: status.quiet })
    }
    fn canonical(&self, events: &[TimedEvent]) -> Vec<TimedEvent> {
        events.to_vec()
    }
    fn load_state(&mut self, bytes: &[u8]) -> Res<()> {
        let patch = mut_core::state::state_from_bytes(bytes)?;
        self.engine.load_patch(&patch);
        Ok(())
    }
    fn save_state(&mut self) -> Res<Vec<u8>> {
        Ok(mut_core::state::state_to_bytes(self.engine.patch()))
    }
    fn meter(&mut self) -> Option<Meter> {
        Some(self.engine.take_meter())
    }
    fn frames_done(&self) -> Option<u64> {
        Some(self.engine.frames_done())
    }
    fn memory_bytes(&self) -> Option<usize> {
        Some(self.engine.memory_bytes())
    }
}

// ---- CLAP ----------------------------------------------------------------------

pub struct HostShared;
impl<'a> SharedHandler<'a> for HostShared {
    fn request_restart(&self) {}
    fn request_process(&self) {}
    fn request_callback(&self) {}
}
pub struct ToolHost;
impl HostHandlers for ToolHost {
    type Shared<'a> = HostShared;
    type MainThread<'a> = ();
    type AudioProcessor<'a> = ();
}

/// A CLAP binary loaded from disk.
pub struct ClapLibrary {
    pub path: PathBuf,
    pub entry: PluginEntry,
}

impl ClapLibrary {
    pub fn load(path: &Path) -> Res<ClapLibrary> {
        if !path.is_file() {
            return Err(format!("{} is not a file", path.display()).into());
        }
        // SAFETY: loads the plugin binary the user asked for; a file that is
        // not a CLAP plugin fails to load or has no entry point.
        let entry = unsafe { PluginEntry::load(path) }.map_err(|e| format!("{}: {e}", path.display()))?;
        Ok(ClapLibrary { path: path.to_path_buf(), entry })
    }

    /// A new instance, not yet activated.
    pub fn instantiate(&self) -> Res<PluginInstance<ToolHost>> {
        let info = HostInfo::new("mutation-xtask", "mutation", "https://example.invalid", "0")?;
        Ok(PluginInstance::<ToolHost>::new(|_| HostShared, |_| (), &self.entry, &CString::new(mut_core::CLAP_ID)?, &info)?)
    }

    /// A new instance with `channels` channels, loaded with `patch` through
    /// its own state call, activated and processing.
    pub fn open(&self, rate: f64, channels: usize, max_block: usize, patch: Option<&Patch>) -> Res<ClapDriver> {
        let mut plugin = self.instantiate()?;
        select_clap_layout(&mut plugin, channels)?;
        if let Some(patch) = patch {
            clap_load(&mut plugin, &mut_core::state::state_to_bytes(patch))?;
        }
        let cfg = PluginAudioConfiguration { sample_rate: rate, min_frames_count: 1, max_frames_count: max_block.max(1) as u32 };
        let processor = plugin.activate(|_, _| (), cfg)?.start_processing().map_err(|_| "the plugin refused to start processing")?;
        Ok(ClapDriver {
            processor: Some(processor),
            plugin,
            channels,
            inputs: [vec![0.0; max_block], vec![0.0; max_block]],
            in_ports: AudioPorts::with_capacity(2, 1),
            out_ports: AudioPorts::with_capacity(2, 1),
            ev_in: EventBuffer::new(),
            ev_out: EventBuffer::new(),
        })
    }
}

/// The channel counts of the plugin's main input and output as it stands.
pub fn clap_main_ports(plugin: &mut PluginInstance<ToolHost>) -> Res<(u32, u32, u32, u32)> {
    let h = plugin.plugin_handle();
    let audio = h.get_extension::<PluginAudioPorts>().ok_or("no audio-ports extension")?;
    let (inputs, outputs) = (audio.count(&h, true), audio.count(&h, false));
    let mut buf = AudioPortInfoBuffer::new();
    let input = audio.get(&h, 0, true, &mut buf).map(|p| p.channel_count).unwrap_or(0);
    let mut buf = AudioPortInfoBuffer::new();
    let output = audio.get(&h, 0, false, &mut buf).map(|p| p.channel_count).unwrap_or(0);
    Ok((inputs, outputs, input, output))
}

/// Brings a deactivated instance to mono-to-mono or stereo-to-stereo with
/// the audio-ports-config extension. An instance that already has that
/// layout is left alone.
pub fn select_clap_layout(plugin: &mut PluginInstance<ToolHost>, channels: usize) -> Res<()> {
    if clap_main_ports(plugin)? == (1, 1, channels as u32, channels as u32) {
        return Ok(());
    }
    let h = plugin.plugin_handle();
    let configs = h
        .get_extension::<PluginAudioPortsConfig>()
        .ok_or_else(|| format!("the plugin does not have a {channels}-channel layout and no audio-ports-config extension to select one"))?;
    let mut wanted = None;
    for index in 0..configs.count(&h) {
        let mut buf = AudioPortsConfigBuffer::new();
        if let Some(config) = configs.get(&h, index, &mut buf) {
            let count = |p: &Option<clack_extensions::audio_ports_config::MainPortInfo>| p.as_ref().map(|m| m.channel_count);
            if (config.input_port_count, config.output_port_count) == (1, 1)
                && count(&config.main_input) == Some(channels as u32)
                && count(&config.main_output) == Some(channels as u32)
            {
                wanted = Some(config.id);
            }
        }
    }
    let id = wanted.ok_or_else(|| format!("the plugin offers no {channels}-channel in, {channels}-channel out configuration"))?;
    configs.select(&h, id).map_err(|_| format!("the plugin refused its own {channels}-channel configuration"))?;
    if clap_main_ports(plugin)? != (1, 1, channels as u32, channels as u32) {
        return Err(format!("after selecting the {channels}-channel configuration the audio ports do not have that layout").into());
    }
    Ok(())
}

pub fn clap_load(plugin: &mut PluginInstance<ToolHost>, bytes: &[u8]) -> Res<()> {
    let h = plugin.plugin_handle();
    let state = h.get_extension::<ClapState>().ok_or("no state extension")?;
    state.load(&h, &mut std::io::Cursor::new(bytes)).map_err(|_| "the plugin refused the state")?;
    Ok(())
}

pub fn clap_save(plugin: &mut PluginInstance<ToolHost>) -> Res<Vec<u8>> {
    let h = plugin.plugin_handle();
    let state = h.get_extension::<ClapState>().ok_or("no state extension")?;
    let mut bytes = Vec::new();
    state.save(&h, &mut bytes).map_err(|_| "the plugin failed to save its state")?;
    Ok(bytes)
}

pub struct ClapDriver {
    // Stopped and handed back to the instance in `drop`, before the instance goes.
    processor: Option<StartedPluginAudioProcessor<ToolHost>>,
    pub plugin: PluginInstance<ToolHost>,
    channels: usize,
    inputs: [Vec<f32>; 2],
    in_ports: AudioPorts,
    out_ports: AudioPorts,
    ev_in: EventBuffer,
    ev_out: EventBuffer,
}

impl ClapDriver {
    /// The tail the plugin reports through the tail extension, in frames
    /// (`None` if it has no such extension, `u32::MAX` for "infinite").
    pub fn tail(&mut self) -> Option<u32> {
        use clack_extensions::tail::{PluginTail, TailLength};
        let processor = self.processor.as_mut()?;
        let h = processor.plugin_handle();
        let tail = h.get_extension::<PluginTail>()?;
        Some(match tail.get(&h) {
            TailLength::Finite(n) => n,
            TailLength::Infinite => u32::MAX,
        })
    }
}

impl Driver for ClapDriver {
    fn kind(&self) -> &'static str {
        "CLAP"
    }
    fn channels(&self) -> usize {
        self.channels
    }
    fn process(&mut self, left: &mut [f32], right: &mut [f32], events: &[TimedEvent]) -> Res<BlockReport> {
        let len = left.len();
        for input in self.inputs.iter_mut() {
            if input.len() < len {
                input.resize(len, 0.0);
            }
        }
        self.inputs[0][..len].copy_from_slice(left);
        if self.channels == 2 {
            self.inputs[1][..len].copy_from_slice(right);
        }
        self.ev_in.clear();
        self.ev_out.clear();
        for e in events {
            self.ev_in.push(&ParamValueEvent::new(e.offset, ClapId::new(e.id), Pckn::match_all(), e.value));
        }
        let channels = self.channels;
        let in_audio = self.in_ports.with_input_buffers([AudioPortBuffer {
            latency: 0,
            channels: AudioPortBufferType::f32_input_only(
                self.inputs.iter_mut().take(channels).map(|c| InputChannel::variable(&mut c[..len])),
            ),
        }]);
        let outputs: Vec<&mut [f32]> = if channels == 2 { vec![left, &mut right[..len]] } else { vec![left] };
        let mut out_audio =
            self.out_ports.with_output_buffers([AudioPortBuffer { latency: 0, channels: AudioPortBufferType::f32_output_only(outputs) }]);
        let processor = self.processor.as_mut().ok_or("the plugin is not processing")?;
        let input_events = InputEvents::from_buffer(&self.ev_in);
        let mut output_events = OutputEvents::from_buffer(&mut self.ev_out);
        let start = Instant::now();
        let status = processor.process(&in_audio, &mut out_audio, &input_events, &mut output_events, None, None);
        let seconds = start.elapsed().as_secs_f64();
        let status = status.map_err(|e| format!("CLAP process failed: {e}"))?;
        Ok(BlockReport { seconds, quiet: status == ProcessStatus::Sleep })
    }
    fn canonical(&self, events: &[TimedEvent]) -> Vec<TimedEvent> {
        events.to_vec()
    }
    fn load_state(&mut self, bytes: &[u8]) -> Res<()> {
        clap_load(&mut self.plugin, bytes)
    }
    fn save_state(&mut self) -> Res<Vec<u8>> {
        clap_save(&mut self.plugin)
    }
    fn meter(&mut self) -> Option<Meter> {
        None
    }
    fn frames_done(&self) -> Option<u64> {
        None
    }
    fn memory_bytes(&self) -> Option<usize> {
        None
    }
}

impl Drop for ClapDriver {
    fn drop(&mut self) {
        if let Some(processor) = self.processor.take() {
            self.plugin.deactivate(processor.stop_processing());
        }
    }
}

// ---- VST3 ----------------------------------------------------------------------

/// The two class IDs as the bindings store them.
pub fn processor_cid() -> TUID {
    let [a, b, c, d] = mut_core::VST3_PROCESSOR_CID;
    vst3::uid(a, b, c, d)
}

pub fn controller_cid() -> TUID {
    let [a, b, c, d] = mut_core::VST3_CONTROLLER_CID;
    vst3::uid(a, b, c, d)
}

/// Resolves a `.vst3` bundle directory to the binary inside it.
pub fn vst3_binary(path: &Path) -> Res<PathBuf> {
    if path.is_file() {
        return Ok(path.to_path_buf());
    }
    let stem = path.file_stem().and_then(|s| s.to_str()).ok_or("bad bundle name")?;
    let (arch, ext) = if cfg!(windows) { ("x86_64-win", "vst3") } else { ("x86_64-linux", "so") };
    let inner = path.join("Contents").join(arch).join(format!("{stem}.{ext}"));
    if inner.is_file() {
        Ok(inner)
    } else {
        Err(format!("bundle layout is wrong: {} not found", inner.display()).into())
    }
}

/// A loaded VST3 module: the library, initialised, and its factory. The
/// module's exit function runs when the last user lets go of it.
pub struct Vst3Module {
    // Declared before `lib`: the factory is released before the library is unloaded.
    pub factory: ComPtr<IPluginFactory>,
    lib: libloading::Library,
}

impl Drop for Vst3Module {
    fn drop(&mut self) {
        // SAFETY: the module's documented exit function, with its documented
        // signature, called once after every object of the module except the
        // factory is gone (drivers hold an `Rc` of this module).
        unsafe {
            #[cfg(not(windows))]
            if let Ok(exit) = self.lib.get::<unsafe extern "system" fn() -> bool>(b"ModuleExit\0") {
                exit();
            }
            #[cfg(windows)]
            if let Ok(exit) = self.lib.get::<unsafe extern "system" fn() -> bool>(b"ExitDll\0") {
                exit();
            }
        }
    }
}

/// A VST3 binary loaded from disk.
pub struct Vst3Library {
    pub path: PathBuf,
    pub module: Rc<Vst3Module>,
}

impl Vst3Library {
    /// Loads the bundle (or the binary inside it), runs the module's entry
    /// function and takes its factory.
    pub fn load(path: &Path) -> Res<Vst3Library> {
        let binary = vst3_binary(path)?;
        // SAFETY: loads the plugin binary the user asked for and calls its
        // documented entry points with their documented signatures.
        unsafe {
            let lib = libloading::Library::new(&binary).map_err(|e| format!("{}: {e}", binary.display()))?;
            #[cfg(not(windows))]
            {
                let entry: libloading::Symbol<unsafe extern "system" fn(*mut c_void) -> bool> =
                    lib.get(b"ModuleEntry\0").map_err(|_| "ModuleEntry is not exported")?;
                lib.get::<unsafe extern "system" fn() -> bool>(b"ModuleExit\0").map_err(|_| "ModuleExit is not exported")?;
                if !entry(std::ptr::null_mut()) {
                    return Err("ModuleEntry returned false".into());
                }
            }
            #[cfg(windows)]
            {
                let entry: libloading::Symbol<unsafe extern "system" fn() -> bool> =
                    lib.get(b"InitDll\0").map_err(|_| "InitDll is not exported")?;
                lib.get::<unsafe extern "system" fn() -> bool>(b"ExitDll\0").map_err(|_| "ExitDll is not exported")?;
                if !entry() {
                    return Err("InitDll returned false".into());
                }
            }
            let get: libloading::Symbol<unsafe extern "system" fn() -> *mut IPluginFactory> =
                lib.get(b"GetPluginFactory\0").map_err(|_| "GetPluginFactory is not exported")?;
            let factory = ComPtr::from_raw(get()).ok_or("GetPluginFactory returned null")?;
            Ok(Vst3Library { path: binary, module: Rc::new(Vst3Module { factory, lib }) })
        }
    }

    /// A new, initialised processor and controller, not yet active.
    pub fn instantiate(&self) -> Res<Vst3Instance> {
        // SAFETY: documented factory calls with valid pointers to live locals.
        unsafe {
            let factory = &self.module.factory;
            let mut obj: *mut c_void = std::ptr::null_mut();
            let iid = std::ptr::from_ref(&IComponent::IID).cast();
            if factory.createInstance(processor_cid().as_ptr(), iid, &mut obj) != kResultOk {
                return Err("createInstance(processor) failed".into());
            }
            let component = ComPtr::from_raw(obj as *mut IComponent).ok_or("null component")?;
            let processor = component.cast::<IAudioProcessor>().ok_or("the processor class has no IAudioProcessor")?;
            let mut obj: *mut c_void = std::ptr::null_mut();
            let iid = std::ptr::from_ref(&IEditController::IID).cast();
            if factory.createInstance(controller_cid().as_ptr(), iid, &mut obj) != kResultOk {
                return Err("createInstance(controller) failed".into());
            }
            let controller = ComPtr::from_raw(obj as *mut IEditController).ok_or("null controller")?;
            if component.initialize(std::ptr::null_mut()) != kResultOk {
                return Err("the processor refused to initialize".into());
            }
            if controller.initialize(std::ptr::null_mut()) != kResultOk {
                return Err("the controller refused to initialize".into());
            }
            Ok(Vst3Instance { component, processor, controller, active: false, channels: 2, _module: self.module.clone() })
        }
    }

    /// A new instance with `channels` channels, loaded with `patch` through
    /// its own state call, set up, active and processing.
    pub fn open(&self, rate: f64, channels: usize, max_block: usize, patch: Option<&Patch>) -> Res<Vst3Driver> {
        let mut instance = self.instantiate()?;
        instance.arrange(channels)?;
        if let Some(patch) = patch {
            instance.set_state(&mut_core::state::state_to_bytes(patch))?;
        }
        instance.activate(rate, max_block)?;
        Ok(Vst3Driver { instance, inputs: [vec![0.0; max_block], vec![0.0; max_block]] })
    }
}

/// One processor with its controller.
pub struct Vst3Instance {
    pub component: ComPtr<IComponent>,
    pub processor: ComPtr<IAudioProcessor>,
    pub controller: ComPtr<IEditController>,
    active: bool,
    channels: usize,
    // Last: the module outlives the objects made from it.
    _module: Rc<Vst3Module>,
}

fn arrangement(channels: usize) -> SpeakerArrangement {
    if channels == 2 {
        SpeakerArr::kStereo
    } else {
        SpeakerArr::kMono
    }
}

impl Vst3Instance {
    /// `true` if the processor accepts `inputs` channels in and `outputs` out.
    pub fn accepts(&self, inputs: usize, outputs: usize) -> bool {
        let (mut i, mut o) = (arrangement(inputs), arrangement(outputs));
        // SAFETY: valid pointers to live locals, one bus each way.
        let r = unsafe { self.processor.setBusArrangements(&mut i, 1, &mut o, 1) };
        r == kResultTrue
    }

    /// Selects mono-to-mono or stereo-to-stereo (while inactive).
    pub fn arrange(&mut self, channels: usize) -> Res<()> {
        if self.active {
            return Err("the arrangement is chosen while the processor is inactive".into());
        }
        if !self.accepts(channels, channels) {
            return Err(format!("the processor refused {channels} channel(s) in, {channels} out").into());
        }
        self.channels = channels;
        Ok(())
    }

    pub fn activate(&mut self, rate: f64, max_block: usize) -> Res<()> {
        let mut setup = ProcessSetup {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            maxSamplesPerBlock: max_block.max(1) as i32,
            sampleRate: rate,
        };
        // SAFETY: the documented call order with a valid setup.
        unsafe {
            let (audio, input, output) = (MediaTypes_::kAudio as i32, BusDirections_::kInput as i32, BusDirections_::kOutput as i32);
            // A host activates the buses it uses; the results are not relied upon.
            self.component.activateBus(audio, input, 0, 1);
            self.component.activateBus(audio, output, 0, 1);
            if self.processor.setupProcessing(&mut setup) != kResultOk {
                return Err(format!("setupProcessing refused {rate} Hz, 32-bit, blocks of {max_block}").into());
            }
            if self.component.setActive(1) != kResultOk {
                return Err("setActive(true) failed".into());
            }
            let started = self.processor.setProcessing(1);
            if started != kResultOk && started != kNotImplemented {
                self.component.setActive(0);
                return Err("setProcessing(true) failed".into());
            }
        }
        self.active = true;
        Ok(())
    }

    pub fn deactivate(&mut self) {
        if self.active {
            // SAFETY: the documented call order.
            unsafe {
                self.processor.setProcessing(0);
                self.component.setActive(0);
            }
            self.active = false;
        }
    }

    /// `setState` on the processor, then `setComponentState` on the
    /// controller, as a host does when it restores a session.
    pub fn set_state(&self, bytes: &[u8]) -> Res<()> {
        let stream = ComWrapper::new(MemStream { data: std::cell::RefCell::new(bytes.to_vec()), pos: std::cell::Cell::new(0) });
        let ptr = stream.to_com_ptr::<IBStream>().ok_or("host stream")?;
        // SAFETY: a valid stream for the duration of the calls.
        unsafe {
            if self.component.setState(ptr.as_ptr()) != kResultOk {
                return Err("the processor refused the state".into());
            }
            stream.pos.set(0);
            // A controller may answer kNotImplemented; a refusal of a state the processor took would be a defect.
            let r = self.controller.setComponentState(ptr.as_ptr());
            if r != kResultOk && r != kNotImplemented {
                return Err("the controller refused the component state the processor accepted".into());
            }
        }
        Ok(())
    }

    pub fn get_state(&self) -> Res<Vec<u8>> {
        let stream = ComWrapper::new(MemStream { data: std::cell::RefCell::new(Vec::new()), pos: std::cell::Cell::new(0) });
        let ptr = stream.to_com_ptr::<IBStream>().ok_or("host stream")?;
        // SAFETY: a valid stream for the duration of the call.
        if unsafe { self.component.getState(ptr.as_ptr()) } != kResultOk {
            return Err("getState failed".into());
        }
        let bytes = stream.data.borrow().clone();
        Ok(bytes)
    }
}

impl Drop for Vst3Instance {
    fn drop(&mut self) {
        self.deactivate();
        // SAFETY: both objects were initialised in `instantiate`.
        unsafe {
            self.controller.terminate();
            self.component.terminate();
        }
    }
}

struct MemStream {
    data: std::cell::RefCell<Vec<u8>>,
    pos: std::cell::Cell<usize>,
}

impl Class for MemStream {
    type Interfaces = (IBStream,);
}

#[allow(non_snake_case)]
impl IBStreamTrait for MemStream {
    unsafe fn read(&self, buffer: *mut c_void, numBytes: int32, numBytesRead: *mut int32) -> tresult {
        let data = self.data.borrow();
        let pos = self.pos.get().min(data.len());
        let n = (numBytes.max(0) as usize).min(data.len() - pos);
        if n > 0 {
            // SAFETY: the plugin passes a buffer of at least `numBytes` bytes.
            unsafe { std::ptr::copy_nonoverlapping(data[pos..].as_ptr(), buffer as *mut u8, n) };
        }
        self.pos.set(pos + n);
        if !numBytesRead.is_null() {
            // SAFETY: checked for null.
            unsafe { *numBytesRead = n as int32 };
        }
        kResultOk
    }
    unsafe fn write(&self, buffer: *mut c_void, numBytes: int32, numBytesWritten: *mut int32) -> tresult {
        let n = numBytes.max(0) as usize;
        if n > 0 {
            // SAFETY: the plugin passes a buffer of `numBytes` readable bytes.
            self.data.borrow_mut().extend_from_slice(unsafe { std::slice::from_raw_parts(buffer as *const u8, n) });
        }
        if !numBytesWritten.is_null() {
            // SAFETY: checked for null.
            unsafe { *numBytesWritten = n as int32 };
        }
        kResultOk
    }
    unsafe fn seek(&self, pos: int64, mode: int32, result: *mut int64) -> tresult {
        let len = self.data.borrow().len() as i64;
        let target = match mode {
            0 => pos,
            1 => self.pos.get() as i64 + pos,
            2 => len + pos,
            _ => return kInvalidArgument,
        };
        if target < 0 || target > len {
            return kResultFalse;
        }
        self.pos.set(target as usize);
        if !result.is_null() {
            // SAFETY: checked for null.
            unsafe { *result = target };
        }
        kResultOk
    }
    unsafe fn tell(&self, pos: *mut int64) -> tresult {
        if pos.is_null() {
            return kInvalidArgument;
        }
        // SAFETY: checked for null.
        unsafe { *pos = self.pos.get() as int64 };
        kResultOk
    }
}

struct Queue {
    id: u32,
    points: Vec<(i32, f64)>,
}

impl Class for Queue {
    type Interfaces = (IParamValueQueue,);
}

#[allow(non_snake_case)]
impl IParamValueQueueTrait for Queue {
    unsafe fn getParameterId(&self) -> ParamID {
        self.id
    }
    unsafe fn getPointCount(&self) -> int32 {
        self.points.len() as int32
    }
    unsafe fn getPoint(&self, index: int32, sampleOffset: *mut int32, value: *mut ParamValue) -> tresult {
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
}

impl Class for Changes {
    type Interfaces = (IParameterChanges,);
}

#[allow(non_snake_case)]
impl IParameterChangesTrait for Changes {
    unsafe fn getParameterCount(&self) -> int32 {
        self.queues.len() as int32
    }
    unsafe fn getParameterData(&self, index: int32) -> *mut IParamValueQueue {
        usize::try_from(index).ok().and_then(|i| self.queues.get(i)).map(|q| q.as_ptr()).unwrap_or(std::ptr::null_mut())
    }
    unsafe fn addParameterData(&self, _id: *const ParamID, _index: *mut int32) -> *mut IParamValueQueue {
        std::ptr::null_mut()
    }
}

/// The value a VST3 adapter derives from the normalized form of `plain`.
pub fn through_normalized(id: u32, plain: f64) -> f64 {
    match ParamId::from_id(id) {
        Some(p) => p.desc().to_plain(p.desc().to_normalized(plain)),
        None => plain,
    }
}

pub struct Vst3Driver {
    pub instance: Vst3Instance,
    inputs: [Vec<f32>; 2],
}

impl Driver for Vst3Driver {
    fn kind(&self) -> &'static str {
        "VST3"
    }
    fn channels(&self) -> usize {
        self.instance.channels
    }
    fn process(&mut self, left: &mut [f32], right: &mut [f32], events: &[TimedEvent]) -> Res<BlockReport> {
        let len = left.len();
        let channels = self.instance.channels;
        for input in self.inputs.iter_mut() {
            if input.len() < len {
                input.resize(len, 0.0);
            }
        }
        self.inputs[0][..len].copy_from_slice(left);
        if channels == 2 {
            self.inputs[1][..len].copy_from_slice(right);
        }
        // One queue per parameter, in order of first appearance, points in the order given.
        let mut ids: Vec<u32> = Vec::new();
        for e in events {
            if !ids.contains(&e.id) {
                ids.push(e.id);
            }
        }
        let queues: Vec<ComPtr<IParamValueQueue>> = ids
            .iter()
            .filter_map(|id| {
                let points = events
                    .iter()
                    .filter(|e| e.id == *id)
                    .map(|e| (e.offset as i32, ParamId::from_id(*id).map_or(e.value, |p| p.desc().to_normalized(e.value))))
                    .collect();
                ComWrapper::new(Queue { id: *id, points }).to_com_ptr::<IParamValueQueue>()
            })
            .collect();
        let changes = ComWrapper::new(Changes { queues }).to_com_ptr::<IParameterChanges>().ok_or("host object")?;
        let mut in_ptrs = [self.inputs[0].as_mut_ptr(), self.inputs[1].as_mut_ptr()];
        let mut out_ptrs = [left.as_mut_ptr(), right.as_mut_ptr()];
        let mut ib = AudioBusBuffers {
            numChannels: channels as i32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 { channelBuffers32: in_ptrs.as_mut_ptr() },
        };
        let mut ob = AudioBusBuffers {
            numChannels: channels as i32,
            silenceFlags: 0,
            __field0: AudioBusBuffers__type0 { channelBuffers32: out_ptrs.as_mut_ptr() },
        };
        let mut data = ProcessData {
            processMode: ProcessModes_::kRealtime as i32,
            symbolicSampleSize: SymbolicSampleSizes_::kSample32 as i32,
            numSamples: len as i32,
            numInputs: 1,
            numOutputs: 1,
            inputs: &mut ib,
            outputs: &mut ob,
            inputParameterChanges: changes.as_ptr(),
            outputParameterChanges: std::ptr::null_mut(),
            inputEvents: std::ptr::null_mut(),
            outputEvents: std::ptr::null_mut(),
            processContext: std::ptr::null_mut(),
        };
        if channels == 2 && right.len() < len {
            return Err("the right channel is shorter than the left".into());
        }
        let start = Instant::now();
        // SAFETY: an active, processing instance; every pointer in `data`
        // refers to a live local or to buffers of at least `len` frames for
        // each of the `channels` channels announced.
        let result = unsafe { self.instance.processor.process(&mut data) };
        let seconds = start.elapsed().as_secs_f64();
        if result != kResultOk {
            return Err(format!("VST3 process returned {result}").into());
        }
        let all = (1u64 << channels) - 1;
        Ok(BlockReport { seconds, quiet: ob.silenceFlags & all == all })
    }
    fn canonical(&self, events: &[TimedEvent]) -> Vec<TimedEvent> {
        let mut out: Vec<TimedEvent> =
            events.iter().map(|e| TimedEvent { offset: e.offset, id: e.id, value: through_normalized(e.id, e.value) }).collect();
        // Stable: two points of one parameter at one offset keep their order (the later one wins).
        out.sort_by_key(|e| (e.offset, e.id));
        out
    }
    fn load_state(&mut self, bytes: &[u8]) -> Res<()> {
        self.instance.set_state(bytes)
    }
    fn save_state(&mut self) -> Res<Vec<u8>> {
        self.instance.get_state()
    }
    fn meter(&mut self) -> Option<Meter> {
        None
    }
    fn frames_done(&self) -> Option<u64> {
        None
    }
    fn memory_bytes(&self) -> Option<usize> {
        None
    }
}
