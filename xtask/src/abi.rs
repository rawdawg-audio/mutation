//! ABI smoke test of *packaged* plugin binaries: loads each artifact from
//! disk the way a host does, checks the exported entry points, the effect
//! identity, the version, the audio layouts, the parameters and the fixed
//! latency, then runs real audio (impulses and noise) with timed parameter
//! events through it in stereo and in mono, saves and reloads state, and
//! compares every output sample with `mut_core::Engine`, bit for bit.
//!
//! It fails on a wrong version, a wrong shape (an instrument, a missing
//! audio input, a missing layout), a latency other than 2048 frames, a
//! parameter list that is not the schema, a state that is not the core
//! document, and audio that is silent or differs from the engine in a
//! single bit.
//!
//! Exit codes of `cargo xtask abi-smoke`: 0 passed; 2 bad arguments;
//! 3 the package is not exactly the payload (missing, extra or changed
//! file, wrong folder name); 4 the CLAP binary failed; 5 the VST3 binary
//! failed.
#![allow(clippy::unnecessary_cast)] // binding integer types differ per platform

use crate::host::{self, ClapLibrary, CoreDriver, Driver, Vst3Library};
use crate::package::{self, CLAP_NAME, VST3_NAME};
use crate::{Args, Res};
use clack_extensions::latency::PluginLatency;
use clack_extensions::params::{ParamInfoBuffer, ParamInfoFlags, PluginParams};
use mut_core::analysis::Rng;
use mut_core::events::TimedEvent;
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::state::{state_from_bytes, state_to_bytes};
use std::path::{Path, PathBuf};
use vst3::Steinberg::Vst::*;
use vst3::Steinberg::*;

const FS: f64 = 48_000.0;
const FRAMES: usize = 48_000;
/// Not a multiple of the hop (512): hops fall at changing places in the blocks.
const BLOCK: usize = 480;
/// Frames processed after a second state is loaded into the running instance.
const AFTER_RELOAD: usize = 12_000;
/// Where the first impulse of the test input is.
const IMPULSE_AT: usize = 100;

/// The patch both formats start from, loaded through the plugin's own state
/// call: every operator is on.
fn start_patch() -> Res<Patch> {
    Ok(mut_core::presets::find("Alien Orchestra").ok_or("the factory preset Alien Orchestra is missing")?.patch())
}

/// The patch loaded into the running instance after the performance.
fn second_patch() -> Res<Patch> {
    Ok(mut_core::presets::find("Percussive Ruin").ok_or("the factory preset Percussive Ruin is missing")?.patch())
}

/// Impulses and noise, different left and right: a single-sample impulse
/// early on each side, bursts of noise, a second impulse.
fn test_input(frames: usize) -> (Vec<f32>, Vec<f32>) {
    let (mut l, mut r) = (vec![0.0f32; frames], vec![0.0f32; frames]);
    let mut rng = Rng::new(21);
    for i in 4_800..frames {
        // Bursts of 0.3 s with gaps of 0.1 s.
        if (i - 4_800) % 19_200 < 14_400 {
            l[i] = (0.25 * rng.bipolar()) as f32;
            r[i] = (0.25 * rng.bipolar()) as f32;
        }
    }
    l[IMPULSE_AT] = 0.5;
    if frames > 30_000 {
        r[333] = -0.4;
        l[30_000] += 0.5;
        r[30_007] -= 0.5;
    }
    (l, r)
}

