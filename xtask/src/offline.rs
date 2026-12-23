//! Offline audio through the production engine: WAV reading and writing,
//! the built-in stimuli, a parameter timeline, and the render loop that
//! `render`, `listen` and the tests share.
//!
//! Nothing here changes a level: files are read at their own sample rate and
//! scale, rendered, and written as 32-bit float exactly as the engine
//! produced them.

use crate::{Res, MAX_RENDER_SECONDS};
use mut_core::engine::{AudioBlock, Engine, Meter, PrepareSpec, MAX_SAMPLE_RATE, MIN_SAMPLE_RATE};
use mut_core::events::{TimedEvent, MAX_EVENTS};
use mut_core::params::{ParamId, Patch};
use std::path::Path;

/// Seed of the built-in stimuli unless one is given.
pub const STIMULUS_SEED: u64 = 2026;

/// Mono (`r` empty) or stereo audio.
#[derive(Clone, Debug, PartialEq)]
pub struct Audio {
    pub l: Vec<f32>,
    pub r: Vec<f32>,
}

impl Audio {
    pub fn silence(channels: usize, frames: usize) -> Audio {
        Audio { l: vec![0.0; frames], r: if channels == 2 { vec![0.0; frames] } else { Vec::new() } }
    }
    pub fn channels(&self) -> usize {
        if !self.l.is_empty() && self.r.len() == self.l.len() {
            2
        } else {
            1
        }
    }
    pub fn len(&self) -> usize {
        self.l.len()
    }
    pub fn truncate(&mut self, frames: usize) {
        self.l.truncate(frames);
        self.r.truncate(frames);
    }
    /// RMS over every sample of every channel.
    pub fn rms(&self) -> f64 {
        let n = self.l.len() + self.r.len();
        if n == 0 {
            return 0.0;
        }
        (self.l.iter().chain(self.r.iter()).map(|v| (*v as f64) * (*v as f64)).sum::<f64>() / n as f64).sqrt()
    }
    /// Largest absolute sample of any channel.
    pub fn peak(&self) -> f64 {
        self.l.iter().chain(self.r.iter()).fold(0.0f64, |m, v| m.max(v.abs() as f64))
    }
    pub fn is_finite(&self) -> bool {
        self.l.iter().chain(self.r.iter()).all(|v| v.is_finite())
    }
    /// The channels as slices (one or two).
    pub fn slices(&self) -> Vec<&[f32]> {
        if self.channels() == 2 {
            vec![&self.l, &self.r]
        } else {
            vec![&self.l]
        }
    }
    /// `true` if every sample has the same bits.
    #[cfg(test)]
    pub fn bit_equal(&self, other: &Audio) -> bool {
        let same = |a: &[f32], b: &[f32]| a.len() == b.len() && a.iter().zip(b).all(|(x, y)| x.to_bits() == y.to_bits());
        same(&self.l, &other.l) && same(&self.r, &other.r)
    }
}

/// A built-in stimulus from `mut_core::analysis`, mono (its left channel) or
/// stereo.
pub fn stimulus(name: &str, rate: f64, seconds: f64, seed: u64, channels: usize) -> Res<Audio> {
    check_rate(rate)?;
    if !(seconds.is_finite() && seconds > 0.0 && seconds <= MAX_RENDER_SECONDS) {
        return Err(format!("the length must be above 0 and at most {MAX_RENDER_SECONDS} seconds").into());
    }
    let (l, r) = mut_core::analysis::stimulus(name, rate, seconds, seed)
        .ok_or_else(|| format!("unknown stimulus `{name}` (stimuli: {})", mut_core::analysis::STIMULI.join(", ")))?;
    Ok(Audio { l, r: if channels == 2 { r } else { Vec::new() } })
}

pub fn check_rate(rate: f64) -> Res<()> {
    if !(rate.is_finite() && (MIN_SAMPLE_RATE..=MAX_SAMPLE_RATE).contains(&rate)) {
        return Err(format!(
            "{rate} Hz is not a supported sample rate ({MIN_SAMPLE_RATE} to {MAX_SAMPLE_RATE} Hz); this tool never resamples"
        )
        .into());
    }
    Ok(())
}

