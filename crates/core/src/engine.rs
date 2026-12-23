//! The streaming engine: one fixed STFT timeline, the operator chain in its
//! one fixed order, and the aligned dry/wet/bypass output (TDD sections 3-6).
//!
//! # Timeline
//!
//! With `N = 2048` and `H = 512`, analysis frame `j` covers input samples
//! `(j + 1) H - N .. (j + 1) H` (zero before the stream starts) and is
//! computed right after its last sample arrives. Its reconstruction is added
//! to the output starting `N` samples after the frame's first sample, so an
//! unmodified spectrum reproduces the input delayed by exactly `N` frames.
//! The dry signal goes through an `N`-sample delay; the same ring is the
//! analysis history.
//!
//! # What is sample-accurate
//!
//! Events take effect at their sample offset. Every continuous parameter is
//! smoothed per sample. Mix, Wet Gain, Bypass and the pattern clock act on
//! every sample; the spectral controls are read from their smoothers when a
//! frame completes, so a spectral change is heard through the frames that
//! follow it (one hop of granularity plus the window). Output never depends
//! on how the host cuts the stream into blocks.
//!
//! # Real time
//!
//! Everything is allocated in [`Engine::prepare`]. `process`, `flush`,
//! `reset`, `load_patch` and `take_meter` do not allocate, free, lock,
//! block, format or panic; work per call is bounded by
//! `O(samples + frames_completed * N log N + events)`.

use crate::events::{validate, TimedEvent};
use crate::params::{ParamId, Patch, Transition, PARAM_COUNT};
use crate::rt::TelemetryRing;
use crate::spectral::diffusion;
use crate::spectral::erosion::Pattern;
use crate::spectral::feedback::{self, SILENT_FRAMES_TO_CLEAR};
use crate::spectral::replicate::{RemapControls, Remapper};
use crate::spectral::stft::Stft;
use crate::spectral::telemetry::{BandMap, TelemetryFrame};
use crate::spectral::transient::{self, Detector};
use crate::spectral::warp::{pivot_limit_hz, ModeFade, WarpMode};
use crate::spectral::{half_spectrum_norm, Complex64, BINS, FFT_SIZE, HOP, ZERO};
use std::sync::Arc;

/// Lowest supported sample rate in hertz.
pub const MIN_SAMPLE_RATE: f64 = 32_000.0;
/// Highest supported sample rate in hertz.
pub const MAX_SAMPLE_RATE: f64 = 192_000.0;
/// Largest block size a host may announce. The engine's memory does not
/// depend on the block size; this only refuses absurd requests.
pub const MAX_BLOCK: usize = 1 << 20;
/// Finite input samples are clamped to `[-INPUT_LIMIT, INPUT_LIMIT]`.
pub const INPUT_LIMIT: f32 = 8.0;
/// The wet signal is linear up to this magnitude.
pub const WET_KNEE: f64 = 0.85;
/// The wet signal never exceeds this magnitude.
pub const WET_CEILING: f64 = 0.99;
/// Bypass ramp length in seconds.
pub const BYPASS_RAMP_SECONDS: f64 = 0.005;
/// Seed-glide time constant in seconds.
pub const SEED_GLIDE_SECONDS: f64 = 0.03;

const RING_MASK: usize = FFT_SIZE - 1;
const _: () = assert!(FFT_SIZE.is_power_of_two() && FFT_SIZE == 4 * HOP);

/// What an engine is prepared for.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PrepareSpec {
    pub sample_rate: f64,
    /// 1 (mono to mono) or 2 (stereo to stereo).
    pub channels: usize,
    /// Largest block the host announced (not a limit on `process`).
    pub max_block: usize,
}

/// Why an engine could not be prepared.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrepareError {
    /// Sample rate is not finite or outside 32 kHz to 192 kHz.
    SampleRate,
    /// Channel count is neither 1 nor 2.
    Channels,
    /// Announced block size is zero or absurd.
    BlockSize,
    /// The FFT could not be planned.
    Fft,
}

impl std::fmt::Display for PrepareError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            PrepareError::SampleRate => write!(f, "sample rate must be between {MIN_SAMPLE_RATE} and {MAX_SAMPLE_RATE} Hz"),
            PrepareError::Channels => write!(f, "only mono-to-mono and stereo-to-stereo are supported"),
            PrepareError::BlockSize => write!(f, "block size must be between 1 and {MAX_BLOCK} frames"),
            PrepareError::Fft => write!(f, "the FFT could not be planned"),
        }
    }
}

impl std::error::Error for PrepareError {}

/// The audio of one process call. Input and output are separate
/// (non-overlapping) slices or one buffer processed in place.
#[derive(Debug)]
pub enum AudioBlock<'a> {
    MonoInPlace(&'a mut [f32]),
    Mono { input: &'a [f32], output: &'a mut [f32] },
    StereoInPlace { left: &'a mut [f32], right: &'a mut [f32] },
    Stereo { in_left: &'a [f32], in_right: &'a [f32], out_left: &'a mut [f32], out_right: &'a mut [f32] },
}

/// Why a block was not processed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BlockError {
    /// The block's channel count is not what the engine was prepared for.
    Layout,
    /// The block's slices have different lengths.
    Length,
}

/// Result of a process or flush call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub struct ProcessStatus {
    /// The event set was malformed or over budget and was ignored as a
    /// whole; audio was processed with the previous patch.
    pub events_rejected: bool,
    /// The block could not be processed; every writable output sample was
    /// set to zero and no engine state changed.
    pub block_error: Option<BlockError>,
    /// Nothing is left to sound: input history, overlap, feedback memory
    /// and the dry delay are all exactly zero. Until new input or a
    /// non-zero sample arrives the output stays exactly zero.
    pub quiet: bool,
}

/// Measurements of the audio path. Peaks cover the time since the previous
/// [`Engine::take_meter`]; counters run since prepare or reset.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Meter {
    /// Peak of the sanitized input per channel.
    pub input_peak: [f32; 2],
    /// Peak of the mixed output per channel.
    pub output_peak: [f32; 2],
    /// Peak of the wet signal after Wet Gain, before the ceiling.
    pub wet_pre_peak: f32,
    /// Peak of the wet signal after the ceiling.
    pub wet_post_peak: f32,
    /// Largest transient blend (Protect times detector envelope) in a frame.
    pub transient: f32,
    /// Half-spectrum norm of the feedback memory after the latest frame.
    pub feedback_norm: f32,
    /// Wet samples the ceiling changed.
    pub protected_samples: u64,
    /// Input samples that were NaN, infinite or outside the input limit.
    pub invalid_samples: u64,
    /// Frames zeroed because the transform produced a non-finite value.
    pub dsp_faults: u32,
    /// Event sets rejected as a whole.
    pub rejected_event_sets: u32,
    /// Well-formed events for parameters this build does not have.
    pub ignored_events: u32,
    /// Conservative number of frames that may still sound if the input
    /// stays silent from now on.
    pub tail_frames_left: u32,
    /// See [`ProcessStatus::quiet`].
    pub quiet: bool,
}

