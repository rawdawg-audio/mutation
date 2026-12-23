//! MUT-09 (and the ABI side of MUT-05, MUT-06 and MUT-07): the built plugin
//! library is loaded with `dlopen` through its real `clap_entry` and driven
//! by a small host (clack-host, in `common`). Nothing here calls the engine
//! directly except to compute the expected output.
#![allow(clippy::unnecessary_mut_passed)] // host extension wrappers differ in which calls take `&mut`

mod common;

use clack_extensions::audio_ports::{AudioPortFlags, AudioPortInfoBuffer, AudioPortType, PluginAudioPorts};
use clack_extensions::audio_ports_config::{AudioPortsConfigBuffer, PluginAudioPortsConfig, PluginAudioPortsConfigInfo};
use clack_extensions::gui::PluginGui;
use clack_extensions::latency::PluginLatency;
use clack_extensions::note_ports::PluginNotePorts;
use clack_extensions::params::{ParamInfoBuffer, ParamInfoFlags, PluginParams};
use clack_extensions::state::PluginState;
use clack_extensions::tail::{PluginTail, TailLength};
use clack_extensions::timer::PluginTimer;
use clack_host::events::event_types::{MidiEvent, NoteOnEvent, ParamGestureBeginEvent, ParamModEvent};
use clack_host::events::io::{EventBuffer, InputEventBuffer};
use clack_host::events::{Event, Pckn, UnknownEvent};
use clack_host::prelude::*;
use clack_host::utils::ClapId;
use common::*;
use mut_core::analysis::Rng;
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS, PARAM_COUNT};
use mut_core::presets::FACTORY;
use mut_core::state::{state_from_bytes, state_to_bytes};
use mut_core::{AudioBlock, TimedEvent, MAX_EVENTS};
use std::ffi::CString;

#[path = "../../../test-support/alloc_guard.rs"]
mod alloc_guard;

#[global_allocator]
static ALLOC: alloc_guard::Counting = alloc_guard::Counting;

/// The patch a stream of events leaves behind.
fn after(patch: &Patch, events: &[Ev]) -> Patch {
    let mut p = *patch;
    for e in events {
        if let Some(id) = P::from_id(e.id) {
            p.set(id, e.value);
        }
    }
    p
}

/// A started instance of the shared library with `patch` loaded.
fn playing(entry: &PluginEntry, channels: usize, patch: &Patch, max: u32) -> (Instance, StartedPluginAudioProcessor<TestHost>) {
    let mut inst = instantiate(entry);
    assert!(select_channels(&mut inst, channels));
    set_patch(&mut inst, patch);
    let proc_ = start(&mut inst, max);
    (inst, proc_)
}

/// `Sleep` and the constant mask are promises about samples: a block whose
/// output is marked constant is exact silence made from exact silence, and
/// from the end of a call that reported `Sleep` until the input or an event
/// changes something, every sample the host would not have asked for is
/// exactly zero.
fn promises_hold(input: &Channels, out: &Channels, back: &Returned, events: &[Ev]) {
    let frames = out[0].len();
    let channels = out.len();
    let all = (1u64 << channels) - 1;
    for (i, (pos, status)) in back.statuses.iter().enumerate() {
        let end = back.statuses.get(i + 1).map_or(frames, |s| s.0);
        let zero = |audio: &Channels, from: usize, to: usize| audio.iter().all(|c| c[from..to].iter().all(|v| *v == 0.0));
        let mask = back.masks[i];
        assert!(mask == 0 || mask == all, "block at {pos}: constant mask {mask:#b} names channels the port does not have, or only some");
        if mask != 0 {
            assert!(zero(out, *pos, end) && zero(input, *pos, end), "block at {pos}: marked constant, but it is not silence from silence");
        }
        if *status == ProcessStatus::Sleep {
            assert_eq!(mask, all, "block at {pos}: Sleep without a silent block");
            // What follows, up to the next thing that would wake the plugin.
            let next_event = events.iter().map(|e| e.at).find(|at| *at >= end).unwrap_or(frames);
            let next_input = (end..frames).find(|i| input.iter().any(|c| c[*i] != 0.0)).unwrap_or(frames);
            let until = next_event.min(next_input);
            assert!(zero(out, end, until), "the call at frame {pos} reported Sleep, but frames {end}..{until} are not silent");
        }
    }
}

// ---- Tests ----------------------------------------------------------------

#[test]
fn entry_factory_and_descriptor_have_the_stable_effect_identity() {
    let entry = load_entry();
    let factory = entry.get_plugin_factory().expect("plugin factory");
    let descriptors: Vec<_> = factory.plugin_descriptors().collect();
    assert_eq!(descriptors.len(), 1, "exactly one plugin in the bundle");
    let d = &descriptors[0];
    assert_eq!(d.id().unwrap().to_str().unwrap(), "com.leo-aa88.mutation");
    assert_eq!(d.id().unwrap().to_str().unwrap(), mut_core::CLAP_ID);
    assert_eq!(d.name().unwrap().to_str().unwrap(), "Mutation");
    assert_eq!(d.vendor().unwrap().to_str().unwrap(), "leo-aa88");
    assert_eq!(d.version().unwrap().to_str().unwrap(), mut_core::VERSION);
    assert_eq!(d.version().unwrap().to_str().unwrap(), env!("CARGO_PKG_VERSION"));
    assert_eq!(d.url().unwrap().to_str().unwrap(), "https://github.com/rawdawg-audio/mutation");
    assert_eq!(d.description().unwrap().to_str().unwrap(), mut_core::DESCRIPTION);
    let features: Vec<String> = d.features().map(|f| f.to_str().unwrap().to_owned()).collect();
    for f in ["audio-effect", "stereo", "mono"] {
        assert!(features.iter().any(|x| x == f), "missing feature {f}: {features:?}");
    }
    assert!(
        !features.iter().any(|x| x == "instrument" || x == "synthesizer" || x == "note-effect"),
        "an audio effect, not an instrument: {features:?}"
    );
    // Not a sibling's identity.
    for other in ["com.leo-aa88.attractor", "com.leo-aa88.mandelbrot", "com.leo-aa88.event-horizon"] {
        assert_ne!(mut_core::CLAP_ID, other);
        // A sibling's ID is refused by the factory.
        let info = HostInfo::new("h", "v", "https://example.invalid", "0").unwrap();
        let wrong = CString::new(other).unwrap();
        let main = std::thread::current().id();
        assert!(PluginInstance::<TestHost>::new(
            |_| HostShared(Default::default()),
            move |_| HostMain(Default::default(), main),
            &entry,
            &wrong,
            &info
        )
        .is_err());
    }
    assert!(!mut_core::CLAP_ID.contains("rawdawg"));
}