/// The timed parameter events of the performance: (frame, parameter, plain
/// value), sorted by frame and then by parameter ID, so that CLAP (which
/// keeps the delivered order) and VST3 (whose adapter merges its queues by
/// offset and ID) hand the engine the same sequence.
fn performance() -> Vec<(u64, P, f64)> {
    let mut t: Vec<(u64, P, f64)> = Vec::new();
    for k in 0..=64u64 {
        // Two sweeps at sample offsets that fall everywhere in the blocks.
        t.push((2_400 + 61 * k, P::WarpMix, k as f64 / 64.0));
        t.push((2_417 + 61 * k, P::Mix, 1.0 - 0.75 * k as f64 / 64.0));
    }
    t.extend([
        // Two parameters on one sample.
        (9_001, P::WarpMode, 1.0),
        (9_001, P::Seed, 777.0),
        // Logarithmic parameters: the normalized form does not carry every plain value exactly.
        (12_007, P::PivotHz, 440.0),
        (12_007, P::EvolutionHz, 1.5),
        (15_011, P::Bypass, 1.0),
        (19_013, P::Bypass, 0.0),
        (22_003, P::Feedback, 0.9),
        (22_003, P::DriftBins, -2.5),
        (26_009, P::WetGainDb, -6.0),
        (30_011, P::Replication, 0.8),
        (30_011, P::IntervalSt, 7.0),
        (33_013, P::Mix, 1.0),
        // The first and the last sample of a block.
        (36_000, P::Erosion, 1.0),
        (36_479, P::Density, 0.2),
        // Out of range: the engine clamps finite values.
        (40_003, P::RadiusBins, 1.0e6),
    ]);
    t.sort_by_key(|e| (e.0, e.1.id()));
    t
}

struct Run {
    /// What the plugin (or the engine) put out.
    left: Vec<f32>,
    right: Vec<f32>,
    /// The events of every block as the engine received them.
    canonical: Vec<Vec<TimedEvent>>,
}

/// Runs `frames` of the test input, from frame `from` of it, through a driver in blocks of [`BLOCK`].
fn play(
    driver: &mut dyn Driver,
    from: usize,
    frames: usize,
    timeline: &[(u64, P, f64)],
    canonical: Option<&[Vec<TimedEvent>]>,
) -> Res<Run> {
    let (in_l, in_r) = test_input(from + frames);
    let (mut left, mut right) = (in_l[from..].to_vec(), in_r[from..].to_vec());
    let mut out = Run { left: Vec::new(), right: Vec::new(), canonical: Vec::new() };
    let mut next = 0;
    for (index, pos) in (0..frames).step_by(BLOCK).enumerate() {
        let len = BLOCK.min(frames - pos);
        let mut events = Vec::new();
        while next < timeline.len() && (timeline[next].0 as usize) < pos + len {
            events.push(TimedEvent::new((timeline[next].0 as usize - pos) as u32, timeline[next].1, timeline[next].2));
            next += 1;
        }
        // The reference engine is fed exactly what the plugin's protocol delivered.
        let events = match canonical {
            Some(c) => c[index].clone(),
            None => events,
        };
        out.canonical.push(driver.canonical(&events));
        driver.process(&mut left[pos..pos + len], &mut right[pos..pos + len], &events)?;
    }
    out.left = left;
    out.right = if driver.channels() == 2 { right } else { Vec::new() };
    Ok(out)
}

fn peak(run: &Run) -> f32 {
    run.left.iter().chain(run.right.iter()).fold(0.0f32, |m, v| m.max(v.abs()))
}

/// Every sample of every channel must have the same bits. Silence is a
/// failure: a placeholder that outputs nothing must not pass.
fn compare(what: &str, got: &Run, want: &Run) -> Res<()> {
    let (got_peak, want_peak) = (peak(got), peak(want));
    if want_peak < 0.01 {
        return Err(format!("{what}: the reference is silent (peak {want_peak})").into());
    }
    if !got.left.iter().chain(got.right.iter()).all(|v| v.is_finite()) {
        return Err(format!("{what}: the plugin put out a non-finite sample").into());
    }
    if got_peak < 0.5 * want_peak {
        return Err(format!("{what}: the plugin's output is silent or far too quiet (peak {got_peak} against {want_peak})").into());
    }
    let mut worst = (0.0f32, 0usize, 0usize);
    let mut different = 0usize;
    for (channel, (a, b)) in [(&got.left, &want.left), (&got.right, &want.right)].into_iter().enumerate() {
        if a.len() != b.len() {
            return Err(format!("{what}: {} frames against {} of the reference", a.len(), b.len()).into());
        }
        for (i, (x, y)) in a.iter().zip(b.iter()).enumerate() {
            if x.to_bits() != y.to_bits() {
                different += 1;
                if (x - y).abs() >= worst.0 {
                    worst = ((x - y).abs(), channel, i);
                }
            }
        }
    }
    if different != 0 {
        return Err(format!(
            "{what}: audio differs from the engine in {different} samples; largest difference {:e} in channel {} at frame {}",
            worst.0, worst.1, worst.2
        )
        .into());
    }
    println!(
        "  ok  {what}: {} frames x {} channel(s), peak {got_peak:.4}, bit-identical to the engine",
        got.left.len(),
        if got.right.is_empty() { 1 } else { 2 }
    );
    Ok(())
}