impl Default for Meter {
    fn default() -> Self {
        Meter {
            input_peak: [0.0; 2],
            output_peak: [0.0; 2],
            wet_pre_peak: 0.0,
            wet_post_peak: 0.0,
            transient: 0.0,
            feedback_norm: 0.0,
            protected_samples: 0,
            invalid_samples: 0,
            dsp_faults: 0,
            rejected_event_sets: 0,
            ignored_events: 0,
            tail_frames_left: 0,
            quiet: true,
        }
    }
}

/// The wet safety ceiling: linear up to [`WET_KNEE`], then
/// `sign * (0.85 + 0.14 * (1 - exp(-(|a| - 0.85) / 0.14)))`, never above
/// [`WET_CEILING`]. Non-finite input gives zero.
#[inline]
pub fn wet_ceiling(a: f64) -> f64 {
    let m = a.abs();
    if m <= WET_KNEE {
        return a;
    }
    if !m.is_finite() {
        return if a.is_nan() { 0.0 } else { WET_CEILING.copysign(a) };
    }
    let span = WET_CEILING - WET_KNEE;
    let shaped = WET_KNEE + span * (1.0 - (-(m - WET_KNEE) / span).exp());
    shaped.min(WET_CEILING).copysign(a)
}

/// Replaces NaN and infinities by zero and clamps to the input limit.
/// Returns the admitted sample and whether it was changed.
#[inline]
pub fn sanitize_input(x: f32) -> (f32, bool) {
    if x.is_finite() {
        if x > INPUT_LIMIT {
            (INPUT_LIMIT, true)
        } else if x < -INPUT_LIMIT {
            (-INPUT_LIMIT, true)
        } else {
            (x, false)
        }
    } else {
        (0.0, true)
    }
}

/// Converts a plain value into the domain its smoother runs in.
#[inline]
fn to_domain(id: ParamId, plain: f64) -> f64 {
    match id.desc().transition {
        Transition::SmoothLog(_) => plain.ln(),
        Transition::SmoothGain(_) => 10f64.powf(plain / 20.0),
        _ => plain,
    }
}

/// Per-sample smoothers of all parameters, in each parameter's own domain.
#[derive(Clone, Debug)]
struct Smoothers {
    current: [f64; PARAM_COUNT],
    target: [f64; PARAM_COUNT],
    /// One-pole coefficient `1 - exp(-1 / (tau fs))`; unused for Bypass and
    /// for frame-rate parameters.
    coeff: [f64; PARAM_COUNT],
    /// Snap distance: `1e-8 * max(1, range)` in the smoothing domain.
    snap: [f64; PARAM_COUNT],
    /// Bit `i` set while parameter `i` is still moving.
    moving: u32,
    /// Bypass ramp position in samples, `0..=ramp_len`; the bypass value is
    /// `ramp_pos / ramp_len`, so both ends are exact.
    ramp_pos: u32,
    ramp_len: u32,
}

impl Smoothers {
    fn new(sample_rate: f64, patch: &Patch) -> Smoothers {
        let mut s = Smoothers {
            current: [0.0; PARAM_COUNT],
            target: [0.0; PARAM_COUNT],
            coeff: [0.0; PARAM_COUNT],
            snap: [0.0; PARAM_COUNT],
            moving: 0,
            ramp_pos: 0,
            ramp_len: (BYPASS_RAMP_SECONDS * sample_rate).round().max(1.0) as u32,
        };
        for id in ParamId::ALL {
            let d = id.desc();
            let i = id.index();
            let range = (to_domain(id, d.max) - to_domain(id, d.min)).abs();
            s.snap[i] = 1e-8 * range.max(1.0);
            s.coeff[i] = match d.transition {
                Transition::Smooth(ms) | Transition::SmoothLog(ms) | Transition::SmoothGain(ms) => {
                    1.0 - (-1.0 / (ms * 1e-3 * sample_rate)).exp()
                }
                Transition::Ramp(_) | Transition::Frame => 1.0,
            };
        }
        s.jump(patch);
        s
    }

    /// Puts every smoother on its target (prepare, reset).
    fn jump(&mut self, patch: &Patch) {
        for id in ParamId::ALL {
            let v = to_domain(id, patch.get(id));
            self.current[id.index()] = v;
            self.target[id.index()] = v;
        }
        self.ramp_pos = if patch.get(ParamId::Bypass) >= 0.5 { self.ramp_len } else { 0 };
        self.moving = 0;
    }

    #[inline]
    fn set_target(&mut self, id: ParamId, plain: f64) {
        let i = id.index();
        let v = to_domain(id, plain);
        self.target[i] = v;
        if matches!(id.desc().transition, Transition::Frame) {
            self.current[i] = v;
        } else if self.current[i] != v {
            self.moving |= 1 << i;
        }
    }

    /// Advances every moving smoother by one sample.
    #[inline]
    fn step(&mut self) {
        let mut bits = self.moving;
        while bits != 0 {
            let i = bits.trailing_zeros() as usize;
            bits &= bits - 1;
            let target = self.target[i];
            let mut v = self.current[i];
            if i == ParamId::Bypass.index() {
                if target >= 0.5 {
                    self.ramp_pos = (self.ramp_pos + 1).min(self.ramp_len);
                } else {
                    self.ramp_pos = self.ramp_pos.saturating_sub(1);
                }
                v = self.ramp_pos as f64 / self.ramp_len as f64;
            } else {
                v += (target - v) * self.coeff[i];
                if (target - v).abs() <= self.snap[i] {
                    v = target;
                }
            }
            self.current[i] = v;
            if v == target {
                self.moving &= !(1 << i);
            }
        }
    }

    #[inline]
    fn get(&self, id: ParamId) -> f64 {
        self.current[id.index()]
    }
}