/// Reads a mono or stereo WAV file: 16-, 24- or 32-bit PCM (scaled by
/// `1 / 2^(bits-1)`, nothing else) or 32-bit IEEE float (as is). Returns the
/// audio, the file's sample rate and a description of the format.
pub fn read_wav(path: &Path) -> Res<(Audio, u32, String)> {
    let mut reader = hound::WavReader::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let spec = reader.spec();
    if spec.channels != 1 && spec.channels != 2 {
        return Err(format!("{}: {} channels; only mono and stereo files are supported", path.display(), spec.channels).into());
    }
    check_rate(spec.sample_rate as f64).map_err(|e| format!("{}: {e}", path.display()))?;
    let frames = reader.duration() as usize;
    if frames == 0 {
        return Err(format!("{}: the file holds no audio", path.display()).into());
    }
    if frames as f64 / spec.sample_rate as f64 > MAX_RENDER_SECONDS {
        return Err(format!("{}: longer than {MAX_RENDER_SECONDS} seconds; give --seconds only with a shorter file", path.display()).into());
    }
    let samples: Vec<f32> = match (spec.sample_format, spec.bits_per_sample) {
        (hound::SampleFormat::Float, 32) => reader.samples::<f32>().collect::<Result<_, _>>()?,
        (hound::SampleFormat::Int, bits @ (16 | 24 | 32)) => {
            let scale = 1.0 / (1u64 << (bits - 1)) as f64;
            reader.samples::<i32>().map(|s| s.map(|v| (v as f64 * scale) as f32)).collect::<Result<_, _>>()?
        }
        (format, bits) => {
            return Err(format!("{}: {bits}-bit {format:?} samples; supported are 16/24/32-bit PCM and 32-bit float", path.display()).into())
        }
    };
    let format = format!(
        "{} Hz, {} channel(s), {}-bit {}",
        spec.sample_rate,
        spec.channels,
        spec.bits_per_sample,
        if spec.sample_format == hound::SampleFormat::Float { "float" } else { "PCM" }
    );
    let audio = if spec.channels == 1 {
        Audio { l: samples, r: Vec::new() }
    } else {
        Audio { l: samples.iter().step_by(2).copied().collect(), r: samples.iter().skip(1).step_by(2).copied().collect() }
    };
    Ok((audio, spec.sample_rate, format))
}

/// Writes a 32-bit float WAV exactly as rendered (no normalization, no
/// dither, no gain).
pub fn write_wav(path: &Path, audio: &Audio, sample_rate: u32) -> Res<()> {
    if let Some(dir) = path.parent() {
        if !dir.as_os_str().is_empty() {
            std::fs::create_dir_all(dir)?;
        }
    }
    let channels = audio.channels();
    let spec = hound::WavSpec { channels: channels as u16, sample_rate, bits_per_sample: 32, sample_format: hound::SampleFormat::Float };
    let mut w = hound::WavWriter::create(path, spec).map_err(|e| format!("{}: {e}", path.display()))?;
    for i in 0..audio.len() {
        w.write_sample(audio.l[i])?;
        if channels == 2 {
            w.write_sample(audio.r[i])?;
        }
    }
    w.finalize()?;
    Ok(())
}

/// How a render is cut into blocks and where it ends.
#[derive(Clone, Copy, Debug)]
pub struct RenderOptions {
    /// Block size of the process calls (the output does not depend on it).
    pub block: usize,
    /// Drop the first `LATENCY_FRAMES` output frames, so the output lines up
    /// with the input (the input is followed by that much silence).
    pub align: bool,
    /// Keep feeding silence after the input until the engine is quiet, at
    /// most `TAIL_FRAMES` frames, and keep that output.
    pub tail: bool,
}

impl Default for RenderOptions {
    fn default() -> Self {
        RenderOptions { block: 512, align: false, tail: false }
    }
}

/// A parameter change at an absolute frame of the input: frame, parameter,
/// plain value. A timeline is sorted by frame.
pub type TimelineEvent = (u64, ParamId, f64);