/// The reference: the engine in this process, fed the canonical events of `got`.
fn reference(patch: &Patch, channels: usize, frames: usize, got: &Run) -> Res<(CoreDriver, Run)> {
    let mut engine = CoreDriver::new(FS, channels, BLOCK, patch, false)?;
    let want = play(&mut engine, 0, frames, &[], Some(&got.canonical))?;
    Ok((engine, want))
}

/// How the protocol changed the values of the performance on their way to the engine.
fn conversion_note(timeline: &[(u64, P, f64)], got: &Run) -> String {
    let delivered: Vec<&TimedEvent> = got.canonical.iter().flatten().collect();
    if delivered.len() != timeline.len() || delivered.iter().zip(timeline).any(|(e, t)| e.id != t.1.id()) {
        return "the delivered events are not the performance in its order".to_owned();
    }
    let mut changed = 0;
    let mut worst = 0.0f64;
    for (e, (_, id, value)) in delivered.iter().zip(timeline) {
        // Clamping an out-of-range value is not a conversion error: the engine does the same.
        let sent = id.desc().sanitize_plain(*value).unwrap_or(*value);
        if e.value.to_bits() != value.to_bits() && e.value.to_bits() != sent.to_bits() {
            changed += 1;
            worst = worst.max(((e.value - sent) / sent.abs().max(1e-300)).abs());
        }
    }
    if changed == 0 {
        "every event value reached the engine exactly as sent".to_owned()
    } else {
        format!(
            "{changed} of {} event values are not exact in normalized form (largest relative change {worst:.1e}); the reference engine was given the values the plugin derives, so no tolerance is applied to the audio",
            timeline.len()
        )
    }
}

fn expect_state(what: &str, bytes: &[u8], patch: &Patch) -> Res<()> {
    let state = state_from_bytes(bytes).map_err(|e| format!("{what}: the saved state is not a valid Mutation state: {e}"))?;
    for d in DESCRIPTORS.iter() {
        let (got, want) = (state.get(d.id), patch.get(d.id));
        if got.to_bits() != want.to_bits() {
            return Err(format!("{what}: saved `{}` is {got}, expected {want}", d.key).into());
        }
    }
    if state_to_bytes(&state) != bytes {
        return Err(format!("{what}: the saved state is not the canonical document").into());
    }
    println!("  ok  {what}: the saved state is the canonical core document with the expected patch");
    Ok(())
}

/// The patch after `events` were applied to `patch` in order.
fn patch_after(patch: &Patch, canonical: &[Vec<TimedEvent>]) -> Patch {
    let mut p = *patch;
    for e in canonical.iter().flatten() {
        if let Some(id) = P::from_id(e.id) {
            p.set(id, e.value);
        }
    }
    p
}

/// A state document cut off in the middle.
const TRUNCATED: &[u8] = b"{\"kind\":\"mutation-state\",\"version\":1,\"params\":{\"warp_mode\":1";