/// The spectral controls of one frame, read from the smoothers when the
/// frame completes.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct FrameControls {
    pub mode_request: WarpMode,
    pub warp_mix: f64,
    pub shape: f64,
    pub pivot_hz: f64,
    pub replication: f64,
    pub interval_st: f64,
    pub diffusion: f64,
    pub radius: f64,
    pub erosion: f64,
    pub density: f64,
    pub phase: f64,
    pub seed: u32,
    pub feedback: f64,
    pub drift: f64,
    pub protect: f64,
}

/// The engine. Owned and mutated by the audio thread only.
pub struct Engine {
    spec: PrepareSpec,
    channels: usize,
    sample_rate: f64,
    patch: Patch,
    smooth: Smoothers,

    // Timeline.
    pos: usize,
    hop_fill: usize,
    frame_index: u64,
    sample_clock: u64,
    tau: f64,
    tau_step: f64,

    // Per-channel streaming state.
    ring: [Box<[f32]>; 2],
    ola: [Box<[f64]>; 2],
    nonzero: [u32; 2],

    // Analysis.
    stft: Stft,
    c: [Box<[Complex64]>; 2],
    c_prev: [Box<[Complex64]>; 2],
    mag: [Box<[f64]>; 2],
    mag_prev: [Box<[f64]>; 2],

    // Operators.
    remap: [Remapper; 2],
    mode_fade: ModeFade,
    pattern: Pattern,
    gains: Box<[f64]>,
    rotors: Box<[Complex64]>,
    memory: [Box<[Complex64]>; 2],
    memory_live: bool,
    detector: Detector,
    detector_decay: f64,
    glide_decay: f64,
    work_a: Box<[Complex64]>,
    work_b: Box<[Complex64]>,
    z: [Box<[Complex64]>; 2],
    last_controls: FrameControls,
    last_protect: f64,

    // Silence bookkeeping.
    silent_frames: u32,
    zero_frames: u32,
    samples_since_input: u64,

    // Per-segment scratch.
    seg_mix: Box<[f64]>,
    seg_gain: Box<[f64]>,

    // Measurement.
    meter: Meter,
    band_map: BandMap,
    telemetry: Option<Arc<TelemetryRing>>,
    #[cfg(test)]
    inject_fault: bool,
}

impl std::fmt::Debug for Engine {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Engine")
            .field("spec", &self.spec)
            .field("frame_index", &self.frame_index)
            .field("sample_clock", &self.sample_clock)
            .finish()
    }
}

fn spectrum() -> Box<[Complex64]> {
    vec![ZERO; BINS].into_boxed_slice()
}

impl Engine {
    /// Builds an engine. Allocates everything it will ever need; call it off
    /// the audio thread.
    pub fn prepare(spec: PrepareSpec, patch: &Patch) -> Result<Engine, PrepareError> {
        if !spec.sample_rate.is_finite() || spec.sample_rate < MIN_SAMPLE_RATE || spec.sample_rate > MAX_SAMPLE_RATE {
            return Err(PrepareError::SampleRate);
        }
        if spec.channels != 1 && spec.channels != 2 {
            return Err(PrepareError::Channels);
        }
        if spec.max_block == 0 || spec.max_block > MAX_BLOCK {
            return Err(PrepareError::BlockSize);
        }
        let fs = spec.sample_rate;
        let mut canonical = Patch::default();
        for id in ParamId::ALL {
            canonical.set(id, patch.get(id));
        }
        let stft = Stft::new(FFT_SIZE).map_err(|_| PrepareError::Fft)?;
        let seed = canonical.get(ParamId::Seed) as u32;
        let mode = WarpMode::from_plain(canonical.get(ParamId::WarpMode));
        let mags = || vec![0.0f64; BINS].into_boxed_slice();
        let mut engine = Engine {
            spec,
            channels: spec.channels,
            sample_rate: fs,
            patch: canonical,
            smooth: Smoothers::new(fs, &canonical),
            pos: 0,
            hop_fill: 0,
            frame_index: 0,
            sample_clock: 0,
            tau: 0.0,
            tau_step: 0.0,
            ring: std::array::from_fn(|_| vec![0.0f32; FFT_SIZE].into_boxed_slice()),
            ola: std::array::from_fn(|_| vec![0.0f64; FFT_SIZE].into_boxed_slice()),
            nonzero: [0; 2],
            stft,
            c: std::array::from_fn(|_| spectrum()),
            c_prev: std::array::from_fn(|_| spectrum()),
            mag: std::array::from_fn(|_| mags()),
            mag_prev: std::array::from_fn(|_| mags()),
            remap: std::array::from_fn(|_| Remapper::new(BINS)),
            mode_fade: ModeFade::new(mode),
            pattern: Pattern::new(BINS, seed),
            gains: vec![1.0f64; BINS].into_boxed_slice(),
            rotors: vec![Complex64 { re: 1.0, im: 0.0 }; BINS].into_boxed_slice(),
            memory: std::array::from_fn(|_| spectrum()),
            memory_live: false,
            detector: Detector::default(),
            detector_decay: transient::decay_per_hop(HOP, fs),
            glide_decay: (-(HOP as f64) / (SEED_GLIDE_SECONDS * fs)).exp(),
            work_a: spectrum(),
            work_b: spectrum(),
            z: std::array::from_fn(|_| spectrum()),
            last_controls: FrameControls {
                mode_request: mode,
                warp_mix: 0.0,
                shape: 0.0,
                pivot_hz: 1000.0,
                replication: 0.0,
                interval_st: 12.0,
                diffusion: 0.0,
                radius: 4.0,
                erosion: 0.0,
                density: 0.5,
                phase: 0.0,
                seed,
                feedback: 0.0,
                drift: 0.0,
                protect: 0.0,
            },
            last_protect: 0.0,
            silent_frames: 0,
            zero_frames: u32::MAX,
            samples_since_input: u64::MAX,
            seg_mix: vec![0.0f64; HOP].into_boxed_slice(),
            seg_gain: vec![0.0f64; HOP].into_boxed_slice(),
            meter: Meter::default(),
            band_map: BandMap::new(fs, FFT_SIZE),
            telemetry: None,
            #[cfg(test)]
            inject_fault: false,
        };
        engine.last_controls = engine.frame_controls();
        engine.update_tau_step();
        Ok(engine)
    }

    /// What the engine was prepared for.
    pub fn spec(&self) -> PrepareSpec {
        self.spec
    }