pub struct Rendered {
    pub audio: Audio,
    /// The engine's meter at the end: counters since the start, peaks over
    /// the whole render.
    pub meter: Meter,
    /// Frames appended after the (aligned) length of the input.
    pub tail_frames: usize,
    /// `true` if the engine reported quiet at the end.
    pub quiet: bool,
}

/// Renders `input` through a fresh production engine with `patch` and the
/// timed parameter changes of `timeline`.
pub fn render(patch: &Patch, rate: f64, input: &Audio, timeline: &[TimelineEvent], options: &RenderOptions) -> Res<Rendered> {
    check_rate(rate)?;
    if options.block == 0 || options.block > 1 << 16 {
        return Err("the block size must be between 1 and 65536 frames".into());
    }
    if input.len() == 0 {
        return Err("no input audio".into());
    }
    if timeline.windows(2).any(|w| w[0].0 > w[1].0) {
        return Err("the event timeline is not sorted by time".into());
    }
    let channels = input.channels();
    let mut engine = Engine::prepare(PrepareSpec { sample_rate: rate, channels, max_block: options.block }, patch)?;
    let latency = engine.latency_frames() as usize;
    let tail_limit = engine.tail_frames() as usize;
    let nominal = input.len() + if options.align { latency } else { 0 };
    if let Some(late) = timeline.iter().find(|e| e.0 as usize >= nominal) {
        return Err(format!("an event at frame {} is after the end of the render ({nominal} frames)", late.0).into());
    }
    let mut out = Audio::silence(channels, 0);
    let (mut bl, mut br) = (vec![0.0f32; options.block], vec![0.0f32; options.block]);
    let mut events: Vec<TimedEvent> = Vec::new();
    let (mut pos, mut next, mut quiet) = (0usize, 0usize, false);
    loop {
        let silence_fed = pos.saturating_sub(input.len());
        let len = if pos < nominal {
            options.block.min(nominal - pos)
        } else if options.tail && !quiet && silence_fed < tail_limit {
            options.block.min(tail_limit - silence_fed)
        } else {
            break;
        };
        for i in 0..len {
            let at = pos + i;
            bl[i] = input.l.get(at).copied().unwrap_or(0.0);
            br[i] = input.r.get(at).copied().unwrap_or(0.0);
        }
        events.clear();
        while next < timeline.len() && (timeline[next].0 as usize) < pos + len {
            events.push(TimedEvent::new((timeline[next].0 as usize - pos) as u32, timeline[next].1, timeline[next].2));
            next += 1;
        }
        if events.len() > MAX_EVENTS {
            return Err(format!("more than {MAX_EVENTS} events fall into one block of {len} frames; use a smaller --block").into());
        }
        let status = if channels == 2 {
            engine.process(AudioBlock::StereoInPlace { left: &mut bl[..len], right: &mut br[..len] }, &events)
        } else {
            engine.process(AudioBlock::MonoInPlace(&mut bl[..len]), &events)
        };
        if let Some(e) = status.block_error {
            return Err(format!("the engine refused a block: {e:?}").into());
        }
        if status.events_rejected {
            return Err("the engine rejected an event set".into());
        }
        quiet = status.quiet;
        out.l.extend_from_slice(&bl[..len]);
        if channels == 2 {
            out.r.extend_from_slice(&br[..len]);
        }
        pos += len;
    }
    if options.align {
        out.l.drain(..latency);
        if channels == 2 {
            out.r.drain(..latency);
        }
    }
    let tail_frames = pos - nominal;
    Ok(Rendered { audio: out, meter: engine.take_meter(), tail_frames, quiet })
}

#[cfg(test)]
mod tests {
    use super::*;
    use mut_core::presets;

    fn temp(name: &str) -> std::path::PathBuf {
        std::env::temp_dir().join(format!("mut-xtask-{name}-{}.wav", std::process::id()))
    }