/// The audio checks shared by both formats, on a fresh instance per step:
/// the neutral default with its latency read from the audio, the
/// performance, the state after it, a refused state, a state loaded while
/// running.
fn audio_checks(open: &dyn Fn(Option<&Patch>) -> Res<Box<dyn Driver>>, channels: usize) -> Res<()> {
    let layout = if channels == 2 { "stereo" } else { "mono" };
    // 1. The plugin's own default patch: neutral, the input 2048 frames late.
    let mut plugin = open(None)?;
    let got = play(&mut *plugin, 0, 9_600, &[], None)?;
    let (_, want) = reference(&Patch::default(), channels, 9_600, &got)?;
    compare(&format!("{layout}, default patch (neutral)"), &got, &want)?;
    let latency = mut_core::LATENCY_FRAMES as usize;
    let first = got.left.iter().position(|v| v.abs() > 0.25).ok_or("the impulse did not come out")?;
    if first != IMPULSE_AT + latency || got.left[..first].iter().any(|v| v.abs() > 1e-4) {
        return Err(format!(
            "{layout}: the impulse fed at frame {IMPULSE_AT} came out at frame {first}, expected {} (latency {latency})",
            IMPULSE_AT + latency
        )
        .into());
    }
    println!(
        "  ok  {layout}: the impulse fed at frame {IMPULSE_AT} comes out at frame {first}: the audio is {latency} frames late, as reported"
    );
    let saved = plugin.save_state()?;
    expect_state(&format!("{layout}, a new instance"), &saved, &Patch::default())?;
    drop(plugin);

    // 2. The performance from the start patch.
    let start = start_patch()?;
    let timeline = performance();
    let mut plugin = open(Some(&start))?;
    let got = play(&mut *plugin, 0, FRAMES, &timeline, None)?;
    let (mut engine, want) = reference(&start, channels, FRAMES, &got)?;
    compare(&format!("{layout}, impulses and noise with {} timed parameter events", timeline.len()), &got, &want)?;
    println!("      {}", conversion_note(&timeline, &got));
    let after = patch_after(&start, &got.canonical);
    expect_state(&format!("{layout}, after the performance"), &plugin.save_state()?, &after)?;

    // 3. A corrupt state is refused and changes nothing. (A plugin may log its refusal.)
    if plugin.load_state(TRUNCATED).is_ok() {
        return Err(format!("{layout}: a truncated state document was accepted").into());
    }
    expect_state(&format!("{layout}, after a refused state"), &plugin.save_state()?, &after)?;

    // 4. A state loaded into the running instance: saved back byte for byte, and the audio
    //    continues with the history it had (the engine is given the same patch at the same block).
    let second = second_patch()?;
    let document = state_to_bytes(&second);
    plugin.load_state(&document)?;
    let saved = plugin.save_state()?;
    if saved != document {
        return Err(format!("{layout}: a loaded state was not saved back byte for byte").into());
    }
    println!("  ok  {layout}: a state loaded while running is saved back byte for byte");
    engine.load_state(&document)?;
    let got = play(&mut *plugin, FRAMES, AFTER_RELOAD, &[], None)?;
    let want = play(&mut engine, FRAMES, AFTER_RELOAD, &[], Some(&got.canonical))?;
    compare(&format!("{layout}, continuing after the state load"), &got, &want)?;
    Ok(())
}

// ---- CLAP -------------------------------------------------------------------