    /// The patch the engine is moving towards (what a state save holds).
    pub fn patch(&self) -> &Patch {
        &self.patch
    }

    /// Reported latency in host frames: `N`.
    pub const fn latency_frames(&self) -> u32 {
        FFT_SIZE as u32
    }

    /// Conservative finite tail in host frames for every patch.
    pub const fn tail_frames(&self) -> u32 {
        crate::TAIL_FRAMES
    }

    /// Bytes of audio-path memory held by this engine (FFT plans excluded).
    pub fn memory_bytes(&self) -> usize {
        let per_channel = FFT_SIZE * 4 + FFT_SIZE * 8 + 4 * BINS * 16 + 2 * BINS * 8 + self.remap[0].buffer_bytes();
        2 * per_channel + self.stft.buffer_bytes() + BINS * 8 + 3 * BINS * 16 + 2 * HOP * 8 + std::mem::size_of::<Engine>()
    }

    /// Number of analysis frames completed since prepare or reset.
    pub fn frames_done(&self) -> u64 {
        self.frame_index
    }

    /// Number of samples processed since prepare or reset.
    pub fn position(&self) -> u64 {
        self.sample_clock
    }

    /// The pattern clock in `[0, 1)`.
    pub fn pattern_clock(&self) -> f64 {
        self.tau
    }

    /// The controls the most recent frame used.
    pub fn last_frame_controls(&self) -> &FrameControls {
        &self.last_controls
    }

    /// The transient blend the most recent frame used.
    pub fn last_protect(&self) -> f64 {
        self.last_protect
    }

    /// The input spectrum of the most recent frame (centered, normalized).
    pub fn input_spectrum(&self, channel: usize) -> &[Complex64] {
        &self.c[channel]
    }

    /// The final wet spectrum of the most recent frame, before overlap-add.
    pub fn output_spectrum(&self, channel: usize) -> &[Complex64] {
        &self.z[channel]
    }

    /// The feedback memory after the most recent frame.
    pub fn feedback_memory(&self, channel: usize) -> &[Complex64] {
        &self.memory[channel]
    }

    /// The pattern (erosion mask and phase pattern) state.
    pub fn pattern(&self) -> &Pattern {
        &self.pattern
    }

    /// Current smoothed value of a parameter in its plain domain.
    pub fn smoothed(&self, id: ParamId) -> f64 {
        self.plain_now(id)
    }

    /// `true` while any parameter is still moving to its target.
    pub fn is_smoothing(&self) -> bool {
        self.smooth.moving != 0
    }

    /// Attaches or detaches the telemetry ring. Frames are published only
    /// while the ring is enabled (an editor is open). Call it off the audio
    /// thread, or hand the previous ring back to a non-real-time thread: the
    /// returned `Arc` must not be dropped on the audio thread if it could be
    /// the last reference.
    pub fn set_telemetry(&mut self, ring: Option<Arc<TelemetryRing>>) -> Option<Arc<TelemetryRing>> {
        std::mem::replace(&mut self.telemetry, ring)
    }

    /// Chooses where moved spectral lobes are centred. For measurements
    /// only (ADR 0003 compares the two rules); the plugins never call it.
    pub fn set_lobe_placement(&mut self, placement: crate::spectral::replicate::Placement) {
        for r in self.remap.iter_mut() {
            r.set_placement(placement);
        }
    }

    /// Makes the next synthesized frame non-finite (tests of the fault path).
    #[cfg(test)]
    pub fn inject_fault(&mut self) {
        self.inject_fault = true;
    }

    /// `true` if nothing is left to sound (see [`ProcessStatus::quiet`]).
    #[inline]
    pub fn is_quiet(&self) -> bool {
        self.nonzero[0] == 0 && self.nonzero[1] == 0 && !self.memory_live && self.zero_frames >= 4
    }

    /// `true` if the engine is quiet **and** nothing is still in motion that
    /// a later frame would continue: no smoother moving, the Warp mode fade
    /// complete on the requested mode, the pattern on the requested seed
    /// with no glide in flight. Only in this state does stopping the calls
    /// (a host putting the plugin to sleep) leave nothing to play out on
    /// the first audio after it wakes.
    pub fn is_at_rest(&self) -> bool {
        self.is_quiet()
            && self.smooth.moving == 0
            && self.mode_fade.is_settled(WarpMode::from_plain(self.patch.get(ParamId::WarpMode)))
            && self.pattern.seed() == self.patch.get(ParamId::Seed) as u32
            && !self.pattern.is_gliding()
    }

    /// Reads the meter and starts a new peak window.
    pub fn take_meter(&mut self) -> Meter {
        let mut m = self.meter;
        m.quiet = self.is_quiet();
        m.tail_frames_left = if m.quiet { 0 } else { (crate::TAIL_FRAMES as u64).saturating_sub(self.samples_since_input) as u32 };
        self.meter.input_peak = [0.0; 2];
        self.meter.output_peak = [0.0; 2];
        self.meter.wet_pre_peak = 0.0;
        self.meter.wet_post_peak = 0.0;
        self.meter.transient = 0.0;
        m
    }

    /// Clears every history (rings, overlap, phases, pattern clock, feedback
    /// memory, detector, meters, counters) and puts the smoothers on the
    /// patch. The patch itself is kept.
    pub fn reset(&mut self) {
        for ch in 0..2 {
            self.ring[ch].fill(0.0);
            self.ola[ch].fill(0.0);
            self.c[ch].fill(ZERO);
            self.c_prev[ch].fill(ZERO);
            self.mag[ch].fill(0.0);
            self.mag_prev[ch].fill(0.0);
            self.memory[ch].fill(ZERO);
            self.z[ch].fill(ZERO);
            self.remap[ch].reset();
        }
        self.nonzero = [0; 2];
        self.pos = 0;
        self.hop_fill = 0;
        self.frame_index = 0;
        self.sample_clock = 0;
        self.tau = 0.0;
        self.smooth.jump(&self.patch);
        self.update_tau_step();
        self.mode_fade.set(WarpMode::from_plain(self.patch.get(ParamId::WarpMode)));
        self.pattern.reset(self.patch.get(ParamId::Seed) as u32);
        self.memory_live = false;
        self.detector.reset();
        self.silent_frames = 0;
        self.zero_frames = u32::MAX;
        self.samples_since_input = u64::MAX;
        self.meter = Meter::default();
        self.last_controls = self.frame_controls();
        self.last_protect = 0.0;
    }