    #[test]
    fn wav_files_round_trip_without_any_change_of_level() {
        let audio = stimulus("chord", 44_100.0, 0.25, 7, 2).unwrap();
        let path = temp("float");
        write_wav(&path, &audio, 44_100).unwrap();
        let (back, rate, format) = read_wav(&path).unwrap();
        assert!(back.bit_equal(&audio), "a float file is read back bit for bit");
        assert_eq!((rate, back.channels()), (44_100, 2));
        assert!(format.contains("32-bit float"), "{format}");
        std::fs::remove_file(&path).unwrap();
        // PCM is scaled by 1 / 2^(bits-1) and nothing else.
        for bits in [16u16, 24, 32] {
            let path = temp(&format!("pcm{bits}"));
            let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: bits, sample_format: hound::SampleFormat::Int };
            let mut w = hound::WavWriter::create(&path, spec).unwrap();
            let full = 1i64 << (bits - 1);
            for v in [0i64, full / 2, -full / 2, full - 1, -full] {
                w.write_sample(v as i32).unwrap();
            }
            w.finalize().unwrap();
            let (pcm, rate, _) = read_wav(&path).unwrap();
            assert_eq!((rate, pcm.channels(), pcm.len()), (48_000, 1, 5));
            assert_eq!(&pcm.l[..3], &[0.0, 0.5, -0.5], "{bits}-bit");
            assert_eq!(pcm.l[4], -1.0, "{bits}-bit full scale");
            std::fs::remove_file(&path).unwrap();
        }
    }

    #[test]
    fn unsupported_files_are_refused_with_a_reason() {
        // An unsupported rate: nothing is resampled.
        let path = temp("rate");
        let spec = hound::WavSpec { channels: 1, sample_rate: 22_050, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        w.write_sample(1i16).unwrap();
        w.finalize().unwrap();
        assert!(read_wav(&path).unwrap_err().to_string().contains("not a supported sample rate"));
        // Six channels.
        let spec = hound::WavSpec { channels: 6, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        for _ in 0..6 {
            w.write_sample(1i16).unwrap();
        }
        w.finalize().unwrap();
        assert!(read_wav(&path).unwrap_err().to_string().contains("only mono and stereo"));
        // Eight-bit samples, an empty file, not a WAV file, a missing file.
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 8, sample_format: hound::SampleFormat::Int };
        let mut w = hound::WavWriter::create(&path, spec).unwrap();
        w.write_sample(1i8).unwrap();
        w.finalize().unwrap();
        assert!(read_wav(&path).unwrap_err().to_string().contains("supported are"));
        let spec = hound::WavSpec { channels: 1, sample_rate: 48_000, bits_per_sample: 16, sample_format: hound::SampleFormat::Int };
        hound::WavWriter::create(&path, spec).unwrap().finalize().unwrap();
        assert!(read_wav(&path).unwrap_err().to_string().contains("no audio"));
        std::fs::write(&path, b"not a wave file").unwrap();
        assert!(read_wav(&path).is_err());
        std::fs::remove_file(&path).unwrap();
        assert!(read_wav(&path).is_err());
        assert!(stimulus("nonsense", 48_000.0, 1.0, 1, 2).is_err());
        assert!(stimulus("chord", 8_000.0, 1.0, 1, 2).is_err());
        assert!(stimulus("chord", 48_000.0, 0.0, 1, 2).is_err());
    }

    /// The neutral patch through the render loop is the input, 2048 frames
    /// late; `--align` removes exactly that delay and `--tail` ends in a
    /// quiet engine within the documented bound.
    #[test]
    fn alignment_and_tail_do_what_they_say() {
        let rate = 48_000.0;
        let input = stimulus("impulses", rate, 0.5, 3, 2).unwrap();
        let latency = mut_core::LATENCY_FRAMES as usize;
        let plain = render(&Patch::default(), rate, &input, &[], &RenderOptions::default()).unwrap();
        assert_eq!(plain.audio.len(), input.len());
        assert!(plain.audio.l[..latency].iter().all(|v| *v == 0.0), "nothing comes out before the latency has passed");
        let aligned = render(&Patch::default(), rate, &input, &[], &RenderOptions { align: true, ..RenderOptions::default() }).unwrap();
        assert_eq!(aligned.audio.len(), input.len());
        let worst =
            mut_core::analysis::max_abs_diff(&aligned.audio.l, &input.l).max(mut_core::analysis::max_abs_diff(&aligned.audio.r, &input.r));
        assert!(worst <= 2e-6, "aligned neutral output differs from the input by {worst}");
        assert_eq!(&aligned.audio.l[..input.len() - latency], &plain.audio.l[latency..], "aligning only shifts");
        // Mix 0 is the delayed input bit for bit.
        let dry = render(
            &Patch::default().with(ParamId::Mix, 0.0),
            rate,
            &input,
            &[],
            &RenderOptions { align: true, ..RenderOptions::default() },
        )
        .unwrap();
        assert!(dry.audio.bit_equal(&input), "Mix 0, aligned, is the input");
        // A feedback patch rings on; with the tail the engine ends quiet, within the bound, in exact silence.
        let patch = presets::find("Recursive Decay").unwrap().patch();
        let tail = render(&patch, rate, &input, &[], &RenderOptions { align: true, tail: true, block: 480 }).unwrap();
        assert!(tail.quiet, "the engine is quiet at the end of the tail");
        assert!(
            tail.tail_frames > 0 && tail.tail_frames + latency <= mut_core::TAIL_FRAMES as usize,
            "tail of {} frames",
            tail.tail_frames
        );
        assert_eq!(tail.audio.len(), input.len() + tail.tail_frames);
        assert_eq!((*tail.audio.l.last().unwrap(), *tail.audio.r.last().unwrap()), (0.0, 0.0));
        assert_eq!((tail.meter.dsp_faults, tail.meter.invalid_samples, tail.meter.rejected_event_sets), (0, 0, 0));
        // The block size does not change a single bit.
        let other = render(&patch, rate, &input, &[], &RenderOptions { align: true, tail: false, block: 97 }).unwrap();
        assert!(other.audio.l.iter().zip(&tail.audio.l).all(|(a, b)| a.to_bits() == b.to_bits()), "block size changed the output");
    }

    #[test]
    fn a_timeline_is_applied_at_its_sample_and_bad_requests_are_refused() {
        let rate = 48_000.0;
        let input = stimulus("stack", rate, 0.5, 3, 1).unwrap();
        assert_eq!(input.channels(), 1);
        let options = RenderOptions { align: true, ..RenderOptions::default() };
        // Mix goes to 0 at frame 12000: from there on (after the 10 ms smoothing) the output is the input.
        let timeline = [(12_000u64, ParamId::Mix, 0.0)];
        let patch = presets::find("Mirror World").unwrap().patch();
        let moved = render(&patch, rate, &input, &timeline, &options).unwrap();
        let still = render(&patch, rate, &input, &[], &options).unwrap();
        assert_eq!(&moved.audio.l[..12_000 - 2048], &still.audio.l[..12_000 - 2048], "nothing changes before the event");
        assert_eq!(&moved.audio.l[20_000..], &input.l[20_000..], "after the event and its smoothing the output is the dry input");
        assert_ne!(&still.audio.l[20_000..], &input.l[20_000..]);
        // The same timeline in another block size: the same bits.
        let other = render(&patch, rate, &input, &timeline, &RenderOptions { block: 61, ..options }).unwrap();
        assert!(other.audio.bit_equal(&moved.audio));
        assert!(render(&patch, rate, &input, &[(1 << 40, ParamId::Mix, 0.0)], &options).is_err(), "an event after the end");
        assert!(render(&patch, rate, &input, &[(9, ParamId::Mix, 0.0), (3, ParamId::Mix, 1.0)], &options).is_err(), "unsorted");
        assert!(render(&patch, rate, &input, &[], &RenderOptions { block: 0, ..options }).is_err());
        assert!(render(&patch, 1_000.0, &input, &[], &options).is_err());
        assert!(render(&patch, rate, &Audio::silence(1, 0), &[], &options).is_err());
    }
}