fn smoke_clap(path: &Path, version: &str) -> Res<()> {
    let lib = ClapLibrary::load(path)?;
    println!("CLAP  {}", lib.path.display());
    println!("  ok  clap_entry exported and initialised");
    let factory = lib.entry.get_plugin_factory().ok_or("no plugin factory")?;
    let descriptors: Vec<_> = factory.plugin_descriptors().collect();
    let text = |s: Option<&std::ffi::CStr>| s.map(|v| v.to_string_lossy().into_owned()).unwrap_or_default();
    let ids: Vec<String> = descriptors.iter().map(|d| text(d.id())).collect();
    if ids != [mut_core::CLAP_ID] {
        return Err(format!("unexpected plugin IDs {ids:?}, expected [{:?}]", mut_core::CLAP_ID).into());
    }
    let d = &descriptors[0];
    let reported = text(d.version());
    if reported != version {
        return Err(format!("the plugin reports version {reported:?}, expected {version}").into());
    }
    if text(d.name()) != mut_core::PRODUCT_NAME || text(d.vendor()) != mut_core::VENDOR {
        return Err(format!(
            "name {:?} and vendor {:?}, expected {:?} and {:?}",
            text(d.name()),
            text(d.vendor()),
            mut_core::PRODUCT_NAME,
            mut_core::VENDOR
        )
        .into());
    }
    let features: Vec<String> = d.features().map(|f| f.to_string_lossy().into_owned()).collect();
    if !features.iter().any(|f| f == "audio-effect") || features.iter().any(|f| f == "instrument" || f == "note-effect") {
        return Err(format!("not an audio effect: features {features:?}").into());
    }
    println!(
        "  ok  one plugin, id {}, name {}, vendor {}, version {version}, features {features:?}",
        ids[0],
        mut_core::PRODUCT_NAME,
        mut_core::VENDOR
    );

    for channels in [2usize, 1] {
        let mut driver = lib.open(FS, channels, BLOCK, Some(&start_patch()?))?;
        let ports = host::clap_main_ports(&mut driver.plugin)?;
        if ports != (1, 1, channels as u32, channels as u32) {
            return Err(format!("wrong audio ports (inputs, outputs, input channels, output channels) = {ports:?}").into());
        }
        let h = driver.plugin.plugin_handle();
        let latency = h.get_extension::<PluginLatency>().ok_or("no latency extension")?.get(&h);
        if latency != mut_core::LATENCY_FRAMES {
            return Err(format!("the plugin reports a latency of {latency} frames, expected {}", mut_core::LATENCY_FRAMES).into());
        }
        let params = h.get_extension::<PluginParams>().ok_or("no params extension")?;
        if params.count(&h) as usize != PARAM_COUNT {
            return Err(format!("{} parameters, expected {PARAM_COUNT}", params.count(&h)).into());
        }
        let start = start_patch()?;
        for (i, d) in DESCRIPTORS.iter().enumerate() {
            let mut buf = ParamInfoBuffer::new();
            let info = params.get_info(&h, i as u32, &mut buf).ok_or("missing parameter info")?;
            if info.id.get() != d.id.id() || (info.min_value, info.max_value, info.default_value) != (d.min, d.max, d.default) {
                return Err(format!("parameter {i} does not match the schema (`{}`)", d.key).into());
            }
            if !info.flags.contains(ParamInfoFlags::IS_AUTOMATABLE)
                || info.flags.contains(ParamInfoFlags::IS_STEPPED) != d.is_stepped()
                || info.flags.contains(ParamInfoFlags::IS_BYPASS) != (d.id == P::Bypass)
            {
                return Err(format!("parameter `{}` has the wrong flags ({:?})", d.key, info.flags).into());
            }
            let value = params.get_value(&h, info.id).ok_or("a parameter without a value")?;
            if value.to_bits() != start.get(d.id).to_bits() {
                return Err(format!("parameter `{}` reads {value} after loading a state with {}", d.key, start.get(d.id)).into());
            }
        }
        let tail = driver.tail().ok_or("no tail extension")?;
        if tail == u32::MAX || tail == 0 {
            return Err(format!("the plugin reports a tail of {tail} frames before any audio: expected a finite, conservative tail").into());
        }
        println!(
            "  ok  {}: one audio input and one audio output of {channels} channel(s), {PARAM_COUNT} schema parameters (plain values, bypass flagged), latency {latency} frames, tail {tail} frames",
            if channels == 2 { "stereo" } else { "mono" }
        );
        drop(driver);
        audio_checks(&|patch| Ok(Box::new(lib.open(FS, channels, BLOCK, patch)?)), channels)?;
    }
    Ok(())
}

// ---- VST3 -------------------------------------------------------------------

fn text(buf: &[std::ffi::c_char]) -> String {
    buf.iter().take_while(|c| **c != 0).map(|c| *c as u8 as char).collect()
}