    /// Makes `patch` the new target as one coherent set (state restore at a
    /// block boundary). History, phases and the delay continue; every
    /// parameter moves with its usual transition.
    pub fn load_patch(&mut self, patch: &Patch) {
        for id in ParamId::ALL {
            self.set_param(id, patch.get(id));
        }
    }

    /// Sets one parameter target from a plain value. NaN and infinities are
    /// ignored; finite values are clamped and stepped.
    #[inline]
    pub fn set_param(&mut self, id: ParamId, plain: f64) -> bool {
        match id.desc().sanitize_plain(plain) {
            Some(v) => {
                self.patch.0[id.index()] = v;
                self.smooth.set_target(id, v);
                true
            }
            None => false,
        }
    }

    #[inline]
    fn apply_event(&mut self, e: &TimedEvent) {
        match ParamId::from_id(e.id) {
            Some(id) => {
                self.set_param(id, e.value);
            }
            None => self.meter.ignored_events = self.meter.ignored_events.saturating_add(1),
        }
    }

    #[inline]
    fn update_tau_step(&mut self) {
        self.tau_step = self.plain_now(ParamId::EvolutionHz) / self.sample_rate;
    }

    /// Current smoothed value of a parameter in plain units. A settled
    /// parameter reads as its exact target, so a round trip through the
    /// logarithm or the gain domain cannot leave it one bit off.
    #[inline]
    fn plain_now(&self, id: ParamId) -> f64 {
        if self.smooth.moving & (1 << id.index()) == 0 {
            return self.patch.get(id);
        }
        let v = self.smooth.get(id);
        match id.desc().transition {
            Transition::SmoothLog(_) => v.exp(),
            Transition::SmoothGain(_) => 20.0 * v.log10(),
            _ => v,
        }
    }

    fn frame_controls(&self) -> FrameControls {
        let s = &self.smooth;
        FrameControls {
            mode_request: WarpMode::from_plain(s.get(ParamId::WarpMode)),
            warp_mix: s.get(ParamId::WarpMix),
            shape: s.get(ParamId::WarpShape),
            pivot_hz: self.plain_now(ParamId::PivotHz).min(pivot_limit_hz(self.sample_rate, FFT_SIZE)),
            replication: s.get(ParamId::Replication),
            interval_st: s.get(ParamId::IntervalSt),
            diffusion: s.get(ParamId::Diffusion),
            radius: s.get(ParamId::RadiusBins),
            erosion: s.get(ParamId::Erosion),
            density: s.get(ParamId::Density),
            phase: s.get(ParamId::Phase),
            seed: s.get(ParamId::Seed) as u32,
            feedback: s.get(ParamId::Feedback),
            drift: s.get(ParamId::DriftBins),
            protect: s.get(ParamId::TransientProtect),
        }
    }

    /// Applies parameter events without advancing time (a host flush while
    /// no audio runs). Every offset must be zero.
    pub fn flush(&mut self, events: &[TimedEvent]) -> ProcessStatus {
        let mut status = ProcessStatus { quiet: self.is_quiet(), ..ProcessStatus::default() };
        if validate(events, 0).is_err() {
            self.meter.rejected_event_sets = self.meter.rejected_event_sets.saturating_add(1);
            status.events_rejected = true;
            return status;
        }
        for e in events {
            self.apply_event(e);
        }
        status
    }

    /// Processes one block. See the module documentation for the timeline.
    pub fn process(&mut self, audio: AudioBlock<'_>, events: &[TimedEvent]) -> ProcessStatus {
        let mut status = ProcessStatus::default();
        // Bring every layout to "process `left`/`right` in place".
        let (left, right): (&mut [f32], Option<&mut [f32]>) = match audio {
            AudioBlock::MonoInPlace(buf) => (buf, None),
            AudioBlock::Mono { input, output } => {
                if input.len() != output.len() {
                    output.fill(0.0);
                    status.block_error = Some(BlockError::Length);
                    status.quiet = self.is_quiet();
                    return status;
                }
                output.copy_from_slice(input);
                (output, None)
            }
            AudioBlock::StereoInPlace { left, right } => (left, Some(right)),
            AudioBlock::Stereo { in_left, in_right, out_left, out_right } => {
                if in_left.len() != out_left.len() || in_right.len() != out_right.len() || out_left.len() != out_right.len() {
                    out_left.fill(0.0);
                    out_right.fill(0.0);
                    status.block_error = Some(BlockError::Length);
                    status.quiet = self.is_quiet();
                    return status;
                }
                out_left.copy_from_slice(in_left);
                out_right.copy_from_slice(in_right);
                (out_left, Some(out_right))
            }
        };
        let block_channels = if right.is_some() { 2 } else { 1 };
        let length_ok = right.as_ref().map(|r| r.len() == left.len()).unwrap_or(true);
        if block_channels != self.channels || !length_ok {
            left.fill(0.0);
            if let Some(r) = right {
                r.fill(0.0);
            }
            status.block_error = Some(if length_ok { BlockError::Layout } else { BlockError::Length });
            status.quiet = self.is_quiet();
            return status;
        }
        let frames = left.len();
        let events = if validate(events, frames).is_ok() {
            events
        } else {
            self.meter.rejected_event_sets = self.meter.rejected_event_sets.saturating_add(1);
            status.events_rejected = true;
            &[]
        };
        self.render(left, right, events);
        status.quiet = self.is_quiet();
        status
    }

    fn render(&mut self, left: &mut [f32], mut right: Option<&mut [f32]>, events: &[TimedEvent]) {
        let frames = left.len();
        let mut next_event = 0usize;
        let mut i = 0usize;
        while i < frames {
            while next_event < events.len() && events[next_event].offset as usize <= i {
                let e = events[next_event];
                self.apply_event(&e);
                next_event += 1;
            }
            let until_event = if next_event < events.len() { events[next_event].offset as usize - i } else { frames - i };
            let len = (frames - i).min(HOP - self.hop_fill).min(until_event);
            self.advance_controls(len);
            self.render_channel(0, &mut left[i..i + len]);
            if let Some(r) = right.as_deref_mut() {
                self.render_channel(1, &mut r[i..i + len]);
            }
            self.pos = (self.pos + len) & RING_MASK;
            self.sample_clock += len as u64;
            self.hop_fill += len;
            i += len;
            if self.hop_fill == HOP {
                self.hop_fill = 0;
                self.run_frame();
            }
        }
        // Events on the end boundary take effect with the next sample.
        while next_event < events.len() {
            let e = events[next_event];
            self.apply_event(&e);
            next_event += 1;
        }
    }

