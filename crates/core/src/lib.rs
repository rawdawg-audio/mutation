//! Mutation core: the streaming spectral engine, the canonical parameter
//! schema, the state and preset format, and the lock-free transport between
//! plugin threads.
//!
//! This crate has no host SDK, UI, file or platform dependency. Both plugin
//! adapters, the editor and the command-line tools are thin layers over it.

#![forbid(unsafe_code)]
// `x.max(lo).min(hi)` is used on purpose where a NaN input must fall back to
// a bound instead of propagating (`clamp` returns NaN for NaN).
#![allow(clippy::manual_clamp)]
// DSP loops index several parallel fixed-size arrays; explicit indices read
// better there than zipped iterators.
#![allow(clippy::needless_range_loop)]

pub mod analysis;
pub mod engine;
pub mod events;
pub mod params;
pub mod presets;
pub mod rt;
pub mod spectral;
pub mod state;

pub use engine::{AudioBlock, Engine, Meter, PrepareError, PrepareSpec, ProcessStatus};
pub use events::{TimedEvent, MAX_EVENTS};
pub use params::{ParamDesc, ParamId, Patch, DESCRIPTORS, PARAM_COUNT};
pub use spectral::{BINS, FFT_SIZE, HOP};

/// Product name shown by hosts.
pub const PRODUCT_NAME: &str = "Mutation";
/// Stable CLAP plugin ID. Immutable once released.
pub const CLAP_ID: &str = "com.leo-aa88.mutation";
/// Vendor string.
pub const VENDOR: &str = "leo-aa88";
/// Project URL.
pub const URL: &str = "https://github.com/rawdawg-audio/mutation";
/// Plugin version.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
/// One-line description shown by hosts.
pub const DESCRIPTION: &str = "Experimental spectral transformation effect";

/// Reported latency in host frames at every sample rate (the FFT size).
pub const LATENCY_FRAMES: u32 = FFT_SIZE as u32;
/// Conservative finite tail in host frames for every patch:
/// `512 * HOP + 3 * FFT_SIZE` (TDD 4.6).
pub const TAIL_FRAMES: u32 = (512 * HOP + 3 * FFT_SIZE) as u32;

/// VST3 processor class ID as four 32-bit words. Generated once (ADR 0001);
/// immutable once released.
pub const VST3_PROCESSOR_CID: [u32; 4] = [0xCEEB768E, 0x753BEF14, 0x55CB6EBB, 0xE98DEA0F];
/// VST3 controller class ID as four 32-bit words. Same rules.
pub const VST3_CONTROLLER_CID: [u32; 4] = [0x0C88D8EB, 0xC26B04EE, 0x3300AAF0, 0xF40AC3E6];