fn smoke_vst3(path: &Path, version: &str) -> Res<()> {
    let lib = Vst3Library::load(path)?;
    println!("VST3  {}", lib.path.display());
    println!(
        "  ok  {} exported, the module initialised, GetPluginFactory returned a factory",
        if cfg!(windows) { "InitDll / ExitDll" } else { "ModuleEntry / ModuleExit" }
    );
    // SAFETY: documented factory calls with valid pointers to live locals.
    unsafe {
        let factory = &lib.module.factory;
        if factory.countClasses() != 2 {
            return Err(format!("{} classes, expected two (processor and controller)", factory.countClasses()).into());
        }
        let mut info: PClassInfo = std::mem::zeroed();
        factory.getClassInfo(0, &mut info);
        if info.cid != host::processor_cid() {
            return Err("processor class ID differs from the recorded constant".into());
        }
        factory.getClassInfo(1, &mut info);
        if info.cid != host::controller_cid() {
            return Err("controller class ID differs from the recorded constant".into());
        }
        let mut vendor: PFactoryInfo = std::mem::zeroed();
        if factory.getFactoryInfo(&mut vendor) != kResultOk || text(&vendor.vendor) != mut_core::VENDOR {
            return Err(format!("the factory names the vendor {:?}, expected {:?}", text(&vendor.vendor), mut_core::VENDOR).into());
        }
        let factory2 = factory.cast::<IPluginFactory2>().ok_or("no IPluginFactory2")?;
        let mut categories = String::new();
        for index in 0..2 {
            let mut info2: PClassInfo2 = std::mem::zeroed();
            if factory2.getClassInfo2(index, &mut info2) != kResultOk {
                return Err("getClassInfo2 failed".into());
            }
            if text(&info2.version) != version {
                return Err(format!("class {index} reports version {:?}, expected {version}", text(&info2.version)).into());
            }
            if index == 0 {
                categories = text(&info2.subCategories);
                if text(&info2.name) != mut_core::PRODUCT_NAME {
                    return Err(
                        format!("the processor class is called {:?}, expected {:?}", text(&info2.name), mut_core::PRODUCT_NAME).into()
                    );
                }
                if !categories.split('|').any(|c| c == "Fx") || categories.contains("Instrument") {
                    return Err(format!("not an effect: sub-categories {categories:?}").into());
                }
            }
        }
        println!(
            "  ok  2 classes with the recorded class IDs, name {}, vendor {}, version {version}, sub-categories {categories}",
            mut_core::PRODUCT_NAME,
            mut_core::VENDOR
        );

        let instance = lib.instantiate()?;
        let (audio, event) = (MediaTypes_::kAudio as i32, MediaTypes_::kEvent as i32);
        let (input, output) = (BusDirections_::kInput as i32, BusDirections_::kOutput as i32);
        let buses = (
            instance.component.getBusCount(audio, input),
            instance.component.getBusCount(audio, output),
            instance.component.getBusCount(event, input),
            instance.component.getBusCount(event, output),
        );
        if buses != (1, 1, 0, 0) {
            return Err(format!("wrong buses (audio in, audio out, event in, event out) = {buses:?}, expected (1, 1, 0, 0)").into());
        }
        if !instance.accepts(2, 2) || !instance.accepts(1, 1) {
            return Err("stereo-to-stereo and mono-to-mono must both be accepted".into());
        }
        if instance.accepts(1, 2) || instance.accepts(2, 1) {
            return Err("a layout with different input and output channel counts was accepted".into());
        }
        if instance.processor.canProcessSampleSize(SymbolicSampleSizes_::kSample32 as i32) != kResultTrue {
            return Err("32-bit processing is refused".into());
        }
        if instance.processor.canProcessSampleSize(SymbolicSampleSizes_::kSample64 as i32) == kResultTrue {
            return Err("64-bit processing is offered, which the contract does not include".into());
        }
        let count = instance.controller.getParameterCount();
        if count as usize != PARAM_COUNT {
            return Err(format!("{count} parameters, expected {PARAM_COUNT}").into());
        }
        for (i, d) in DESCRIPTORS.iter().enumerate() {
            let mut info: ParameterInfo = std::mem::zeroed();
            if instance.controller.getParameterInfo(i as i32, &mut info) != kResultOk {
                return Err(format!("no info for parameter {i}").into());
            }
            let flags = info.flags as i32;
            let (automate, bypass) =
                (ParameterInfo_::ParameterFlags_::kCanAutomate as i32, ParameterInfo_::ParameterFlags_::kIsBypass as i32);
            if info.id != d.id.id()
                || info.stepCount != d.step_count() as i32
                || (info.defaultNormalizedValue - d.default_normalized()).abs() > 1e-12
                || flags & automate == 0
                || (flags & bypass != 0) != (d.id == P::Bypass)
            {
                return Err(format!(
                    "parameter {i} does not match the schema (`{}`): id {}, {} steps, default {}, flags {flags:#x}",
                    d.key, info.id, info.stepCount, info.defaultNormalizedValue
                )
                .into());
            }
        }
        let latency = instance.processor.getLatencySamples();
        if latency != mut_core::LATENCY_FRAMES {
            return Err(format!("the processor reports a latency of {latency} samples, expected {}", mut_core::LATENCY_FRAMES).into());
        }
        let tail = instance.processor.getTailSamples();
        if tail == kInfiniteTail || tail == kNoTail {
            return Err(format!("the processor reports a tail of {tail} samples: expected a finite, conservative tail").into());
        }
        // The controller follows a state given to the processor.
        let start = start_patch()?;
        instance.set_state(&state_to_bytes(&start))?;
        for d in DESCRIPTORS.iter() {
            let shown = instance.controller.getParamNormalized(d.id.id());
            if (shown - d.to_normalized(start.get(d.id))).abs() > 1e-9 {
                return Err(
                    format!("the controller shows `{}` at {shown} (normalized) after a state with {}", d.key, start.get(d.id)).into()
                );
            }
        }
        println!(
            "  ok  one audio input and one audio output, no event buses, stereo and mono accepted and mixed layouts refused, 32-bit only, {PARAM_COUNT} schema parameters (bypass flagged), latency {latency} samples, tail {tail} samples, the controller follows the processor's state"
        );
    }
    for channels in [2usize, 1] {
        audio_checks(&|patch| Ok(Box::new(lib.open(FS, channels, BLOCK, patch)?)), channels)?;
    }
    Ok(())
}