    /// Steps the smoothers and the pattern clock over `len` samples and
    /// records the per-sample mix and wet gain.
    #[inline]
    fn advance_controls(&mut self, len: usize) {
        let mix_i = ParamId::Mix.index();
        let byp_i = ParamId::Bypass.index();
        let gain_i = ParamId::WetGainDb.index();
        let evo_bit = 1u32 << ParamId::EvolutionHz.index();
        for s in 0..len {
            if self.smooth.moving != 0 {
                let evolving = self.smooth.moving & evo_bit != 0;
                self.smooth.step();
                if evolving {
                    self.update_tau_step();
                }
            }
            self.seg_mix[s] = self.smooth.current[mix_i] * (1.0 - self.smooth.current[byp_i]);
            self.seg_gain[s] = self.smooth.current[gain_i];
            let mut tau = self.tau + self.tau_step;
            if tau >= 1.0 {
                tau -= 1.0;
            }
            self.tau = tau;
        }
    }

    /// One channel over one segment, in place: reads the input, writes the
    /// mixed output.
    #[inline]
    fn render_channel(&mut self, ch: usize, buf: &mut [f32]) {
        let ring = &mut self.ring[ch];
        let ola = &mut self.ola[ch];
        let mut nonzero = self.nonzero[ch];
        let mut in_peak = self.meter.input_peak[ch];
        let mut out_peak = self.meter.output_peak[ch];
        let mut pre_peak = self.meter.wet_pre_peak as f64;
        let mut post_peak = self.meter.wet_post_peak as f64;
        let mut protected = 0u64;
        let mut invalid = 0u64;
        let mut any_input = false;
        let mut idx = self.pos;
        for s in 0..buf.len() {
            let dry = ring[idx];
            let wet_raw = ola[idx];
            ola[idx] = 0.0;
            let (x, changed) = sanitize_input(buf[s]);
            invalid += changed as u64;
            ring[idx] = x;
            nonzero = nonzero + (x != 0.0) as u32 - (dry != 0.0) as u32;
            any_input |= x != 0.0;
            in_peak = in_peak.max(x.abs());

            let pre = wet_raw * self.seg_gain[s];
            let wet = wet_ceiling(pre);
            protected += (wet != pre) as u64;
            let pre_abs = pre.abs();
            if pre_abs > pre_peak {
                pre_peak = pre_abs;
            }
            let post_abs = wet.abs();
            if post_abs > post_peak {
                post_peak = post_abs;
            }
            let m = self.seg_mix[s];
            let out = if m == 0.0 {
                dry
            } else if m == 1.0 {
                wet as f32
            } else {
                ((1.0 - m) * dry as f64 + m * wet) as f32
            };
            out_peak = out_peak.max(out.abs());
            buf[s] = out;
            idx = (idx + 1) & RING_MASK;
        }
        self.nonzero[ch] = nonzero;
        self.meter.input_peak[ch] = in_peak;
        self.meter.output_peak[ch] = out_peak;
        self.meter.wet_pre_peak = if pre_peak.is_finite() { pre_peak as f32 } else { f32::MAX };
        self.meter.wet_post_peak = post_peak as f32;
        self.meter.protected_samples += protected;
        self.meter.invalid_samples += invalid;
        if ch == 0 {
            // Channel 0 runs first: it opens the segment's count.
            self.samples_since_input = if any_input { 0 } else { self.samples_since_input.saturating_add(buf.len() as u64) };
        } else if any_input {
            self.samples_since_input = 0;
        }
    }