#[test]
fn ports_configurations_latency_tail_and_parameters_match_the_schema() {
    let entry = load_entry();
    let mut inst = instantiate(&entry);
    let mut handle = inst.plugin.plugin_handle();
    // An effect: no note ports at all; the extensions it has are the ones it implements.
    assert!(handle.get_extension::<PluginNotePorts>().is_none(), "no note ports, no MIDI");
    assert!(handle.get_extension::<PluginState>().is_some() && handle.get_extension::<PluginGui>().is_some());
    assert!(handle.get_extension::<PluginTimer>().is_some());

    // One main input and one main output of the same shape, 32-bit only, usable in place.
    let ports = handle.get_extension::<PluginAudioPorts>().expect("audio-ports extension");
    let check_ports = |handle: &mut PluginMainThreadHandle, channels: u32| {
        for is_input in [true, false] {
            assert_eq!(ports.count(handle, is_input), 1);
            let mut buf = AudioPortInfoBuffer::new();
            let info = ports.get(handle, 0, is_input, &mut buf).expect("port info");
            assert_eq!(info.channel_count, channels);
            assert!(info.flags.contains(AudioPortFlags::IS_MAIN));
            assert!(!info.flags.contains(AudioPortFlags::SUPPORTS_64BITS), "32-bit float only; 64-bit buffers are not advertised");
            assert_eq!(info.port_type, Some(if channels == 1 { AudioPortType::MONO } else { AudioPortType::STEREO }));
            assert_eq!(info.in_place_pair, Some(ClapId::new(0)), "input and output may share their buffers");
            assert_eq!(info.id, ClapId::new(0));
            assert!(ports.get(handle, 1, is_input, &mut buf).is_none());
        }
    };
    check_ports(&mut handle, 2);

    // Two configurations: stereo to stereo (the default) and mono to mono.
    let configs = handle.get_extension::<PluginAudioPortsConfig>().expect("audio-ports-config extension");
    let config_info = handle.get_extension::<PluginAudioPortsConfigInfo>().expect("audio-ports-config-info extension");
    assert_eq!(configs.count(&mut handle), 2);
    for (index, id, name, channels) in [(0u32, 2u32, "Stereo", 2u32), (1, 1, "Mono", 1)] {
        let mut buf = AudioPortsConfigBuffer::new();
        let c = configs.get(&mut handle, index, &mut buf).expect("configuration");
        assert_eq!((c.id, std::str::from_utf8(c.name).unwrap().trim_end_matches('\0')), (ClapId::new(id), name));
        assert_eq!((c.input_port_count, c.output_port_count), (1, 1));
        let port_type = Some(if channels == 1 { AudioPortType::MONO } else { AudioPortType::STEREO });
        for main in [c.main_input.expect("main input"), c.main_output.expect("main output")] {
            assert_eq!((main.channel_count, main.port_type), (channels, port_type));
        }
        for is_input in [true, false] {
            let mut buf = AudioPortInfoBuffer::new();
            let port = config_info.get(&mut handle, ClapId::new(id), 0, is_input, &mut buf).expect("port of a configuration");
            assert_eq!((port.channel_count, port.port_type), (channels, port_type));
            assert!(config_info.get(&mut handle, ClapId::new(id), 1, is_input, &mut buf).is_none());
        }
    }
    let mut buf = AudioPortsConfigBuffer::new();
    assert!(configs.get(&mut handle, 2, &mut buf).is_none());
    let mut buf = AudioPortInfoBuffer::new();
    assert!(config_info.get(&mut handle, ClapId::new(3), 0, true, &mut buf).is_none());
    assert_eq!(config_info.current_config(&mut handle), Some(ClapId::new(2)));
    assert!(configs.select(&mut handle, ClapId::new(7)).is_err(), "an unknown configuration is refused");
    assert_eq!(config_info.current_config(&mut handle), Some(ClapId::new(2)));
    assert!(configs.select(&mut handle, ClapId::new(1)).is_ok());
    assert_eq!(config_info.current_config(&mut handle), Some(ClapId::new(1)));
    check_ports(&mut handle, 1);
    assert!(configs.select(&mut handle, ClapId::new(2)).is_ok());
    check_ports(&mut handle, 2);

    // The FFT size, declared before and (below) after activation.
    assert_eq!(handle.get_extension::<PluginLatency>().expect("latency extension").get(&mut handle), 2048);
    assert_eq!(mut_core::LATENCY_FRAMES, 2048);

    let params = handle.get_extension::<PluginParams>().expect("params extension");
    assert_eq!(params.count(&mut handle) as usize, PARAM_COUNT);
    assert_eq!(PARAM_COUNT, 19);
    for (i, d) in DESCRIPTORS.iter().enumerate() {
        let mut buf = ParamInfoBuffer::new();
        let info = params.get_info(&mut handle, i as u32, &mut buf).expect("param info");
        assert_eq!(info.id.get(), d.id.id(), "{}", d.key);
        assert_eq!(info.id.get(), 100 + i as u32);
        assert_eq!(std::str::from_utf8(info.name).unwrap().trim_end_matches('\0'), d.name);
        assert!(!std::str::from_utf8(info.module).unwrap().trim_end_matches('\0').is_empty(), "{}: a module path", d.key);
        assert_eq!((info.min_value, info.max_value, info.default_value), (d.min, d.max, d.default), "{}", d.key);
        assert!(info.flags.contains(ParamInfoFlags::IS_AUTOMATABLE), "{}", d.key);
        let stepped = matches!(d.id, P::WarpMode | P::Seed | P::Bypass);
        assert_eq!(info.flags.contains(ParamInfoFlags::IS_STEPPED), stepped, "{}: stepped flag", d.key);
        assert_eq!(info.flags.contains(ParamInfoFlags::IS_ENUM), d.id == P::WarpMode, "{}: the one choice among names", d.key);
        assert_eq!(info.flags.contains(ParamInfoFlags::IS_BYPASS), d.id == P::Bypass, "{}: the bypass flag", d.key);
        assert!(!info.flags.intersects(ParamInfoFlags::IS_READONLY | ParamInfoFlags::IS_HIDDEN | ParamInfoFlags::IS_PERIODIC));
        // No modulation and no per-note automation is advertised.
        assert!(!info.flags.intersects(
            ParamInfoFlags::IS_MODULATABLE
                | ParamInfoFlags::IS_MODULATABLE_PER_NOTE_ID
                | ParamInfoFlags::IS_AUTOMATABLE_PER_NOTE_ID
                | ParamInfoFlags::IS_AUTOMATABLE_PER_KEY
                | ParamInfoFlags::IS_AUTOMATABLE_PER_CHANNEL
                | ParamInfoFlags::IS_AUTOMATABLE_PER_PORT
        ));
        assert_eq!(params.get_value(&mut handle, info.id), Some(d.default), "{}", d.key);
        // Text both ways, over the whole range.
        let mut text = [0u8; 128];
        for k in 0..=8 {
            let v = d.to_plain(k as f64 / 8.0);
            let shown = params.value_to_text(&mut handle, info.id, v, &mut text).expect("value_to_text");
            let shown = std::str::from_utf8(shown).unwrap().to_owned();
            assert_eq!(shown, d.format_plain(v), "{}", d.key);
            let back = params.text_to_value(&mut handle, info.id, &CString::new(shown.clone()).unwrap()).expect("text_to_value");
            assert_eq!(Some(back), d.parse_plain(&shown), "{} {shown}", d.key);
            assert!((back - v).abs() <= (d.max - d.min) * 0.01, "{} {shown} -> {back}", d.key);
        }
        assert!(params.value_to_text(&mut handle, info.id, f64::NAN, &mut text).is_err());
        assert!(params.text_to_value(&mut handle, info.id, c"not a value").is_none());
    }
    // The names a host shows for the choice and the switch.
    let mut text = [0u8; 128];
    let shown = params.value_to_text(&mut handle, ClapId::new(P::WarpMode.id()), 2.0, &mut text).unwrap();
    assert_eq!(std::str::from_utf8(shown).unwrap(), "Mirror");
    assert_eq!(params.text_to_value(&mut handle, ClapId::new(P::WarpMode.id()), c"Translate"), Some(1.0));
    let shown = params.value_to_text(&mut handle, ClapId::new(P::Bypass.id()), 1.0, &mut text).unwrap();
    assert_eq!(std::str::from_utf8(shown).unwrap(), "On");
    let mut buf = ParamInfoBuffer::new();
    assert!(params.get_info(&mut handle, PARAM_COUNT as u32, &mut buf).is_none());
    assert_eq!(params.get_value(&mut handle, ClapId::new(999)), None);
    assert_eq!(params.get_value(&mut handle, ClapId::new(1)), None);

    // Activated: the same latency at another rate, whatever the patch, Mix or Bypass; a finite
    // conservative tail; and the port configuration can no longer be changed.
    set_patch(&mut inst, &worst().with(P::Mix, 0.0).with(P::Bypass, 1.0));
    let mut proc_ = start_at(&mut inst, 96_000.0, 256);
    let mut handle = inst.plugin.plugin_handle();
    assert_eq!(handle.get_extension::<PluginLatency>().unwrap().get(&mut handle), 2048);
    assert!(configs.select(&mut handle, ClapId::new(1)).is_err(), "the configuration is fixed while active");
    assert_eq!(config_info.current_config(&mut handle), Some(ClapId::new(2)));
    {
        let mut audio = proc_.plugin_handle();
        let tail = audio.get_extension::<PluginTail>().expect("tail extension").get(&mut audio);
        assert_eq!(tail, TailLength::Finite(512 * 512 + 3 * 2048));
        assert_eq!(tail, TailLength::Finite(mut_core::TAIL_FRAMES));
    }
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn audio_and_dense_automation_match_the_engine_in_every_layout_rate_and_block_size() {
    let entry = load_entry();
    let frames = 12_000;
    for channels in [2usize, 1] {
        let input = test_input(channels, frames);
        let dense = dense_automation(frames, 7 + channels as u64);
        assert!(dense.len() > 3_000, "the automation is dense: {} events", dense.len());
        let scenarios: [(&str, Patch, &[Ev]); 2] = [("neutral", Patch::default(), &[]), ("worst stack, dense automation", worst(), &dense)];
        for (name, patch, events) in scenarios {
            let expected = reference(&patch, &input, events);
            assert!(peak(&expected) > 0.05, "{name}: the reference really sounds: {}", peak(&expected));
            // The first frame's reconstruction starts 512 frames in; a neutral one holds nothing but
            // rounding residue until the latency has passed.
            assert!(expected.iter().all(|c| c[..512].iter().all(|v| *v == 0.0)), "{name}: nothing before the first frame");
            if name == "neutral" {
                assert!(expected.iter().all(|c| c[..2048].iter().all(|v| v.abs() < 1e-9)), "nothing before the latency has passed");
            }
            // Announced blocks of 1024 frames; the 8192 below is more than that.
            let partitions: [&[usize]; 9] =
                [&[1], &[7], &[64], &[127], &[256], &[511], &[1024], &[8192], &[1, 5, 64, 3, 480, 2, 31, 1000, 2048]];
            for blocks in partitions {
                for wiring in [Wiring::Separate, Wiring::InPlace] {
                    // One-sample blocks once per scenario are enough.
                    if blocks == [1] && wiring == Wiring::Separate {
                        continue;
                    }
                    let (mut inst, mut proc_) = playing(&entry, channels, &patch, 1024);
                    let (out, back) = run(&mut proc_, &input, events, blocks, wiring);
                    assert!(
                        bit_equal(&out, &expected),
                        "{channels} ch, {name}, blocks {blocks:?}, {wiring:?}: the CLAP binary is not bit-identical to the engine (first difference {:?})",
                        first_difference(&out, &expected)
                    );
                    assert!(back.values.is_empty() && back.gestures.is_empty(), "host automation must not be echoed back");
                    assert!(back.statuses.iter().all(|s| s.1 == ProcessStatus::Continue), "sound in, no sleep");
                    assert!(back.masks.iter().all(|m| *m == 0), "sound out, nothing constant");
                    // The host reads back the last value of everything it automated.
                    assert_eq!(values_of(&mut inst), after(&patch, events), "{name}, blocks {blocks:?}");
                    inst.plugin.deactivate(proc_.stop_processing());
                }
            }
        }
    }
    // Other rates: the engine prepared for that rate, the same events.
    for rate in [44_100.0, 96_000.0] {
        let input = test_input(2, frames);
        let events = dense_automation(frames, 3);
        let expected = reference_at(rate, &worst(), &input, &events);
        let mut inst = instantiate(&entry);
        set_patch(&mut inst, &worst());
        let mut proc_ = start_at(&mut inst, rate, 512);
        let (out, _) = run(&mut proc_, &input, &events, &[480, 37], Wiring::InPlace);
        assert!(bit_equal(&out, &expected), "{rate} Hz: {:?}", first_difference(&out, &expected));
        inst.plugin.deactivate(proc_.stop_processing());
    }
}

#[test]
fn buffers_that_share_memory_are_processed_exactly_or_refused() {
    let entry = load_entry();
    let frames = 20_000;
    let input = test_input(2, frames);
    let events = dense_automation(frames, 21);
    let expected = reference(&worst(), &input, &events);
    // Every way a host may overlap input and output; blocks inside and beyond the adapter's scratch
    // (4096 frames), and beyond the announced 1024.
    for wiring in [Wiring::Swapped, Wiring::HalfShared, Wiring::OutputBelow(1), Wiring::OutputBelow(100), Wiring::OutputBelow(5_000)] {
        for blocks in [&[64usize][..], &[1024], &[4096], &[4097, 9000], &[10_000]] {
            let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
            let (out, _) = run(&mut proc_, &input, &events, blocks, wiring);
            assert!(bit_equal(&out, &expected), "{wiring:?}, blocks {blocks:?}: first difference {:?}", first_difference(&out, &expected));
            assert_eq!(values_of(&mut inst), after(&worst(), &events));
            inst.plugin.deactivate(proc_.stop_processing());
        }
    }
    // Output that starts above its input overwrites input still to come: exact while the whole
    // block fits the scratch...
    for shift in [1usize, 63, 4000] {
        for blocks in [&[64usize][..], &[1000, 4096]] {
            let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
            let (out, _) = run(&mut proc_, &input, &events, blocks, Wiring::OutputAbove(shift));
            assert!(bit_equal(&out, &expected), "output {shift} above, blocks {blocks:?}: {:?}", first_difference(&out, &expected));
            inst.plugin.deactivate(proc_.stop_processing());
        }
    }
    // ...and mono, where in place and shifted are the only ways.
    let mono = test_input(1, frames);
    let mono_expected = reference(&worst(), &mono, &events);
    for wiring in [Wiring::OutputBelow(3), Wiring::OutputAbove(3)] {
        let (mut inst, mut proc_) = playing(&entry, 1, &worst(), 1024);
        let (out, _) = run(&mut proc_, &mono, &events, &[4096, 300], wiring);
        assert!(bit_equal(&out, &mono_expected), "mono, {wiring:?}");
        inst.plugin.deactivate(proc_.stop_processing());
    }
    // No input port: silence in. The plugin still plays what it has: here, the tail of what the
    // first calls took in.
    let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
    let head: Channels = input.iter().map(|c| c[..8_192].to_vec()).collect();
    let (first, _) = run(&mut proc_, &head, &[], &[512], Wiring::Separate);
    let (tail, back) = run(&mut proc_, &silence(2, 8_192), &[], &[512], Wiring::NoInput);
    let mut whole = head.clone();
    whole.iter_mut().for_each(|c| c.extend(std::iter::repeat_n(0.0, 8_192)));
    let want = reference(&worst(), &whole, &[]);
    assert!(first.iter().zip(want.iter()).all(|(a, b)| a[..] == b[..8_192]));
    assert!(tail.iter().zip(want.iter()).all(|(a, b)| a[..] == b[8_192..]), "without an input port the tail still comes out");
    assert!(peak(&tail) > 0.01 && back.statuses.iter().all(|s| s.1 == ProcessStatus::Continue));
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn same_sample_events_keep_their_order_and_the_block_length_is_the_next_blocks_first_sample() {
    let entry = load_entry();
    let frames = 8_192;
    let input = test_input(2, frames);
    // Two values of one parameter on one sample, in both orders: the later one wins, and which
    // one that is can be heard.
    let first_then = [ev(3_000, P::Mix, 0.0), ev(3_000, P::Mix, 1.0), ev(3_000, P::WetGainDb, -36.0), ev(3_000, P::WetGainDb, 6.0)];
    let then_first = [ev(3_000, P::Mix, 1.0), ev(3_000, P::Mix, 0.0), ev(3_000, P::WetGainDb, 6.0), ev(3_000, P::WetGainDb, -36.0)];
    let want_a = reference(&Patch::default(), &input, &first_then);
    let want_b = reference(&Patch::default(), &input, &then_first);
    assert!(!bit_equal(&want_a, &want_b), "the order inside a sample is audible in the reference");
    for (events, want, last) in [(&first_then, &want_a, (1.0, 6.0)), (&then_first, &want_b, (0.0, -36.0))] {
        for blocks in [&[512usize][..], &[3_000, 1], &[3_001]] {
            let (mut inst, mut proc_) = playing(&entry, 2, &Patch::default(), 1024);
            let (out, _) = run(&mut proc_, &input, events, blocks, Wiring::InPlace);
            assert!(bit_equal(&out, want), "blocks {blocks:?}: {:?}", first_difference(&out, want));
            let v = values_of(&mut inst);
            assert_eq!((v.get(P::Mix), v.get(P::WetGainDb)), last, "the host reads back the later value");
            inst.plugin.deactivate(proc_.stop_processing());
        }
    }

    // An event stamped with the block length is the end boundary: it is admitted, published, and
    // takes effect with the first sample of the next block.
    let boundary = [ev(1_024, P::Mix, 0.25), ev(1_024, P::Feedback, 0.9), ev(2_048, P::Bypass, 1.0)];
    let want = reference(&worst(), &input, &boundary);
    let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
    let mut out: Channels = vec![Vec::new(); 2];
    for (k, pos) in (0..frames).step_by(1_024).enumerate() {
        let mut wire = EventBuffer::new();
        match k {
            // Both at time 1024 of the first block of 1024 frames.
            0 => {
                wire.push(&param_event(1_024, P::Mix.id(), 0.25));
                wire.push(&param_event(1_024, P::Feedback.id(), 0.9));
            }
            // Frame 2048: the end of the second block, after an event at its last sample.
            1 => {
                wire.push(&param_event(1_023, 4242, 1.0));
                wire.push(&param_event(1_024, P::Bypass.id(), 1.0));
            }
            _ => {}
        }
        let block: Channels = input.iter().map(|c| c[pos..pos + 1_024].to_vec()).collect();
        let (got, status, _) = call(&mut proc_, &block, Wiring::Separate, &wire, &mut EventBuffer::new());
        assert_eq!(status, Ok(ProcessStatus::Continue));
        out.iter_mut().zip(got.iter()).for_each(|(all, part)| all.extend_from_slice(part));
        if k == 0 {
            let v = values_of(&mut inst);
            assert_eq!((v.get(P::Mix), v.get(P::Feedback)), (0.25, 0.9), "end-boundary events are published with their call");
        }
    }
    assert!(bit_equal(&out, &want), "time == frames_count: {:?}", first_difference(&out, &want));
    assert!(!bit_equal(&want, &reference(&worst(), &input, &[])), "the boundary events are audible");
    // One past the block length is outside it: the set is rejected as a whole.
    let mut wire = EventBuffer::new();
    wire.push(&param_event(0, P::Mix.id(), 1.0));
    wire.push(&param_event(1_025, P::Feedback.id(), 0.1));
    let block: Channels = input.iter().map(|c| c[..1_024].to_vec()).collect();
    let before = values_of(&mut inst);
    let (_, status, _) = call(&mut proc_, &block, Wiring::Separate, &wire, &mut EventBuffer::new());
    assert_eq!(status, Ok(ProcessStatus::Continue));
    assert_eq!(values_of(&mut inst), before, "time == frames_count + 1 rejects the whole set");
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn zero_frame_calls_and_flushes_apply_parameters_only() {
    let entry = load_entry();
    let frames = 6_144;
    let input = test_input(2, frames);
    let head: Channels = input.iter().map(|c| c[..2_048].to_vec()).collect();
    let rest: Channels = input.iter().map(|c| c[2_048..].to_vec()).collect();
    // What every variant must sound like: the values arrive at frame 2048, where the flush happened.
    let flushed = [
        ev(2_048, P::Mix, 0.3),
        ev(2_048, P::Mix, 0.5),         // the later one wins
        ev(2_048, P::WarpMode, 1.6),    // stepped: Mirror
        ev(2_048, P::WetGainDb, 500.0), // clamped: +12 dB
        ev(2_048, P::Diffusion, 0.75),
    ];
    let want = reference(&worst(), &input, &flushed);
    let push_all = |wire: &mut EventBuffer| {
        for e in &flushed {
            wire.push(&param_event(0, e.id, e.value));
        }
        // Other events in a flush are ignored: there are no notes here, and no time passes.
        wire.push(&NoteOnEvent::new(0, Pckn::from_raw(0, 0, 60, 1), 1.0));
        wire.push(&param_event(0, 4242, 1.0));
    };
    let expect_values = |inst: &mut Instance| {
        let v = values_of(inst);
        assert_eq!((v.get(P::Mix), v.get(P::WarpMode), v.get(P::WetGainDb), v.get(P::Diffusion)), (0.5, 2.0, 12.0, 0.75));
        assert_eq!(state_from_bytes(&save_state(inst)).unwrap(), v, "a state saved now holds the flushed values");
    };
    for variant in ["params.flush on the audio thread", "process with zero frames", "process with zero frames and no ports"] {
        let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
        let (first, _) = run(&mut proc_, &head, &[], &[512], Wiring::InPlace);
        let mut wire = EventBuffer::new();
        push_all(&mut wire);
        let mut reported = EventBuffer::new();
        match variant {
            "params.flush on the audio thread" => {
                let mut handle = proc_.plugin_handle();
                let params = handle.get_extension::<PluginParams>().unwrap();
                params.flush_active(&mut handle, &InputEvents::from_buffer(&wire), &mut OutputEvents::from_buffer(&mut reported));
            }
            "process with zero frames" => {
                let (got, status, _) = call(&mut proc_, &vec![Vec::new(); 2], Wiring::Separate, &wire, &mut reported);
                assert_eq!(status, Ok(ProcessStatus::Continue));
                assert!(got.iter().all(|c| c.is_empty()));
            }
            _ => {
                // SAFETY: no port, no pointer: nothing for the plugin to touch.
                let (status, _) = unsafe { call_ports(&mut proc_, None, None, 0, &wire, &mut reported) };
                assert_eq!(status, Ok(ProcessStatus::Continue), "a zero-frame call needs no buffers");
            }
        }
        assert_eq!(reported.len(), 0, "{variant}: nothing to report back");
        // Visible to the host and to a state save before any audio is rendered.
        expect_values(&mut inst);
        let (second, _) = run(&mut proc_, &rest, &[], &[512], Wiring::InPlace);
        let out: Channels = first.iter().zip(second.iter()).map(|(a, b)| [a.as_slice(), b.as_slice()].concat()).collect();
        assert!(bit_equal(&out, &want), "{variant}: no time passed in it: {:?}", first_difference(&out, &want));
        inst.plugin.deactivate(proc_.stop_processing());
    }

    // A flush or a zero-frame call whose events are not all at time 0, or that carries a
    // non-finite value, is rejected as a whole.
    let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 1024);
    let before = values_of(&mut inst);
    for bad in [param_event(1, P::Feedback.id(), 0.1), param_event(0, P::Feedback.id(), f64::NAN)] {
        let mut wire = EventBuffer::new();
        wire.push(&param_event(0, P::Mix.id(), 0.1));
        wire.push(&bad);
        {
            let mut handle = proc_.plugin_handle();
            let params = handle.get_extension::<PluginParams>().unwrap();
            params.flush_active(&mut handle, &InputEvents::from_buffer(&wire), &mut OutputEvents::from_buffer(&mut EventBuffer::new()));
        }
        assert_eq!(values_of(&mut inst), before, "a rejected flush changes nothing");
        let (_, status, _) = call(&mut proc_, &vec![Vec::new(); 2], Wiring::Separate, &wire, &mut EventBuffer::new());
        assert_eq!(status, Ok(ProcessStatus::Continue));
        assert_eq!(values_of(&mut inst), before, "a rejected zero-frame call changes nothing");
    }
    // The audio after them is the engine's with nothing applied.
    let (out, _) = run(&mut proc_, &input, &[], &[512], Wiring::InPlace);
    assert!(bit_equal(&out, &reference(&worst(), &input, &[])));
    // A flush that starts a glide asks the host to process (no time passes in a flush).
    let processes = inst.counters.get(&inst.counters.processes);
    {
        let mut wire = EventBuffer::new();
        wire.push(&param_event(0, P::Mix.id(), 0.1));
        let mut handle = proc_.plugin_handle();
        let params = handle.get_extension::<PluginParams>().unwrap();
        params.flush_active(&mut handle, &InputEvents::from_buffer(&wire), &mut OutputEvents::from_buffer(&mut EventBuffer::new()));
    }
    assert!(inst.counters.get(&inst.counters.processes) > processes, "the flushed Mix glides: request_process");
    inst.plugin.deactivate(proc_.stop_processing());

    // Inactive: the main-thread flush writes the patch the next activation starts from, under the
    // same rule: all of a list or none of it.
    let mut inst = instantiate(&entry);
    let flush = |inst: &mut Instance, wire: &EventBuffer| {
        let mut handle = inst.plugin.inactive_plugin_handle().expect("plugin is inactive");
        let params = handle.get_extension::<PluginParams>().unwrap();
        let mut out = EventBuffer::new();
        params.flush(&mut handle, &InputEvents::from_buffer(wire), &mut OutputEvents::from_buffer(&mut out));
        assert_eq!(out.len(), 0, "nothing to report back");
    };
    let mut wire = EventBuffer::new();
    wire.push(&param_event(0, P::Feedback.id(), 0.5));
    wire.push(&param_event(0, P::Seed.id(), 77.4));
    wire.push(&param_event(0, P::PivotHz.id(), 99_999.0));
    wire.push(&param_event(0, 4242, 0.5));
    flush(&mut inst, &wire);
    let v = values_of(&mut inst);
    assert_eq!((v.get(P::Feedback), v.get(P::Seed), v.get(P::PivotHz)), (0.5, 77.0, 8_000.0));
    let mut bad = EventBuffer::new();
    bad.push(&param_event(0, P::Feedback.id(), 0.9));
    bad.push(&param_event(0, P::Mix.id(), f64::INFINITY));
    flush(&mut inst, &bad);
    assert_eq!(values_of(&mut inst), v, "a list with a non-finite value is rejected as a whole, inactive too");
    let mut long = EventBuffer::with_capacity(MAX_EVENTS + 1);
    for _ in 0..=MAX_EVENTS {
        long.push(&param_event(0, P::Feedback.id(), 0.9));
    }
    flush(&mut inst, &long);
    assert_eq!(values_of(&mut inst), v, "4097 events are over budget, inactive too");
    let mut proc_ = start(&mut inst, 512);
    let (out, _) = run(&mut proc_, &input, &[], &[512], Wiring::InPlace);
    assert!(bit_equal(&out, &reference(&v, &input, &[])), "the next activation starts from the flushed patch");
    inst.plugin.deactivate(proc_.stop_processing());
}

/// An input event list made by hand: `None` is a null event pointer, and
/// the length the host claims need not be the number of events it has.
struct Crafted<'a> {
    claimed: u32,
    events: Vec<Option<&'a UnknownEvent>>,
}

impl InputEventBuffer for Crafted<'_> {
    fn len(&self) -> u32 {
        self.claimed
    }
    fn get(&self, index: u32) -> Option<&UnknownEvent> {
        self.events.get(index as usize).copied().flatten()
    }
}