/// Exit codes (see the module documentation).
pub const EXIT_USAGE: i32 = 2;
pub const EXIT_PACKAGE: i32 = 3;
pub const EXIT_CLAP: i32 = 4;
pub const EXIT_VST3: i32 = 5;

/// Runs the smoke test. `Err` carries the exit code that names the stage
/// that failed and the message.
pub fn smoke(args: &Args) -> Result<(), (i32, String)> {
    let at = |code: i32| move |e: Box<dyn std::error::Error>| (code, e.to_string());
    args.check(&["--package", "--clap", "--vst3", "--expect-version"], &[]).map_err(at(EXIT_USAGE))?;
    let package = args.get("--package").map(PathBuf::from);
    let clap = args.get("--clap").map(PathBuf::from).or_else(|| package.as_ref().map(|p| p.join(CLAP_NAME)));
    let vst3 = args.get("--vst3").map(PathBuf::from).or_else(|| package.as_ref().map(|p| p.join(VST3_NAME)));
    if clap.is_none() && vst3.is_none() {
        return Err((EXIT_USAGE, "give --package <dir>, or --clap <file> and/or --vst3 <bundle or file>".into()));
    }
    // The version the binaries must report: the release version when given,
    // otherwise the version of this workspace.
    let version = args.get("--expect-version").unwrap_or(mut_core::VERSION);
    if let Some(dir) = &package {
        let plat = package::platform(None).map_err(at(EXIT_PACKAGE))?;
        package::verify(dir, &plat).map_err(at(EXIT_PACKAGE))?;
        // The folder's own name, whatever form the path was given in.
        let name = dir.canonicalize().ok().and_then(|d| d.file_name().map(|n| n.to_string_lossy().into_owned())).unwrap_or_default();
        let expected = package::package_name(version, plat.os);
        if name != expected {
            return Err((EXIT_PACKAGE, format!("the package directory is called `{name}`, expected `{expected}`")));
        }
        println!("PACKAGE {}\n  ok  exactly the payload, every checksum matches, named for version {version}", dir.display());
    }
    if let Some(p) = clap {
        smoke_clap(&p, version).map_err(at(EXIT_CLAP))?;
    }
    if let Some(p) = vst3 {
        smoke_vst3(&p, version).map_err(at(EXIT_VST3))?;
    }
    println!("ABI smoke test passed");
    Ok(())
}