    /// Analyses, transforms and resynthesizes the frame that just completed.
    fn run_frame(&mut self) {
        let j = self.frame_index;
        let ctl = self.frame_controls();
        let channels = self.channels;

        // Analysis of the unmodified input.
        let mut input_silent = true;
        for ch in 0..channels {
            std::mem::swap(&mut self.c[ch], &mut self.c_prev[ch]);
            std::mem::swap(&mut self.mag[ch], &mut self.mag_prev[ch]);
            if self.nonzero[ch] == 0 {
                self.c[ch].fill(ZERO);
                self.mag[ch].fill(0.0);
                continue;
            }
            input_silent = false;
            if !self.stft.analyze(&self.ring[ch], self.pos, &mut self.c[ch]) {
                self.fault(ch);
            }
            for k in 0..BINS {
                self.mag[ch][k] = self.c[ch][k].norm();
            }
        }

        // Finite tail: after 512 completely silent frames the feedback
        // memory is cleared to exact zero.
        if input_silent {
            self.silent_frames = self.silent_frames.saturating_add(1);
            if self.silent_frames >= SILENT_FRAMES_TO_CLEAR && self.memory_live {
                for ch in 0..channels {
                    self.memory[ch].fill(ZERO);
                }
                self.memory_live = false;
            }
        } else {
            self.silent_frames = 0;
        }

        // Linked transient detector on the unmodified input.
        let mut flux = 0.0f64;
        for ch in 0..channels {
            flux = flux.max(transient::flux(&self.mag[ch], &self.mag_prev[ch]));
        }
        let envelope = self.detector.update(flux, self.detector_decay);
        let protect = ctl.protect * envelope;

        // Warp mode fade and the shared pattern advance every frame, heard
        // or not, so their state never depends on what else is switched on.
        let (mode, fade, switched) = self.mode_fade.step(ctl.mode_request);
        if switched {
            for ch in 0..channels {
                self.remap[ch].reset_warped();
            }
        }
        if ctl.seed != self.pattern.seed() {
            self.pattern.set_seed(ctl.seed, self.tau);
        }
        self.pattern.advance(self.tau, self.glide_decay);

        let warp = if mode.is_identity(ctl.shape) { 0.0 } else { ctl.warp_mix };
        let remap = RemapControls {
            mode,
            warp,
            fade,
            shape: ctl.shape,
            pivot_hz: ctl.pivot_hz,
            replication: ctl.replication,
            ratio: (ctl.interval_st / 12.0).exp2(),
            bin_hz: self.sample_rate / FFT_SIZE as f64,
        };
        let remap_neutral = remap.is_neutral();
        let erode = ctl.erosion > 0.0;
        let twist = ctl.phase > 0.0;
        if erode {
            self.pattern.erosion_gains(ctl.erosion, ctl.density, &mut self.gains);
        }
        if twist {
            self.pattern.phase_rotors(ctl.phase, &mut self.rotors);
        }

        let frame_zero = input_silent && !self.memory_live;
        if frame_zero {
            // Nothing in, nothing remembered: the frame is exactly zero.
            for ch in 0..channels {
                self.z[ch].fill(ZERO);
                self.remap[ch].reset();
            }
            self.zero_frames = self.zero_frames.saturating_add(1);
        } else {
            self.zero_frames = 0;
            for ch in 0..channels {
                // Warp and Replication.
                if input_silent {
                    self.work_a.fill(ZERO);
                    self.remap[ch].reset();
                } else if remap_neutral {
                    self.work_a.copy_from_slice(&self.c[ch]);
                    self.remap[ch].reset();
                } else {
                    self.remap[ch].process(&self.c[ch], &self.c_prev[ch], &self.mag[ch], &remap, &mut self.work_a);
                }
                if !input_silent {
                    // Diffusion.
                    if ctl.diffusion > 0.0 {
                        diffusion::apply(&self.work_a, ctl.diffusion, ctl.radius, j, &mut self.work_b);
                        std::mem::swap(&mut self.work_a, &mut self.work_b);
                    }
                    // Erosion.
                    if erode {
                        for k in 0..BINS {
                            self.work_a[k] *= self.gains[k];
                        }
                    }
                    // Phase Mutation.
                    if twist {
                        for k in 0..BINS {
                            self.work_a[k] *= self.rotors[k];
                        }
                    }
                }
                // Feedback recurrence; the memory is Y before protection.
                feedback::step(&self.work_a, &mut self.memory[ch], ctl.feedback, ctl.drift, &mut self.work_b, &mut self.z[ch]);
                // Transient blend against the unmodified input spectrum.
                if protect > 0.0 {
                    let z = &mut self.z[ch];
                    let c = &self.c[ch];
                    for k in 0..BINS {
                        z[k] += (c[k] - z[k]) * protect;
                    }
                }
                #[cfg(test)]
                if self.inject_fault {
                    self.inject_fault = false;
                    self.z[ch][3].re = f64::NAN;
                }
                if !self.stft.synthesize(&self.z[ch], &mut self.ola[ch], self.pos) {
                    self.fault(ch);
                }
            }
            if input_silent {
                self.memory_live = (0..channels).any(|ch| self.memory[ch].iter().any(|z| z.re != 0.0 || z.im != 0.0));
            } else {
                self.memory_live = true;
            }
        }

        // Measurement. Reads only; nothing below changes the audio.
        let mut feedback_norm = 0.0f64;
        if ctl.feedback > 0.0 && self.memory_live {
            for ch in 0..channels {
                feedback_norm = feedback_norm.max(half_spectrum_norm(&self.memory[ch]));
            }
        }
        self.meter.feedback_norm = feedback_norm as f32;
        self.meter.transient = self.meter.transient.max(protect as f32);
        if let Some(ring) = self.telemetry.as_ref().filter(|r| r.is_enabled()) {
            if ring.has_room() {
                let mut frame = TelemetryFrame {
                    frame_index: j,
                    protect: protect as f32,
                    flux: flux as f32,
                    feedback_norm: feedback_norm as f32,
                    ..TelemetryFrame::default()
                };
                let mut input_norm = 0.0f64;
                for ch in 0..channels {
                    self.band_map.pool_max(&self.mag[ch], &mut frame.input);
                    self.band_map.pool_max_complex(&self.z[ch], &mut frame.output);
                    input_norm = input_norm.max(self.mag[ch].iter().sum::<f64>());
                }
                frame.input_norm = input_norm as f32;
                if erode {
                    self.band_map.pool_mean(&self.gains, &mut frame.mask);
                }
                ring.push(&frame);
            } else {
                ring.count_dropped();
            }
        }

        self.last_controls = ctl;
        self.last_protect = protect;
        self.frame_index = j + 1;
    }

