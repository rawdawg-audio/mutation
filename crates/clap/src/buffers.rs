//! The audio buffers of one `clap_plugin.process` call, resolved from the
//! host's raw pointers without ever holding two Rust references to the same
//! memory.
//!
//! clack's safe view of a port pair (`ChannelPair`) recognises in-place
//! processing only when an input channel and the output channel *of the same
//! index* start at the same address. Everything else it hands out as a
//! `&[f32]` and a `&mut [f32]`, which is undefined behaviour in Rust as soon
//! as the two overlap: a host that swaps the channels of an in-place buffer,
//! shares one of two channels, or feeds one buffer to both inputs and one
//! output. So this module reads the channel pointers itself and decides,
//! by address, how the block may be touched:
//!
//! | Relation | When | How it is processed |
//! |---|---|---|
//! | `NoInput` | the host gave no input port (or one without channels) | the output is cleared and processed in place: silence in, the tail out |
//! | `InPlace` | every input channel is its own output channel | in place |
//! | `Separate` | no input channel overlaps any output channel | input and output slices side by side |
//! | `Aliased` | anything else | the input is copied into the adapter's scratch, at most [`SCRATCH_FRAMES`] frames at a time, before the same frames of output are written |
//!
//! The aliased path is exact whenever a chunk of output can only overwrite
//! input that was already copied: always when the block fits the scratch,
//! and for longer blocks unless an input channel starts *below* an output
//! channel it overlaps (then output written now would destroy input that is
//! still to come). That last case, two output channels that overlap each
//! other, 64-bit-only buffers, null channel pointers and a channel count
//! other than the one the plugin was activated with are refused: the
//! writable output is cleared, its constant mask set, and the call fails.

use clack_plugin::prelude::Audio;
use clack_plugin::process::audio::{OutputPort, SampleType};
use clack_plugin::process::ConstantMask;
use mut_core::AudioBlock;

/// Frames of input per channel the adapter can copy aside (16 KiB each).
pub const SCRATCH_FRAMES: usize = 4096;

/// Ports and channels cleared at most when a block is refused.
const MAX_CLEARED_PORTS: usize = 16;
const MAX_CLEARED_CHANNELS: usize = 64;

/// Why a block's buffers were refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LayoutError {
    /// No output port.
    NoOutput,
    /// A port offers no 32-bit buffers.
    NotF32,
    /// A port's channel count is not the activated layout's.
    Channels,
    /// A channel pointer is null although the block has frames.
    NullChannel,
    /// Two output channels share memory.
    OutputsOverlap,
    /// Input and output overlap in a way a forward copy cannot process.
    Overlap,
}

impl LayoutError {
    /// The message returned to the host with the failed call.
    pub fn message(self) -> &'static str {
        match self {
            LayoutError::NoOutput => "no main audio output",
            LayoutError::NotF32 => "only 32-bit float audio is supported",
            LayoutError::Channels => "the buffers do not have the channel count of the selected port configuration",
            LayoutError::NullChannel => "an audio channel buffer is missing",
            LayoutError::OutputsOverlap => "two output channels share memory",
            LayoutError::Overlap => "input and output buffers overlap in a way that cannot be processed",
        }
    }
}

/// How the input channels relate to the output channels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Relation {
    NoInput,
    InPlace,
    Separate,
    Aliased,
}

/// The main input and output of one block.
///
/// Invariants, established by [`Layout::resolve`] and relied upon by every
/// method: `frames > 0`; `output[c]` for `c < channels` is valid for reads
/// and writes of `frames` samples for `'a` and the output channels do not
/// overlap each other; unless `relation` is `NoInput`, `input[c]` is valid
/// for reads of `frames` samples; `relation` describes their overlap as the
/// module documentation says. The layout keeps the block's `Audio` borrowed
/// (through its output port), so nothing else can reach the same memory
/// through clack's safe accessors while it lives.
pub struct Layout<'a> {
    frames: usize,
    channels: usize,
    input: [*const f32; 2],
    output: [*mut f32; 2],
    relation: Relation,
    port: OutputPort<'a>,
}

/// `true` if `frames` samples at `a` and at `b` share at least one byte.
fn overlap(a: *const f32, b: *const f32, frames: usize) -> bool {
    (a as usize).abs_diff(b as usize) < frames.saturating_mul(std::mem::size_of::<f32>())
}

/// Writes zeros to every non-null channel of a pointer table (bounded).
fn clear<S>(channels: &[*mut S], frames: usize) {
    for channel in channels.iter().take(MAX_CLEARED_CHANNELS) {
        if !channel.is_null() {
            // SAFETY: a non-null output channel is writable for the call's
            // `frames_count` samples (the CLAP contract, which clack's
            // `Audio` carries); nothing in this crate holds a reference into
            // it at this point, and all-zero bytes are a valid float.
            unsafe { std::ptr::write_bytes(*channel, 0, frames) };
        }
    }
}