#[test]
fn over_budget_out_of_order_and_malformed_event_lists_are_rejected_as_a_whole() {
    let frames = 512;
    let mix = |v: f64, at: u32| param_event(at, P::Mix.id(), v);
    let feedback = |v: f64, at: u32| param_event(at, P::Feedback.id(), v);
    let buffer = |events: &[&UnknownEvent]| {
        let mut buf = EventBuffer::new();
        for e in events {
            buf.push(*e);
        }
        buf
    };
    // Lists the engine cannot admit.
    let out_of_order = buffer(&[mix(0.0, 10).as_unknown(), feedback(0.1, 5).as_unknown()]);
    let outside = buffer(&[mix(0.0, 0).as_unknown(), feedback(0.1, 513).as_unknown()]);
    let not_finite = buffer(&[mix(0.0, 0).as_unknown(), feedback(f64::NAN, 5).as_unknown()]);
    // An event of another kind is admitted under the same rule: out of order, the list is malformed.
    let note_out_of_order = buffer(&[mix(0.0, 10).as_unknown(), NoteOnEvent::new(5, Pckn::from_raw(0, 0, 60, 1), 1.0).as_unknown()]);
    let midi_outside = buffer(&[mix(0.0, 0).as_unknown(), MidiEvent::new(600, 0, [0x90, 60, 100]).as_unknown()]);
    let mut too_many = EventBuffer::with_capacity(MAX_EVENTS + 1);
    for i in 0..=MAX_EVENTS {
        too_many.push(&mix(0.0, (i / 9) as u32));
    }
    // The budget is on what the host hands over: 4097 events, 4095 of them of kinds the plugin ignores.
    let mut too_long = EventBuffer::with_capacity(MAX_EVENTS + 1);
    too_long.push(&mix(0.0, 0));
    for _ in 0..MAX_EVENTS - 1 {
        too_long.push(&ParamModEvent::new(0, ClapId::new(P::Mix.id()), Pckn::match_all(), 0.1));
    }
    too_long.push(&feedback(0.1, 0));
    // Lists that are malformed below the level of the engine: a null event, a list that claims more
    // events than it has, a parameter value event that says it is only a header long, and an event
    // that says it is shorter than a header.
    let (good_mix, good_feedback) = (mix(0.0, 0), feedback(0.1, 0));
    let mut short_value = feedback(0.1, 0);
    // SAFETY: the size is only made smaller than the structure behind it; the event is read by the
    // plugin through this reference while it lives, and that read is what is under test.
    unsafe { short_value.header_mut().as_raw_mut().size = 16 };
    let mut no_header = NoteOnEvent::new(0, Pckn::from_raw(0, 0, 60, 1), 1.0);
    // SAFETY: as above.
    unsafe { no_header.header_mut().as_raw_mut().size = 8 };
    let with_null = Crafted { claimed: 3, events: vec![Some(good_mix.as_unknown()), None, Some(good_feedback.as_unknown())] };
    let overclaiming = Crafted { claimed: 9, events: vec![Some(good_mix.as_unknown()), Some(good_feedback.as_unknown())] };
    let huge_claim = Crafted { claimed: u32::MAX, events: vec![Some(good_mix.as_unknown())] };
    let truncated_value = Crafted { claimed: 2, events: vec![Some(good_mix.as_unknown()), Some(short_value.as_unknown())] };
    let truncated_header = Crafted { claimed: 2, events: vec![Some(good_mix.as_unknown()), Some(no_header.as_unknown())] };

    let input = test_input(2, 4 * frames);
    let block = |k: usize| -> Channels { input.iter().map(|c| c[k * frames..(k + 1) * frames].to_vec()).collect() };
    // The audio of every case: the engine with the first call's events only. A rejected set
    // changes nothing and audio continues with the previous patch on the same timeline.
    let setup = [ev(0, P::Mix, 0.8), ev(0, P::Feedback, 0.6)];
    let want = reference(&worst(), &input, &setup);
    let cases: Vec<(&str, InputEvents)> = vec![
        ("offsets out of order", InputEvents::from_buffer(&out_of_order)),
        ("an offset outside the block", InputEvents::from_buffer(&outside)),
        ("a non-finite value", InputEvents::from_buffer(&not_finite)),
        ("a note out of order", InputEvents::from_buffer(&note_out_of_order)),
        ("a MIDI event outside the block", InputEvents::from_buffer(&midi_outside)),
        ("4097 parameter events", InputEvents::from_buffer(&too_many)),
        ("4097 events, 4095 of them ignorable", InputEvents::from_buffer(&too_long)),
        ("a null event", InputEvents::from_buffer(&with_null)),
        ("a list that claims more events than it has", InputEvents::from_buffer(&overclaiming)),
        ("a list that claims four billion events", InputEvents::from_buffer(&huge_claim)),
        ("a parameter value event one header long", InputEvents::from_buffer(&truncated_value)),
        ("an event shorter than a header", InputEvents::from_buffer(&truncated_header)),
    ];
    for (name, bad) in &cases {
        // The statically linked adapter, so the rejection can be counted; the same code as the library.
        let (mut inst, core) = instantiate_static();
        set_patch(&mut inst, &worst());
        let mut proc_ = start(&mut inst, 512);
        let mut out: Channels = vec![Vec::new(); 2];
        let mut run_block = |proc_: &mut StartedPluginAudioProcessor<TestHost>, k: usize, events: &InputEvents| {
            let mut data = block(k);
            let mut table: Vec<*mut f32> = data.iter_mut().map(|c| c.as_mut_ptr()).collect();
            let port = PortSpec { data32: table.as_mut_ptr(), data64: std::ptr::null_mut(), channels: 2 };
            // SAFETY: both channels are `frames` samples long and processed in place.
            let (status, _) = unsafe {
                with_ports(Some(port), Some(port), frames, |inputs, outputs| {
                    proc_.process(inputs, outputs, events, &mut OutputEvents::void(), None, None)
                })
            };
            assert_eq!(status, Ok(ProcessStatus::Continue), "{name}: a rejected event set is not a failed block");
            out.iter_mut().zip(data.iter()).for_each(|(all, part)| all.extend_from_slice(part));
        };
        let first = buffer(&[mix(0.8, 0).as_unknown(), feedback(0.6, 0).as_unknown()]);
        run_block(&mut proc_, 0, &InputEvents::from_buffer(&first));
        let before = values_of(&mut inst);
        assert_eq!((before.get(P::Mix), before.get(P::Feedback)), (0.8, 0.6));
        assert_eq!(core.rejected_calls(), 0);
        // The rejected call, then two normal ones.
        run_block(&mut proc_, 1, bad);
        assert_eq!(core.rejected_calls(), 1, "{name}: the set was not rejected");
        assert_eq!(values_of(&mut inst), before, "{name}: none of the rejected call's values is published");
        assert_eq!(state_from_bytes(&save_state(&mut inst)).unwrap(), before, "{name}: nor saved");
        run_block(&mut proc_, 2, &InputEvents::empty());
        run_block(&mut proc_, 3, &InputEvents::empty());
        assert!(bit_equal(&out, &want), "{name}: the rejected set left a trace in the audio: {:?}", first_difference(&out, &want));
        // The engine counted it too: the editor's meter shows rejected event sets.
        let (meter, _) = mutation_clap::editor_port(&core).meter().expect("a meter path").expect("a complete reading");
        assert_eq!(meter.rejected_event_sets, 1, "{name}");
        inst.plugin.deactivate(proc_.stop_processing());
    }

    // Exactly 4096 events is inside the budget: accepted, played, published; and events of kinds the
    // plugin does not use, in order, change nothing.
    let entry = load_entry();
    let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 512);
    let mut full = EventBuffer::with_capacity(MAX_EVENTS);
    let mut canonical = Vec::new();
    for i in 0..MAX_EVENTS {
        let at = (i / 9) as u32;
        match i % 4 {
            0 => {
                let value = 0.25 + (i % 7) as f64 * 0.1;
                full.push(&mix(value, at));
                canonical.push(ev(at as usize, P::Mix, value));
            }
            1 => full.push(&ParamModEvent::new(at, ClapId::new(P::Mix.id()), Pckn::match_all(), 0.5)),
            2 => full.push(&MidiEvent::new(at, 0, [0xB0, 7, 0])),
            _ => full.push(&ParamGestureBeginEvent::new(at, ClapId::new(P::Mix.id()))),
        }
    }
    let (got, status, _) = call(&mut proc_, &block(0), Wiring::InPlace, &full, &mut EventBuffer::new());
    assert_eq!(status, Ok(ProcessStatus::Continue));
    let (more, _) = run(&mut proc_, &block(1), &[], &[512], Wiring::InPlace);
    let two: Channels = input.iter().map(|c| c[..2 * frames].to_vec()).collect();
    let want = reference(&worst(), &two, &canonical);
    let out: Channels = got.iter().zip(more.iter()).map(|(a, b)| [a.as_slice(), b.as_slice()].concat()).collect();
    assert!(bit_equal(&out, &want), "4096 events, a quarter of them parameter values: {:?}", first_difference(&out, &want));
    assert_eq!(values_of(&mut inst).get(P::Mix), canonical.last().unwrap().value);
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn state_is_the_core_document_round_trips_and_rejects_bad_input_untouched() {
    let entry = load_entry();
    let mut a = instantiate(&entry);
    // A fresh instance saves exactly the core's default document.
    assert_eq!(save_state(&mut a), state_to_bytes(&Patch::default()), "CLAP state bytes are the core state document");
    // Every factory preset survives a round trip through the ABI bit for bit.
    assert!(FACTORY.len() >= 17);
    for preset in FACTORY.iter() {
        let doc = state_to_bytes(&preset.patch());
        let rescans = a.counters.get(&a.counters.rescans);
        assert!(load_state(&mut a, &doc), "{}", preset.name);
        assert_eq!(a.counters.get(&a.counters.rescans), rescans + 1, "after a state load the host is asked to rescan values");
        assert_eq!(values_of(&mut a), preset.patch(), "{}", preset.name);
        assert_eq!(save_state(&mut a), doc, "{}: saved bytes differ from what was loaded", preset.name);
    }
    assert_eq!(a.counters.get(&a.counters.dirty), 0, "a state the host loaded is not a change it has to be told to save");
    // A second instance loads what the first saved.
    let mut b = instantiate(&entry);
    assert!(load_state(&mut b, &save_state(&mut a)));
    assert_eq!(values_of(&mut b), values_of(&mut a));

    // Rejections: nothing changes, no rescan is requested. Inactive and while processing.
    assert!(load_state(&mut a, &state_to_bytes(&worst())));
    let good = save_state(&mut a);
    let before = values_of(&mut a);
    let text = String::from_utf8(good.clone()).unwrap();
    let mut oversized = good.clone();
    oversized.resize(64 * 1024 + 1, b' ');
    let changed = |from: &str, to: &str| -> Vec<u8> {
        assert!(text.contains(from), "the document has no {from:?}: {text}");
        text.replacen(from, to, 1).into_bytes()
    };
    let bad: Vec<Vec<u8>> = vec![
        Vec::new(),
        b"not json".to_vec(),
        good[..good.len() / 2].to_vec(),
        oversized,
        changed("\"version\": 1", "\"version\": 2"),
        changed("\"version\": 1", "\"version\": 1.0"),
        changed("mutation-state", "mutation-preset"),
        changed("mutation-state", "attractor-state"),
        changed("\"mix\"", "\"mixx\""),
        changed("\"params\": {", "\"params\": {\n    \"extra\": 1,"),
        changed("\"mix\":", "\"mix\": 1.0,\n    \"mix\":"),
        changed("\"wet_gain_db\": ", "\"wet_gain_db\": 9"),
        changed("\"feedback\": 0.96", "\"feedback\": 0.97"),
        changed("\"density\": ", "\"density\": 1e999, \"x\": "),
        changed("\"warp_mode\": 0", "\"warp_mode\": 0.5"),
        changed("\"seed\": 2026", "\"seed\": 70000"),
        changed("\"seed\": 2026", "\"seed\": \"2026\""),
        changed("    \"seed\": 2026,\n", ""),
        changed("\"bypass\": 0", "\"bypass\": 2"),
        [good.as_slice(), b"{}"].concat(),
    ];
    for active in [false, true] {
        let proc_ = active.then(|| start(&mut a, 256));
        let rescans = a.counters.get(&a.counters.rescans);
        let processes = a.counters.get(&a.counters.processes);
        for (i, doc) in bad.iter().enumerate() {
            assert!(!load_state(&mut a, doc), "bad document {i} was accepted: {:?}", String::from_utf8_lossy(&doc[..doc.len().min(80)]));
            assert_eq!(values_of(&mut a), before, "bad document {i} changed the patch");
            assert_eq!(save_state(&mut a), good, "bad document {i} changed the saved state");
        }
        assert_eq!(a.counters.get(&a.counters.rescans), rescans, "a rejected state must not trigger a rescan");
        assert_eq!(a.counters.get(&a.counters.processes), processes, "nor wake the audio thread: nothing was posted");
        if let Some(mut proc_) = proc_ {
            // And the engine still plays the patch from before them.
            let input = test_input(2, 4_096);
            let (out, _) = run(&mut proc_, &input, &[], &[256], Wiring::InPlace);
            assert!(bit_equal(&out, &reference(&worst(), &input, &[])), "rejected documents reached the engine");
            a.plugin.deactivate(proc_.stop_processing());
        }
    }
}