    /// A transform produced a non-finite value: drop this channel's frame
    /// and the memories that could carry the fault forward. The dry path is
    /// untouched.
    fn fault(&mut self, ch: usize) {
        self.meter.dsp_faults = self.meter.dsp_faults.saturating_add(1);
        self.memory[ch].fill(ZERO);
        self.z[ch].fill(ZERO);
        self.remap[ch].reset();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(channels: usize) -> PrepareSpec {
        PrepareSpec { sample_rate: 48000.0, channels, max_block: 512 }
    }

    #[test]
    fn prepare_validates_its_spec() {
        let p = Patch::default();
        assert!(Engine::prepare(spec(1), &p).is_ok());
        assert!(Engine::prepare(spec(2), &p).is_ok());
        assert_eq!(Engine::prepare(spec(0), &p).err(), Some(PrepareError::Channels));
        assert_eq!(Engine::prepare(spec(3), &p).err(), Some(PrepareError::Channels));
        for sr in [0.0, 31999.0, 192001.0, f64::NAN, f64::INFINITY, -48000.0] {
            assert_eq!(
                Engine::prepare(PrepareSpec { sample_rate: sr, channels: 2, max_block: 64 }, &p).err(),
                Some(PrepareError::SampleRate)
            );
        }
        for sr in [32000.0, 44100.0, 192000.0] {
            assert!(Engine::prepare(PrepareSpec { sample_rate: sr, channels: 2, max_block: 64 }, &p).is_ok());
        }
        assert_eq!(
            Engine::prepare(PrepareSpec { sample_rate: 48000.0, channels: 2, max_block: 0 }, &p).err(),
            Some(PrepareError::BlockSize)
        );
        assert_eq!(
            Engine::prepare(PrepareSpec { sample_rate: 48000.0, channels: 2, max_block: MAX_BLOCK + 1 }, &p).err(),
            Some(PrepareError::BlockSize)
        );
        let e = Engine::prepare(spec(2), &p).unwrap();
        assert_eq!(e.latency_frames(), 2048);
        assert_eq!(e.tail_frames(), 512 * 512 + 3 * 2048);
        assert!(e.memory_bytes() > 100_000 && e.memory_bytes() < 2_000_000);
        assert!(e.is_quiet());
    }

    #[test]
    fn ceiling_is_linear_below_the_knee_monotonic_and_bounded() {
        assert_eq!(wet_ceiling(0.5), 0.5);
        assert_eq!(wet_ceiling(-0.85), -0.85);
        assert_eq!(wet_ceiling(0.0), 0.0);
        let mut last = 0.85;
        for i in 1..2000 {
            let a = 0.85 + i as f64 * 0.01;
            let y = wet_ceiling(a);
            assert!(y >= last && y <= WET_CEILING, "a={a} y={y}");
            assert_eq!(wet_ceiling(-a), -y);
            last = y;
        }
        assert!((wet_ceiling(0.86) - (0.85 + 0.14 * (1.0 - (-0.01f64 / 0.14).exp()))).abs() < 1e-15);
        assert_eq!(wet_ceiling(1e300), WET_CEILING);
        assert_eq!(wet_ceiling(f64::INFINITY), WET_CEILING);
        assert_eq!(wet_ceiling(f64::NEG_INFINITY), -WET_CEILING);
        assert_eq!(wet_ceiling(f64::NAN), 0.0);
    }

    #[test]
    fn input_sanitizing() {
        assert_eq!(sanitize_input(0.25), (0.25, false));
        assert_eq!(sanitize_input(-8.0), (-8.0, false));
        assert_eq!(sanitize_input(8.5), (8.0, true));
        assert_eq!(sanitize_input(-1e30), (-8.0, true));
        assert_eq!(sanitize_input(f32::NAN), (0.0, true));
        assert_eq!(sanitize_input(f32::INFINITY), (0.0, true));
        assert!(!sanitize_input(f32::MIN_POSITIVE / 4.0).1, "subnormals are admitted unchanged");
    }

    #[test]
    fn smoothers_snap_exactly_and_the_bypass_ramp_has_exact_ends() {
        let fs = 48000.0;
        let mut s = Smoothers::new(fs, &Patch::default());
        assert_eq!(s.moving, 0);
        s.set_target(ParamId::Mix, 0.0);
        let mut steps = 0;
        while s.moving != 0 {
            s.step();
            steps += 1;
            assert!(steps < 48000, "must settle");
        }
        assert_eq!(s.get(ParamId::Mix), 0.0);
        // 10 ms one-pole: 1e-8 is reached after about 18.4 time constants.
        assert!((steps as f64 - 18.42 * 0.010 * fs).abs() < 0.02 * 18.42 * 0.010 * fs, "{steps}");

        s.set_target(ParamId::Bypass, 1.0);
        let mut n = 0;
        let mut last = 0.0;
        while s.moving != 0 {
            s.step();
            n += 1;
            assert!(s.get(ParamId::Bypass) > last);
            last = s.get(ParamId::Bypass);
        }
        assert_eq!(s.get(ParamId::Bypass), 1.0);
        assert_eq!(n, 240, "5 ms at 48 kHz");
        // Retarget from the middle of a ramp.
        s.set_target(ParamId::Bypass, 0.0);
        for _ in 0..100 {
            s.step();
        }
        s.set_target(ParamId::Bypass, 1.0);
        let mid = s.get(ParamId::Bypass);
        s.step();
        assert!(s.get(ParamId::Bypass) > mid);

        // Frame-rate parameters jump.
        s.set_target(ParamId::Seed, 7.0);
        assert_eq!(s.get(ParamId::Seed), 7.0);
        // Log and gain domains.
        s.set_target(ParamId::PivotHz, 4000.0);
        s.set_target(ParamId::WetGainDb, -6.0);
        while s.moving != 0 {
            s.step();
        }
        assert_eq!(s.get(ParamId::PivotHz), 4000.0f64.ln());
        assert_eq!(s.get(ParamId::WetGainDb), 10f64.powf(-6.0 / 20.0));
    }

    #[test]
    fn layout_and_length_errors_silence_the_output_and_change_nothing() {
        let mut e = Engine::prepare(spec(2), &Patch::default()).unwrap();
        let mut mono = [0.5f32; 16];
        let st = e.process(AudioBlock::MonoInPlace(&mut mono), &[]);
        assert_eq!(st.block_error, Some(BlockError::Layout));
        assert_eq!(mono, [0.0; 16]);
        assert_eq!(e.position(), 0);
        let (mut l, mut r) = ([0.5f32; 16], [0.5f32; 8]);
        let st = e.process(AudioBlock::StereoInPlace { left: &mut l, right: &mut r }, &[]);
        assert_eq!(st.block_error, Some(BlockError::Length));
        assert!(l.iter().chain(r.iter()).all(|v| *v == 0.0));
        assert_eq!(e.position(), 0);
        let input = [0.5f32; 4];
        let mut out = [0.7f32; 8];
        let mut e1 = Engine::prepare(spec(1), &Patch::default()).unwrap();
        let st = e1.process(AudioBlock::Mono { input: &input, output: &mut out }, &[]);
        assert_eq!(st.block_error, Some(BlockError::Length));
        assert_eq!(out, [0.0; 8]);
    }

    #[test]
    fn an_injected_fault_zeroes_the_wet_frame_counts_and_leaves_the_dry_path_alone() {
        let patch = Patch::default().with(ParamId::Mix, 0.5).with(ParamId::Feedback, 0.9);
        let mut e = Engine::prepare(spec(1), &patch).unwrap();
        let input: Vec<f32> = (0..8192).map(|i| 0.25 * ((i as f32) * 0.05).sin()).collect();
        let mut clean = Engine::prepare(spec(1), &Patch::default().with(ParamId::Mix, 0.0)).unwrap();
        let mut dry = input.clone();
        clean.process(AudioBlock::MonoInPlace(&mut dry), &[]);
        let mut buf = input.clone();
        e.process(AudioBlock::MonoInPlace(&mut buf[..2048]), &[]);
        e.inject_fault();
        e.process(AudioBlock::MonoInPlace(&mut buf[2048..]), &[]);
        let m = e.take_meter();
        assert_eq!(m.dsp_faults, 1);
        assert!(buf.iter().all(|v| v.is_finite()));
        // The mix still contains exactly half of the aligned dry signal:
        // out - 0.5 * dry is the (finite, bounded) wet half.
        for i in 0..buf.len() {
            assert!((buf[i] - 0.5 * dry[i]).abs() <= 0.5 * 0.99 + 1e-6);
        }
        // The engine keeps working afterwards.
        let mut more = vec![0.1f32; 4096];
        e.process(AudioBlock::MonoInPlace(&mut more), &[]);
        assert_eq!(e.take_meter().dsp_faults, 1);
        assert!(more.iter().any(|v| *v != 0.0));
    }
}