/// Clears every output channel the host handed over (bounded) and marks it
/// constant: what a refused block leaves behind.
fn silence(audio: &mut Audio<'_>) {
    let frames = audio.frames_count() as usize;
    for mut port in audio.output_ports().take(MAX_CLEARED_PORTS) {
        let count = (port.channel_count() as usize).min(MAX_CLEARED_CHANNELS);
        if frames > 0 {
            match port.channels() {
                Ok(SampleType::F32(table)) => clear(table.raw_data(), frames),
                Ok(SampleType::F64(table)) => clear(table.raw_data(), frames),
                Ok(SampleType::Both(table32, table64)) => {
                    clear(table32.raw_data(), frames);
                    clear(table64.raw_data(), frames);
                }
                // No pointer table at all: nothing can be written.
                Err(_) => {}
            }
        }
        port.set_constant_mask(ConstantMask::from_bits(if count >= 64 { u64::MAX } else { (1u64 << count) - 1 }));
    }
}

impl<'a> Layout<'a> {
    /// Reads the main ports of a block with at least one frame, for a plugin
    /// activated with `channels` channels (1 or 2). On an error the writable
    /// output has been cleared and marked constant, and nothing else was
    /// touched.
    pub fn resolve(audio: &'a mut Audio<'_>, channels: usize) -> Result<Layout<'a>, LayoutError> {
        let frames = audio.frames_count() as usize;
        debug_assert!(frames > 0 && (channels == 1 || channels == 2));
        match Self::inspect(audio, frames, channels) {
            Ok((input, output, relation)) => {
                // The mask the host left in the port is replaced after the
                // block has been processed (`set_constant`).
                let port = audio.output_port(0).ok_or(LayoutError::NoOutput)?;
                Ok(Layout { frames, channels, input, output, relation, port })
            }
            Err(e) => {
                silence(audio);
                Err(e)
            }
        }
    }

    /// The channel pointers of port 0 in both directions and how they
    /// relate. Reads pointer tables only; no sample is touched.
    fn inspect(audio: &mut Audio<'_>, frames: usize, channels: usize) -> Result<([*const f32; 2], [*mut f32; 2], Relation), LayoutError> {
        let mut output = [std::ptr::null_mut::<f32>(); 2];
        {
            let mut port = audio.output_port(0).ok_or(LayoutError::NoOutput)?;
            if port.channel_count() as usize != channels {
                return Err(LayoutError::Channels);
            }
            let table = port.channels().map_err(|_| LayoutError::NullChannel)?.into_f32().ok_or(LayoutError::NotF32)?;
            for (slot, channel) in output.iter_mut().zip(table.raw_data().iter()).take(channels) {
                *slot = *channel;
            }
        }
        if output.iter().take(channels).any(|channel| channel.is_null()) {
            return Err(LayoutError::NullChannel);
        }
        if channels == 2 && overlap(output[0], output[1], frames) {
            return Err(LayoutError::OutputsOverlap);
        }

        let mut input = [std::ptr::null::<f32>(); 2];
        let port = match audio.input_port(0) {
            Some(port) if port.channel_count() > 0 => port,
            // Nothing connected: silence in.
            _ => return Ok((input, output, Relation::NoInput)),
        };
        if port.channel_count() as usize != channels {
            return Err(LayoutError::Channels);
        }
        let table = port.channels().map_err(|_| LayoutError::NullChannel)?.into_f32().ok_or(LayoutError::NotF32)?;
        for (slot, channel) in input.iter_mut().zip(table.raw_data().iter()).take(channels) {
            *slot = channel.cast_const();
        }
        if input.iter().take(channels).any(|channel| channel.is_null()) {
            return Err(LayoutError::NullChannel);
        }

        if (0..channels).all(|c| input[c] == output[c].cast_const()) {
            return Ok((input, output, Relation::InPlace));
        }
        let mut any = false;
        let mut destructive = false;
        for i in input.iter().take(channels) {
            for o in output.iter().take(channels) {
                if overlap(*i, o.cast_const(), frames) {
                    any = true;
                    // Output written for one frame lands on the input of a
                    // later frame only if the input starts below the output.
                    destructive |= (*i as usize) < (*o as usize);
                }
            }
        }
        if !any {
            Ok((input, output, Relation::Separate))
        } else if destructive && frames > SCRATCH_FRAMES {
            Err(LayoutError::Overlap)
        } else {
            Ok((input, output, Relation::Aliased))
        }
    }

    pub fn frames(&self) -> usize {
        self.frames
    }

    pub fn relation(&self) -> Relation {
        self.relation
    }

    /// The most frames [`chunk`](Self::chunk) takes at once.
    pub fn max_chunk(&self) -> usize {
        match self.relation {
            Relation::Aliased => SCRATCH_FRAMES,
            _ => self.frames,
        }
    }

    /// `true` if every input sample of the block is exactly zero (no input
    /// is silence). Call it before the first [`chunk`](Self::chunk): with
    /// shared buffers the output replaces the input.
    pub fn input_is_zero(&self) -> bool {
        if self.relation == Relation::NoInput {
            return true;
        }
        (0..self.channels).all(|c| {
            // SAFETY: the type's invariant makes `input[c]` readable for
            // `frames` samples; no `&mut` into the host's buffers exists
            // while `&self` is borrowed (`chunk` needs `&mut self`).
            let samples = unsafe { std::slice::from_raw_parts(self.input[c], self.frames) };
            samples.iter().all(|v| *v == 0.0)
        })
    }

    /// `true` if every output sample of the block is exactly zero.
    pub fn output_is_zero(&self) -> bool {
        (0..self.channels).all(|c| {
            // SAFETY: as in `input_is_zero`, for the output channels.
            let samples = unsafe { std::slice::from_raw_parts(self.output[c].cast_const(), self.frames) };
            samples.iter().all(|v| *v == 0.0)
        })
    }

    /// Tells the host whether the whole output block is constant (it is only
    /// ever reported for exact silence).
    pub fn set_constant(&mut self, silent: bool) {
        self.port.set_constant_mask(ConstantMask::from_bits(if silent { (1u64 << self.channels) - 1 } else { 0 }));
    }

    /// The frames `start .. start + len` as a block for the engine. `len` is
    /// at most [`max_chunk`](Self::max_chunk) and chunks are taken in
    /// order, each processed before the next is taken.
    pub fn chunk<'s>(&'s mut self, start: usize, len: usize, scratch: &'s mut [Box<[f32]>; 2]) -> AudioBlock<'s> {
        debug_assert!(start + len <= self.frames && len <= self.max_chunk());
        // Whatever the caller asks for, nothing outside the block is touched.
        let start = start.min(self.frames);
        let len = len.min(self.frames - start).min(self.max_chunk());
        let stereo = self.channels == 2;
        if self.relation == Relation::NoInput {
            for c in 0..self.channels {
                // SAFETY: inside the output channel (type invariant); no
                // reference into it exists yet.
                unsafe { std::ptr::write_bytes(self.output[c].add(start), 0, len) };
            }
        }
        if self.relation == Relation::Aliased {
            for c in 0..self.channels {
                // SAFETY: source inside the input channel (type invariant),
                // destination the adapter's own scratch of at least `len`
                // samples (`len <= SCRATCH_FRAMES`). `copy` allows any
                // overlap, and no reference to host memory is involved.
                unsafe { std::ptr::copy(self.input[c].add(start), scratch[c].as_mut_ptr(), len) };
            }
        }
        // SAFETY: (this and the three `out_right` slices below) inside the
        // output channels, which do not overlap each other (type invariant);
        // `&mut self` makes these the only references into them for `'s`.
        // In the `Separate` case the shared input slices do not overlap them
        // (that is what `Separate` means); in every other case no reference
        // to the input exists at all.
        let out_left = unsafe { std::slice::from_raw_parts_mut(self.output[0].add(start), len) };
        match (self.relation, stereo) {
            (Relation::NoInput | Relation::InPlace, false) => AudioBlock::MonoInPlace(out_left),
            (Relation::NoInput | Relation::InPlace, true) => {
                // SAFETY: see above.
                let out_right = unsafe { std::slice::from_raw_parts_mut(self.output[1].add(start), len) };
                AudioBlock::StereoInPlace { left: out_left, right: out_right }
            }
            (Relation::Separate, false) => {
                // SAFETY: inside the input channel; does not overlap the output.
                let input = unsafe { std::slice::from_raw_parts(self.input[0].add(start), len) };
                AudioBlock::Mono { input, output: out_left }
            }
            (Relation::Separate, true) => {
                // SAFETY: see above.
                let out_right = unsafe { std::slice::from_raw_parts_mut(self.output[1].add(start), len) };
                // SAFETY: inside the input channels; neither overlaps an
                // output channel. They may overlap each other: both are shared.
                let (in_left, in_right) = unsafe {
                    (std::slice::from_raw_parts(self.input[0].add(start), len), std::slice::from_raw_parts(self.input[1].add(start), len))
                };
                AudioBlock::Stereo { in_left, in_right, out_left, out_right }
            }
            (Relation::Aliased, false) => AudioBlock::Mono { input: &scratch[0][..len], output: out_left },
            (Relation::Aliased, true) => {
                // SAFETY: see above.
                let out_right = unsafe { std::slice::from_raw_parts_mut(self.output[1].add(start), len) };
                let (left, right) = scratch.split_at(1);
                AudioBlock::Stereo { in_left: &left[0][..len], in_right: &right[0][..len], out_left, out_right }
            }
        }
    }
}