#[test]
fn a_state_loaded_while_processing_replaces_the_patch_at_a_block_boundary_and_keeps_the_history() {
    let entry = load_entry();
    let frames = 16_384;
    let input = test_input(2, frames);
    let part = |from: usize, to: usize| -> Channels { input.iter().map(|c| c[from..to].to_vec()).collect() };
    let join = |parts: &[&Channels]| -> Channels { (0..2).map(|c| parts.iter().flat_map(|p| p[c].iter().copied()).collect()).collect() };
    let first = Patch::default().with(P::Feedback, 0.9).with(P::WarpMix, 1.0).with(P::WarpShape, 0.3);
    let (mut inst, mut proc_) = playing(&entry, 2, &first, 256);
    let (a, _) = run(&mut proc_, &part(0, 4_096), &[], &[256], Wiring::InPlace);
    // The host loads a state from its main thread while audio runs: another mode, other controls.
    let restored = worst().with(P::WarpMode, 2.0).with(P::Mix, 0.6).with(P::Seed, 99.0);
    let processes = inst.counters.get(&inst.counters.processes);
    assert!(load_state(&mut inst, &state_to_bytes(&restored)));
    assert_eq!(values_of(&mut inst), restored, "visible to the host at once");
    assert_eq!(save_state(&mut inst), state_to_bytes(&restored), "and to a save");
    assert_eq!(inst.counters.get(&inst.counters.processes), processes + 1, "an active plugin asks to be processed so it takes the load");
    // Automation delivered with the block that takes the load, at its very first sample, is later than the load: it wins.
    let later = [ev(0, P::Mix, 0.9), ev(700, P::Diffusion, 0.2)];
    let (b, back) = run(&mut proc_, &part(4_096, 12_288), &later, &[256], Wiring::InPlace);
    assert!(back.values.is_empty() && back.gestures.is_empty(), "a host load is not reported back as edits");
    let (c, _) = run(&mut proc_, &part(12_288, frames), &[], &[256], Wiring::InPlace);
    // All of it is exactly the engine: one history, the patch replaced as one set at the call
    // boundary, the controls gliding from where they were.
    let mut engine = engine_at(FS, 2, &first);
    let want_a = reference_into(&mut engine, &part(0, 4_096), &[], &[512]);
    engine.load_patch(&restored);
    let want_b = reference_into(&mut engine, &part(4_096, 12_288), &later, &[512]);
    let want_c = reference_into(&mut engine, &part(12_288, frames), &[], &[512]);
    let (out, want) = (join(&[&a, &b, &c]), join(&[&want_a, &want_b, &want_c]));
    assert!(bit_equal(&out, &want), "a live load: {:?}", first_difference(&out, &want));
    // The history really continued: a fresh engine with the restored patch sounds different there.
    let mut fresh = engine_at(FS, 2, &restored);
    assert!(!bit_equal(&b, &reference_into(&mut fresh, &part(4_096, 12_288), &later, &[512])), "the load must not reset the engine");
    let expected = restored.with(P::Mix, 0.9).with(P::Diffusion, 0.2);
    assert_eq!(values_of(&mut inst), expected, "the later automation is what the host reads back");
    inst.plugin.deactivate(proc_.stop_processing());
    // The state survives deactivation, and a load made while inactive is what the next activation plays.
    assert_eq!(values_of(&mut inst), expected);
    assert!(load_state(&mut inst, &state_to_bytes(&first)));
    let mut proc_ = start(&mut inst, 256);
    let (out, _) = run(&mut proc_, &part(0, 4_096), &[], &[256], Wiring::InPlace);
    assert!(bit_equal(&out, &want_a), "after reactivation the engine is fresh and holds the loaded patch");
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn reset_clears_the_history_and_keeps_the_patch() {
    let entry = load_entry();
    let input = test_input(2, 8_192);
    let events = [ev(100, P::Mix, 0.7), ev(3_000, P::Feedback, 0.5)];
    let patch = worst();
    let (mut inst, mut proc_) = playing(&entry, 2, &patch, 512);
    let (first, _) = run(&mut proc_, &input, &events, &[512], Wiring::InPlace);
    assert!(peak(&first) > 0.05);
    let held = values_of(&mut inst);
    assert_eq!(held, after(&patch, &events));
    // Host reset: every history is gone at once (the feedback tail too), the patch stays.
    proc_.reset();
    assert_eq!(values_of(&mut inst), held, "a reset does not change the patch");
    let (quiet, back) = run(&mut proc_, &silence(2, 4_096), &[], &[512], Wiring::InPlace);
    assert!(quiet.iter().all(|c| c.iter().all(|v| v.to_bits() == 0)), "exact silence after reset: no tail survives it");
    assert_eq!(back.statuses.last().unwrap().1, ProcessStatus::Sleep);
    // And the plugin replays like a fresh engine holding that patch.
    proc_.reset();
    let (again, _) = run(&mut proc_, &input, &[], &[512], Wiring::InPlace);
    assert!(bit_equal(&again, &reference(&held, &input, &[])), "after a reset the plugin replays like a fresh engine with the same patch");
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn the_plugin_sleeps_only_when_everything_is_at_rest_and_wakes_for_input_and_parameters() {
    let entry = load_entry();
    let block = 256;
    for channels in [2usize, 1] {
        // Silence, a burst, a long silence, a second burst; later a parameter alone, later a mode change alone.
        let frames = 128_000;
        let mut input = silence(channels, frames);
        let burst = test_input(channels, 4_800);
        for (c, channel) in input.iter_mut().enumerate() {
            channel[2_560..2_560 + 4_800].copy_from_slice(&burst[c]);
            channel[40_960..40_960 + 480].copy_from_slice(&burst[c][..480]);
        }
        // (Every position is a multiple of the block length, so "the block before" is the frame before.)
        let events = [ev(60_160, P::Mix, 0.4), ev(76_800, P::WarpMode, 2.0), ev(88_064, P::Seed, 7.0)];
        let patch = Patch::default().with(P::Diffusion, 0.5);
        let expected = reference(&patch, &input, &events);
        let (mut inst, mut proc_) = playing(&entry, channels, &patch, block as u32);
        let (out, back) = run(&mut proc_, &input, &events, &[block], Wiring::InPlace);
        assert!(bit_equal(&out, &expected), "sleeping changes nothing that is rendered: {:?}", first_difference(&out, &expected));
        promises_hold(&input, &out, &back, &events);
        let status_at = |frame: usize| back.statuses.iter().rev().find(|s| s.0 <= frame).unwrap().1;
        // Before the burst: asleep from the first call (nothing sounds, nothing glides).
        assert_eq!(status_at(0), ProcessStatus::Sleep);
        assert_eq!(status_at(2_559), ProcessStatus::Sleep);
        // The burst and everything it leaves behind: awake. Its last frame is 7359; the frame that holds
        // it ends at 7680 and comes out, delayed by the latency, until 7680 + 2048 = 9728 (TDD 3.1).
        for frame in [2_560, 5_000, 7_360, 9_216, 9_727] {
            assert_eq!(status_at(frame), ProcessStatus::Continue, "frame {frame}");
        }
        let last_heard = (0..frames.min(30_000)).rev().find(|i| out.iter().any(|c| c[*i] != 0.0)).unwrap();
        assert!((7_360 + 2_048 - 1..9_728 + 2_048).contains(&last_heard), "the burst's response ends at frame {last_heard}");
        let first_sleep = back.statuses.iter().find(|s| s.0 > 2_560 && s.1 == ProcessStatus::Sleep).unwrap().0;
        assert!(first_sleep > last_heard, "Sleep at frame {first_sleep} while the response lasted until {last_heard}");
        assert!(first_sleep <= last_heard + 2_048 + 2 * block, "and soon after: {first_sleep} vs {last_heard}");
        assert_eq!(status_at(40_959), ProcessStatus::Sleep);
        // New input wakes it, and it goes back to sleep after that response too.
        assert_eq!(status_at(40_960), ProcessStatus::Continue);
        assert_eq!(status_at(60_159), ProcessStatus::Sleep);
        // A parameter event alone wakes it: Mix glides for a while (10 ms and the snap), during which it has to be processed.
        assert_eq!(status_at(60_160), ProcessStatus::Continue);
        assert_eq!(status_at(60_160 + 1_024), ProcessStatus::Continue, "20 ms later the smoother is still closing in");
        assert_eq!(status_at(76_799), ProcessStatus::Sleep, "and then it is at rest");
        // A mode change alone: no smoother moves, but the mode fade takes four analysis frames.
        assert_eq!(status_at(76_800), ProcessStatus::Continue);
        assert_eq!(status_at(76_800 + 1_536), ProcessStatus::Continue, "three frames later the fade is not over");
        assert_eq!(status_at(76_800 + 4 * 512 + 2 * block), ProcessStatus::Sleep);
        // A seed change alone: the pattern glides to the new seed (30 ms time constant, down to a
        // floor of 1e-9: some sixty analysis frames).
        assert_eq!(status_at(88_063), ProcessStatus::Sleep);
        assert_eq!(status_at(88_064), ProcessStatus::Continue);
        assert_eq!(status_at(88_064 + 1_536), ProcessStatus::Continue);
        assert_eq!(status_at(88_064 + 20 * 512), ProcessStatus::Continue, "twenty frames later the glide is not over");
        assert_eq!(status_at(frames - 1), ProcessStatus::Sleep);
        let sleeping = back.statuses.iter().filter(|s| s.1 == ProcessStatus::Sleep).count();
        assert!(sleeping > 250, "most of this run is rest: {sleeping} of {} calls", back.statuses.len());
        assert_eq!(values_of(&mut inst), after(&patch, &events));
        inst.plugin.deactivate(proc_.stop_processing());
    }

    // With the feedback memory alive the tail is long, and the plugin stays awake for all of it:
    // not one sample comes after the first Sleep, and the tail the extension reports is not exceeded.
    let frames = 300_000;
    let mut input = silence(2, frames);
    let burst = test_input(2, 4_096);
    input.iter_mut().zip(burst.iter()).for_each(|(c, b)| c[..4_096].copy_from_slice(b));
    let patch = worst().with(P::Erosion, 0.3).with(P::DriftBins, 0.0);
    let (mut inst, mut proc_) = playing(&entry, 2, &patch, 1024);
    let (out, back) = run(&mut proc_, &input, &[], &[1024], Wiring::Separate);
    promises_hold(&input, &out, &back, &[]);
    let first_sleep = back.statuses.iter().find(|s| s.1 == ProcessStatus::Sleep).expect("the tail is finite: the plugin sleeps").0;
    let last_heard = (0..frames).rev().find(|i| out.iter().any(|c| c[*i] != 0.0)).unwrap();
    assert!(last_heard > 100_000, "feedback at 0.96 rings for seconds: last sample at {last_heard}");
    assert!(first_sleep > last_heard);
    assert!(
        last_heard < 4_096 + mut_core::TAIL_FRAMES as usize,
        "the reported tail ({} frames) covers the real one (last sample {} frames after the input ended)",
        mut_core::TAIL_FRAMES,
        last_heard - 4_095
    );
    assert!(bit_equal(&out, &reference(&patch, &input, &[])));
    inst.plugin.deactivate(proc_.stop_processing());

    // Input that is not exact zeros keeps it awake even when nothing can come of it: a NaN is not
    // silence to the host, and the plugin makes no promise about a block it did not find silent.
    let (mut inst, mut proc_) = playing(&entry, 2, &Patch::default(), 256);
    let mut odd = silence(2, 256);
    odd[1][17] = f32::NAN;
    let (got, status, mask) = call(&mut proc_, &odd, Wiring::Separate, &EventBuffer::new(), &mut EventBuffer::new());
    assert!(silent(&got), "a NaN sample is taken as zero");
    assert_eq!((status, mask), (Ok(ProcessStatus::Continue), 0));
    let (got, status, mask) = call(&mut proc_, &silence(2, 256), Wiring::Separate, &EventBuffer::new(), &mut EventBuffer::new());
    assert!(silent(&got));
    assert_eq!((status, mask), (Ok(ProcessStatus::Sleep), 0b11), "the stale mask the host left is replaced");
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn unsupported_configurations_and_buffers_are_refused_cleanly() {
    let entry = load_entry();
    let input = test_input(2, 2_048);
    for rate in [8_000.0, 31_999.0, 384_000.0, 0.0, f64::NAN] {
        let mut inst = instantiate(&entry);
        let c = inst.counters.clone();
        assert!(inst.plugin.activate(move |_, _| HostAudio(c), config(rate, 256)).is_err(), "activation at {rate} Hz must fail");
        // The instance is still usable: parameters and state work, and a supported activation succeeds.
        assert_eq!(values_of(&mut inst), Patch::default());
        let mut proc_ = start(&mut inst, 256);
        let (out, _) = run(&mut proc_, &input, &[], &[256], Wiring::InPlace);
        assert!(bit_equal(&out, &reference(&Patch::default(), &input, &[])));
        inst.plugin.deactivate(proc_.stop_processing());
    }
    // Every documented rate activates, repeatedly, on one instance, in both layouts.
    let mut inst = instantiate(&entry);
    for round in 0..2 {
        for rate in [32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0] {
            let channels = 1 + (round + rate as usize / 100) % 2;
            assert!(select_channels(&mut inst, channels));
            let mut proc_ = start_at(&mut inst, rate, 8192);
            let signal: Channels = input[..channels].to_vec();
            let (out, _) = run(&mut proc_, &signal, &[], &[512], Wiring::Separate);
            assert!(bit_equal(&out, &reference_at(rate, &Patch::default(), &signal, &[])), "round {round}, {rate} Hz, {channels} ch");
            inst.plugin.deactivate(proc_.stop_processing());
        }
    }

    // Buffers the activated layout cannot take: the call fails, whatever could be written is exact
    // silence marked constant, and the engine did not move: the valid calls around them are one
    // unbroken stream.
    let (mut inst, mut proc_) = playing(&entry, 2, &worst(), 512);
    let frames = 512;
    let piece = |k: usize| -> Channels { input.iter().map(|c| c[k * frames..(k + 1) * frames].to_vec()).collect() };
    let mut heard: Channels = vec![Vec::new(); 2];
    let mut good = |proc_: &mut StartedPluginAudioProcessor<TestHost>, k: usize| {
        let (got, status, _) = call(proc_, &piece(k), Wiring::Separate, &EventBuffer::new(), &mut EventBuffer::new());
        assert_eq!(status, Ok(ProcessStatus::Continue));
        heard.iter_mut().zip(got.iter()).for_each(|(all, part)| all.extend_from_slice(part));
    };
    good(&mut proc_, 0);
    let none = EventBuffer::new();
    let garbage = || vec![3.25f32; frames];
    let garbage64 = || vec![3.25f64; frames];
    let null32 = std::ptr::null_mut::<*mut f32>();
    let null64 = std::ptr::null_mut::<*mut f64>();
    let refuse = |proc_: &mut StartedPluginAudioProcessor<TestHost>,
                  name: &str,
                  input: Option<PortSpec>,
                  output: Option<PortSpec>,
                  frames: usize|
     -> u64 {
        // SAFETY: every non-null channel pointer of these ports is `frames` samples long.
        let (status, mask) = unsafe { call_ports(proc_, input, output, frames, &none, &mut EventBuffer::new()) };
        assert!(status.is_err(), "{name}: the block must be refused, got {status:?}");
        mask
    };
    let zeroed = |buf: &[f32]| buf.iter().all(|v| v.to_bits() == 0);
    {
        // One channel where two were activated.
        let (mut i0, mut o0) = (garbage(), garbage());
        let (mut it, mut ot) = ([i0.as_mut_ptr()], [o0.as_mut_ptr()]);
        let mask = refuse(
            &mut proc_,
            "mono buffers on the stereo configuration",
            Some(PortSpec { data32: it.as_mut_ptr(), data64: null64, channels: 1 }),
            Some(PortSpec { data32: ot.as_mut_ptr(), data64: null64, channels: 1 }),
            frames,
        );
        assert!(zeroed(&o0) && mask == 0b1);
    }
    {
        // A mono input into the stereo output.
        let (mut i0, mut o0, mut o1) = (garbage(), garbage(), garbage());
        let (mut it, mut ot) = ([i0.as_mut_ptr()], [o0.as_mut_ptr(), o1.as_mut_ptr()]);
        let mask = refuse(
            &mut proc_,
            "a mono input for a stereo output",
            Some(PortSpec { data32: it.as_mut_ptr(), data64: null64, channels: 1 }),
            Some(PortSpec { data32: ot.as_mut_ptr(), data64: null64, channels: 2 }),
            frames,
        );
        assert!(zeroed(&o0) && zeroed(&o1) && mask == 0b11);
    }
    {
        // 64-bit buffers only: not advertised, not processed, but cleared.
        let (mut o0, mut o1) = (garbage64(), garbage64());
        let mut ot = [o0.as_mut_ptr(), o1.as_mut_ptr()];
        let mask =
            refuse(&mut proc_, "64-bit output", None, Some(PortSpec { data32: null32, data64: ot.as_mut_ptr(), channels: 2 }), frames);
        assert!(o0.iter().chain(o1.iter()).all(|v| v.to_bits() == 0) && mask == 0b11);
        let (mut i0, mut i1, mut p0, mut p1) = (garbage64(), garbage64(), garbage(), garbage());
        let (mut it, mut ot) = ([i0.as_mut_ptr(), i1.as_mut_ptr()], [p0.as_mut_ptr(), p1.as_mut_ptr()]);
        refuse(
            &mut proc_,
            "64-bit input",
            Some(PortSpec { data32: null32, data64: it.as_mut_ptr(), channels: 2 }),
            Some(PortSpec { data32: ot.as_mut_ptr(), data64: null64, channels: 2 }),
            frames,
        );
        assert!(zeroed(&p0) && zeroed(&p1));
    }
    {
        // Both output channels in one buffer; two output channels that overlap.
        let (mut i0, mut i1, mut o0) = (garbage(), garbage(), vec![3.25f32; frames + 8]);
        let mut it = [i0.as_mut_ptr(), i1.as_mut_ptr()];
        let input = Some(PortSpec { data32: it.as_mut_ptr(), data64: null64, channels: 2 });
        let mut same = [o0.as_mut_ptr(), o0.as_mut_ptr()];
        refuse(
            &mut proc_,
            "one buffer for both outputs",
            input,
            Some(PortSpec { data32: same.as_mut_ptr(), data64: null64, channels: 2 }),
            frames,
        );
        assert!(zeroed(&o0[..frames]));
        o0.fill(3.25);
        // SAFETY: eight samples into a buffer of `frames + 8`.
        let mut near = [o0.as_mut_ptr(), unsafe { o0.as_mut_ptr().add(8) }];
        refuse(&mut proc_, "overlapping outputs", input, Some(PortSpec { data32: near.as_mut_ptr(), data64: null64, channels: 2 }), frames);
        assert!(zeroed(&o0));
    }
    {
        // A missing channel buffer, a missing pointer table, no output port at all.
        let (mut i0, mut i1, mut o0) = (garbage(), garbage(), garbage());
        let mut it = [i0.as_mut_ptr(), i1.as_mut_ptr()];
        let input = Some(PortSpec { data32: it.as_mut_ptr(), data64: null64, channels: 2 });
        let mut holed = [o0.as_mut_ptr(), std::ptr::null_mut()];
        refuse(
            &mut proc_,
            "a null output channel",
            input,
            Some(PortSpec { data32: holed.as_mut_ptr(), data64: null64, channels: 2 }),
            frames,
        );
        assert!(zeroed(&o0), "the channel that exists is cleared");
        refuse(&mut proc_, "no pointer table", input, Some(PortSpec { data32: null32, data64: null64, channels: 2 }), frames);
        refuse(&mut proc_, "no output port", input, None, frames);
        let (mut p0, mut p1) = (garbage(), garbage());
        let mut ot = [p0.as_mut_ptr(), p1.as_mut_ptr()];
        let mut holed_in = [i0.as_mut_ptr(), std::ptr::null_mut()];
        refuse(
            &mut proc_,
            "a null input channel",
            Some(PortSpec { data32: holed_in.as_mut_ptr(), data64: null64, channels: 2 }),
            Some(PortSpec { data32: ot.as_mut_ptr(), data64: null64, channels: 2 }),
            frames,
        );
        assert!(zeroed(&p0) && zeroed(&p1));
    }
    {
        // Output that starts above its input, in a block longer than the scratch: cannot be done exactly, so not at all.
        let long = 6_000;
        let (mut a, mut b) = (vec![0.5f32; long + 10], vec![0.5f32; long + 10]);
        let mut it = [a.as_mut_ptr(), b.as_mut_ptr()];
        // SAFETY: ten samples into buffers of `long + 10`.
        let mut ot = unsafe { [a.as_mut_ptr().add(10), b.as_mut_ptr().add(10)] };
        let mask = refuse(
            &mut proc_,
            "output above its input, 6000 frames",
            Some(PortSpec { data32: it.as_mut_ptr(), data64: null64, channels: 2 }),
            Some(PortSpec { data32: ot.as_mut_ptr(), data64: null64, channels: 2 }),
            long,
        );
        assert!(zeroed(&a[10..]) && zeroed(&b[10..]) && mask == 0b11);
    }
    good(&mut proc_, 1);
    good(&mut proc_, 2);
    let whole: Channels = input.iter().map(|c| c[..3 * frames].to_vec()).collect();
    let want = reference(&worst(), &whole, &[]);
    assert!(bit_equal(&heard, &want), "the refused calls moved the engine: {:?}", first_difference(&heard, &want));
    inst.plugin.deactivate(proc_.stop_processing());
}

#[test]
fn nan_and_huge_input_is_sanitized_exactly_as_the_engine_does() {
    let entry = load_entry();
    let frames = 8_192;
    let mut input = test_input(2, frames);
    let mut rng = Rng::new(5);
    let mut planted = 0;
    for i in (500..frames).step_by(37) {
        let c = rng.below(2);
        input[c][i] = match rng.below(6) {
            0 => f32::NAN,
            1 => f32::INFINITY,
            2 => f32::NEG_INFINITY,
            3 => 1.0e30,
            4 => -1.0e30,
            _ => 8.5,
        };
        planted += 1;
    }
    assert!(planted > 200);
    for (name, patch) in [("wet", worst()), ("dry", Patch::default().with(P::Mix, 0.0)), ("bypassed", worst().with(P::Bypass, 1.0))] {
        let (mut inst, mut proc_) = playing(&entry, 2, &patch, 512);
        let (out, _) = run(&mut proc_, &input, &[], &[512, 100], Wiring::InPlace);
        assert!(out.iter().all(|c| c.iter().all(|v| v.is_finite() && v.abs() <= 8.0)), "{name}: finite and inside the input limit");
        let want = reference(&patch, &input, &[]);
        assert!(bit_equal(&out, &want), "{name}: {:?}", first_difference(&out, &want));
        if name != "wet" {
            // The dry path is the admitted input, bit for bit, 2048 frames late.
            for c in 0..2 {
                for i in 0..frames - 2_048 {
                    let admitted = mut_core::engine::sanitize_input(input[c][i]).0;
                    assert_eq!(out[c][i + 2_048].to_bits(), admitted.to_bits(), "{name}: channel {c}, frame {i}");
                }
            }
        } else {
            assert!(out.iter().all(|c| c.iter().all(|v| v.abs() <= 0.99)), "wet only: the ceiling holds");
        }
        inst.plugin.deactivate(proc_.stop_processing());
    }
}

#[test]
fn instances_are_independent() {
    let entry = load_entry();
    let mut a = instantiate(&entry);
    let mut b = instantiate(&entry);
    set_patch(&mut a, &worst());
    let mut pa = start(&mut a, 256);
    let mut pb = start(&mut b, 256);
    let input = test_input(2, 8_192);
    let events = [ev(0, P::Mix, 0.5), ev(0, P::Seed, 7.0), ev(1_000, P::WarpMode, 2.0)];
    // Interleaved block by block: a plays, b hears silence.
    let mut out_a: Channels = vec![Vec::new(); 2];
    let mut next = 0;
    for pos in (0..8_192).step_by(256) {
        let wire = wire(&events, &mut next, pos, 256);
        let block: Channels = input.iter().map(|c| c[pos..pos + 256].to_vec()).collect();
        let (got, status, _) = call(&mut pa, &block, Wiring::InPlace, &wire, &mut EventBuffer::new());
        assert_eq!(status, Ok(ProcessStatus::Continue));
        out_a.iter_mut().zip(got.iter()).for_each(|(all, part)| all.extend_from_slice(part));
        let (got, status, mask) = call(&mut pb, &silence(2, 256), Wiring::Separate, &EventBuffer::new(), &mut EventBuffer::new());
        assert!(silent(&got), "the second instance heard nothing of the first");
        assert_eq!((status, mask), (Ok(ProcessStatus::Sleep), 0b11));
    }
    assert!(bit_equal(&out_a, &reference(&worst(), &input, &events)));
    assert_eq!(values_of(&mut b), Patch::default());
    assert_eq!(values_of(&mut a), after(&worst(), &events));
    // b then plays its own patch from its own history: a fresh engine's output.
    let (got, _) = run(&mut pb, &input, &[], &[256], Wiring::Separate);
    assert!(bit_equal(&got, &reference(&Patch::default(), &input, &[])));
    // A state loaded into one is not seen by the other; destroying one leaves the other playing.
    assert!(load_state(&mut b, &state_to_bytes(&Patch::default().with(P::Erosion, 1.0))));
    assert_eq!(values_of(&mut a), after(&worst(), &events));
    a.plugin.deactivate(pa.stop_processing());
    drop(a);
    let (got, _) = run(&mut pb, &input, &[], &[256], Wiring::InPlace);
    assert!(peak(&got) > 0.01);
    b.plugin.deactivate(pb.stop_processing());
}

#[test]
fn the_allocation_guard_observes_the_statically_linked_adapter() {
    // Positive control: activation allocates (engine, tables, event list, scratch) and the guard sees it.
    let (mut inst, _core) = instantiate_static();
    let c = inst.counters.clone();
    let (proc_, heap) = alloc_guard::guarded(|| inst.plugin.activate(move |_, _| HostAudio(c), config(FS, 256)).expect("activate"));
    assert!(heap.allocs > 10, "activation must be seen allocating: {heap:?}");
    let (_, heap) = alloc_guard::guarded(|| inst.plugin.deactivate(proc_));
    assert!(heap.frees > 10, "deactivation must be seen freeing: {heap:?}");
    // A refused block is the one path of `process` that is not allocation-free (clack formats and
    // logs the error), and the guard sees that too: it does watch the inside of the callback.
    let (mut inst, _core) = instantiate_static();
    let mut proc_ = start(&mut inst, 256);
    let none = EventBuffer::new();
    let mut sink = EventBuffer::new();
    // SAFETY: no port, no pointer.
    let ((status, _), heap) = alloc_guard::guarded(|| unsafe { call_ports(&mut proc_, None, None, 64, &none, &mut sink) });
    assert!(status.is_err() && heap.allocs > 0, "a refused block: {status:?}, {heap:?}");
    inst.plugin.deactivate(proc_.stop_processing());
    // And it is the same plugin as the shared library: same audio.
    let input = test_input(2, 12_000);
    let events = dense_automation(12_000, 1);
    let (mut inst, _core) = instantiate_static();
    set_patch(&mut inst, &worst());
    let mut proc_ = start(&mut inst, 512);
    let (out, _) = run(&mut proc_, &input, &events, &[512], Wiring::InPlace);
    inst.plugin.deactivate(proc_.stop_processing());
    let dynamic = load_entry();
    let (mut inst, mut proc_) = playing(&dynamic, 2, &worst(), 512);
    let (out_dynamic, _) = run(&mut proc_, &input, &events, &[512], Wiring::InPlace);
    inst.plugin.deactivate(proc_.stop_processing());
    assert!(bit_equal(&out, &out_dynamic) && peak(&out) > 0.05);
}

#[test]
fn process_flush_and_reset_do_not_allocate_or_free_under_worst_case_load() {
    for channels in [2usize, 1] {
        let (mut inst, core) = instantiate_static();
        assert!(select_channels(&mut inst, channels));
        // Worst case for the adapter: every operator at once with the feedback at its cap, dense
        // automation, telemetry on as with an open editor, the editor editing and loading patches,
        // every buffer wiring, calls longer than announced and longer than the scratch.
        set_patch(&mut inst, &worst());
        let port = mutation_clap::editor_port(&core);
        let telemetry = port.telemetry().expect("the adapter has telemetry");
        telemetry.set_enabled(true);
        // Announced blocks of 1024 frames; some calls are longer than that.
        let mut started = start(&mut inst, 1024);
        let mut rng = Rng::new(5);
        let source = test_input(channels, 8_192 + 16);
        let continuous: Vec<P> = P::ALL.iter().copied().filter(|id| !id.desc().is_stepped()).collect();
        let mut out_buf = EventBuffer::with_capacity(16_384);
        let mut total = alloc_guard::HeapUse::NONE;
        let (mut heard, mut frames_seen, mut drained) = (0.0f32, 0u64, 0usize);
        for round in 0..96 {
            let frames = [1usize, 7, 64, 127, 256, 511, 1024, 8192][round % 8];
            // Rounds 9, 19, …: the full 4096 events; round 35: one more than admitted (a rejected
            // set); round 45: offsets out of order (rejected too).
            let count = if round == 35 {
                4_097
            } else if round % 10 == 9 {
                4_096
            } else {
                60 + round
            };
            let mut offsets: Vec<u32> = (0..count).map(|_| rng.below(frames + 1) as u32).collect();
            offsets.sort();
            if round == 45 {
                offsets.reverse();
            }
            let mut ev = EventBuffer::with_capacity(4_200);
            for at in offsets {
                match rng.below(12) {
                    0 => ev.push(&MidiEvent::new(at, 0, [0x90, 60, 100])),
                    1 => ev.push(&param_event(at, P::WarpMode.id(), rng.below(3) as f64)),
                    2 => ev.push(&param_event(at, P::Seed.id(), rng.below(65_536) as f64)),
                    3 => ev.push(&param_event(at, 4242, 0.5)),
                    _ => {
                        // The upper half of every range: the whole stack stays switched on.
                        let id = continuous[rng.below(continuous.len())];
                        let plain = if id == P::Feedback { 0.96 } else { id.desc().to_plain(0.5 + 0.5 * rng.unit()) };
                        ev.push(&param_event(at, id.id(), plain));
                    }
                }
            }
            // The editor edits and loads a preset now and then (queued outside the guarded call).
            if round % 6 == 3 {
                assert!(port.begin(P::Diffusion));
                port.set(P::Diffusion, 0.5 + 0.5 * rng.unit());
                port.end(P::Diffusion);
            }
            if round % 16 == 11 {
                assert!(port.load_patch(&worst()));
            }
            // Buffers: in place, separate, and sharing memory (the scratch path, in chunks at 8192 frames).
            let mut a: Channels = source.iter().map(|c| c[..frames + 16].to_vec()).collect();
            let mut b: Channels = vec![vec![0.0f32; frames]; channels];
            let pa: Vec<*mut f32> = a.iter_mut().map(|v| v.as_mut_ptr()).collect();
            let pb: Vec<*mut f32> = b.iter_mut().map(|v| v.as_mut_ptr()).collect();
            // SAFETY: sixteen samples into buffers of `frames + 16`.
            let shifted: Vec<*mut f32> = pa.iter().map(|p| unsafe { p.add(16) }).collect();
            let (mut ins, mut outs) = match round % 3 {
                0 => (pa.clone(), pa.clone()),
                1 => (pa.clone(), pb.clone()),
                _ => (shifted.clone(), pa.clone()),
            };
            let in_port = PortSpec { data32: ins.as_mut_ptr(), data64: std::ptr::null_mut(), channels: channels as u32 };
            let out_port = PortSpec { data32: outs.as_mut_ptr(), data64: std::ptr::null_mut(), channels: channels as u32 };
            out_buf.clear();
            let in_events = InputEvents::from_buffer(&ev);
            let mut out_events = OutputEvents::from_buffer(&mut out_buf);
            // SAFETY: every channel pointer is inside a live buffer with `frames` samples behind it.
            let ((status, heap), _) = unsafe {
                with_ports(Some(in_port), Some(out_port), frames, |inputs, outputs| {
                    alloc_guard::guarded(|| started.process(inputs, outputs, &in_events, &mut out_events, None, None))
                })
            };
            assert_eq!(status, Ok(ProcessStatus::Continue), "round {round}");
            assert_eq!(
                heap,
                alloc_guard::HeapUse::NONE,
                "{channels} ch, round {round} ({frames} frames, {count} events): heap activity inside clap_plugin.process"
            );
            total = alloc_guard::HeapUse { allocs: total.allocs + heap.allocs, frees: total.frees + heap.frees };
            frames_seen += frames as u64;
            for p in &outs {
                // SAFETY: the output channels are `frames` samples long and the plugin is done with them.
                let written = unsafe { std::slice::from_raw_parts(*p, frames) };
                assert!(written.iter().all(|v| v.is_finite() && v.abs() <= 8.0), "round {round}");
                heard = written.iter().fold(heard, |m, v| m.max(v.abs()));
            }
            // A zero-frame flush on the audio thread, with automation, under the guard; and a zero-frame process call.
            if round % 5 == 2 {
                let mut handle = started.plugin_handle();
                let params = handle.get_extension::<PluginParams>().unwrap();
                let mut flush_in = EventBuffer::with_capacity(64);
                for k in 0..40 {
                    let id = continuous[k % continuous.len()];
                    flush_in.push(&param_event(0, id.id(), id.desc().to_plain(0.5 + 0.5 * rng.unit())));
                }
                flush_in.push(&param_event(0, P::Feedback.id(), 0.96));
                out_buf.clear();
                let flush_events = InputEvents::from_buffer(&flush_in);
                let mut flush_out = OutputEvents::from_buffer(&mut out_buf);
                let (_, heap) = alloc_guard::guarded(|| params.flush_active(&mut handle, &flush_events, &mut flush_out));
                assert_eq!(heap, alloc_guard::HeapUse::NONE, "round {round}: heap activity inside clap_plugin_params.flush");
                // SAFETY: no frames: nothing is read or written through the ports.
                let ((status, heap), _) = unsafe {
                    with_ports(Some(in_port), Some(out_port), 0, |inputs, outputs| {
                        alloc_guard::guarded(|| started.process(inputs, outputs, &flush_events, &mut flush_out, None, None))
                    })
                };
                assert_eq!((status, heap), (Ok(ProcessStatus::Continue), alloc_guard::HeapUse::NONE), "round {round}: a zero-frame call");
            }
            // The editor's side of the ring is drained off the audio thread, as an open editor does;
            // for a stretch it is not, so the ring fills and frames are dropped.
            if !(40..72).contains(&round) {
                while telemetry.pop().is_some() {
                    drained += 1;
                }
            }
            let _ = port.meter();
        }
        assert_eq!(core.rejected_calls(), 2, "the two malformed rounds were rejected, under the guard like the rest");
        assert!(heard > 0.05, "the load really played: peak {heard}");
        assert!(drained as u64 > frames_seen / 512 / 2, "telemetry really flowed: {drained} frames of {}", frames_seen / 512);
        assert!(telemetry.dropped() > 0, "and the undrained ring really dropped frames");
        let (meter, _) = port.meter().expect("a meter path").expect("a complete reading");
        assert!(meter.feedback_norm > 0.0, "the feedback memory was alive: {meter:?}");
        assert_eq!(meter.rejected_event_sets, 2);
        assert!(meter.ignored_events > 0, "MIDI and unknown parameters were counted, not applied");
        let (_, heap) = alloc_guard::guarded(|| started.reset());
        assert_eq!(heap, alloc_guard::HeapUse::NONE, "clap_plugin.reset touched the heap");
        assert_eq!(total, alloc_guard::HeapUse::NONE);
        inst.plugin.deactivate(started.stop_processing());
    }
}

/// The engine's own API on the block shapes the adapter hands it: a guard
/// against the reference in `common` and the adapter agreeing by sharing a
/// mistake about `AudioBlock` (separate buffers against in place).
#[test]
fn the_reference_does_not_depend_on_the_block_shape() {
    let input = test_input(2, 4_096);
    let in_place = reference(&worst(), &input, &[]);
    let mut engine = engine_at(FS, 2, &worst());
    let mut out = silence(2, 4_096);
    let (left, right) = out.split_at_mut(1);
    let events = [TimedEvent { offset: 0, id: 4242, value: 0.0 }];
    let status = engine
        .process(AudioBlock::Stereo { in_left: &input[0], in_right: &input[1], out_left: &mut left[0], out_right: &mut right[0] }, &events);
    assert!(!status.events_rejected && status.block_error.is_none());
    assert!(bit_equal(&out, &in_place));
}