/// The `abi-smoke` command: prints the failure and exits with its code.
pub fn run(args: &Args) -> Res<()> {
    if let Err((code, message)) = smoke(args) {
        eprintln!("xtask abi-smoke: {message}");
        std::process::exit(code);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The performance is what the smoke test claims: sorted the way both
    /// protocols deliver it, inside the render, covering block edges, a
    /// shared sample, logarithmic and stepped parameters and bypass.
    #[test]
    fn the_performance_is_well_formed() {
        let t = performance();
        assert!(t.windows(2).all(|w| (w[0].0, w[0].1.id()) <= (w[1].0, w[1].1.id())), "sorted by frame, then parameter");
        assert!(t.iter().all(|e| (e.0 as usize) < FRAMES && e.2.is_finite()));
        assert!(
            t.iter().any(|e| e.0 as usize % BLOCK == 0) && t.iter().any(|e| e.0 as usize % BLOCK == BLOCK - 1),
            "first and last sample of a block"
        );
        assert!(t.windows(2).any(|w| w[0].0 == w[1].0 && w[0].1 != w[1].1), "two parameters on one sample");
        for id in [P::WarpMode, P::Seed, P::Bypass, P::PivotHz, P::EvolutionHz, P::Mix, P::Feedback] {
            assert!(t.iter().any(|e| e.1 == id), "{} is not automated", id.desc().key);
        }
        assert_eq!(FRAMES % BLOCK, 0);
        assert_ne!(BLOCK % mut_core::HOP, 0);
    }

    /// The reference path alone: the engine run through the same code as a
    /// plugin compares equal to itself, is not silent, ends in the expected
    /// patch, and a single changed bit or a silent output is caught.
    #[test]
    fn the_comparison_catches_a_single_bit_and_silence() {
        for channels in [1usize, 2] {
            let start = start_patch().unwrap();
            let timeline = performance();
            let mut a = CoreDriver::new(FS, channels, BLOCK, &start, false).unwrap();
            let got = play(&mut a, 0, FRAMES, &timeline, None).unwrap();
            let (_, want) = reference(&start, channels, FRAMES, &got).unwrap();
            compare("engine against engine", &got, &want).unwrap();
            assert_eq!(got.right.is_empty(), channels == 1);
            let after = patch_after(&start, &got.canonical);
            assert_eq!((after.get(P::WarpMode), after.get(P::Seed), after.get(P::Mix), after.get(P::RadiusBins)), (1.0, 777.0, 1.0, 12.0));
            expect_state("engine", &a.save_state().unwrap(), &after).unwrap();
            assert!(expect_state("engine", &a.save_state().unwrap(), &start).is_err());
            let mut flipped = Run { left: got.left.clone(), right: got.right.clone(), canonical: Vec::new() };
            let at = flipped.left.iter().position(|v| *v != 0.0).unwrap();
            flipped.left[at] = f32::from_bits(flipped.left[at].to_bits() ^ 1);
            assert!(compare("one bit", &flipped, &want).unwrap_err().to_string().contains("differs from the engine in 1 samples"));
            let silent = Run { left: vec![0.0; FRAMES], right: vec![0.0; got.right.len()], canonical: Vec::new() };
            assert!(compare("no output", &silent, &want).unwrap_err().to_string().contains("silent or far too quiet"));
            assert!(compare("no reference", &got, &silent).unwrap_err().to_string().contains("the reference is silent"));
            assert_eq!(conversion_note(&timeline, &got), "every event value reached the engine exactly as sent");
        }
        assert!(state_from_bytes(TRUNCATED).is_err());
        assert_ne!(start_patch().unwrap(), second_patch().unwrap());
    }

    /// The normalized round trip the VST3 path applies is the schema's own
    /// and is exact for linear and stepped values of the performance.
    #[test]
    fn the_normalized_round_trip_is_reported_not_hidden() {
        for (_, id, value) in performance() {
            let through = host::through_normalized(id.id(), value);
            let d = id.desc();
            assert_eq!(through, d.to_plain(d.to_normalized(value)));
            assert!(
                (through - d.sanitize_plain(value).unwrap()).abs() <= 1e-9 * d.max.abs().max(1.0),
                "{}: {value} became {through}",
                d.key
            );
        }
        assert_eq!(host::through_normalized(9999, 0.25), 0.25, "an unknown ID is passed through");
    }

    #[test]
    fn bad_arguments_have_their_own_exit_code() {
        assert_eq!(smoke(&Args(vec![])).unwrap_err().0, EXIT_USAGE);
        assert_eq!(smoke(&Args(vec!["--bogus".into()])).unwrap_err().0, EXIT_USAGE);
        let missing = std::env::temp_dir().join(format!("mut-no-such-package-{}", std::process::id()));
        assert_eq!(smoke(&Args(vec!["--package".into(), missing.to_string_lossy().into_owned()])).unwrap_err().0, EXIT_PACKAGE);
        assert_eq!(smoke(&Args(vec!["--clap".into(), missing.to_string_lossy().into_owned()])).unwrap_err().0, EXIT_CLAP);
        assert_eq!(smoke(&Args(vec!["--vst3".into(), missing.to_string_lossy().into_owned()])).unwrap_err().0, EXIT_VST3);
    }
}
