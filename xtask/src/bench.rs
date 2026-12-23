//! Processing-time measurements (TDD section 13).
//!
//! `bench` times every process call of the worst legal stereo stack, with
//! parameter automation running, through the engine in this process and,
//! when a package is given, through the real CLAP and VST3 entry points of
//! the packaged binaries. The work of this effect arrives in bursts: a block
//! in which an analysis frame completes does two FFTs per channel and every
//! operator, a block without one only moves samples. The two kinds are
//! reported separately.
//!
//! These are software measurements on whatever machine runs them. They are
//! not a real-time audio device test: no audio callback, no xrun counter.

use crate::host::{self, ClapLibrary, Source, Vst3Library};
use crate::{Args, Res};
use mut_core::analysis::Rng;
use mut_core::events::{TimedEvent, MAX_EVENTS};
use mut_core::params::{ParamId as P, Patch};
use mut_core::HOP;
use std::fmt::Write as _;
use std::path::Path;

/// TDD section 13 targets for the 48 kHz / 256-frame case, in seconds.
const TARGET_P99: f64 = 1.6e-3;
const TARGET_P999: f64 = 2.7e-3;

/// The worst legal stack (TDD section 13): every operator at its costliest
/// setting, feedback at its cap.
pub fn worst_patch() -> Patch {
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

/// The parameters the automation moves, with the range each stays in. The
/// amounts that make the stack the worst case (Warp, Replication, Diffusion,
/// Radius, Erosion, Phase, Feedback) are not moved, so every frame does the
/// full work.
const MOVING: [(P, f64, f64); 9] = [
    (P::WarpShape, 0.4, 0.5),
    (P::PivotHz, 500.0, 2000.0),
    (P::IntervalSt, 7.0, 12.0),
    (P::Density, 0.3, 0.7),
    (P::EvolutionHz, 0.5, 4.0),
    (P::DriftBins, 2.0, 3.0),
    (P::TransientProtect, 0.4, 0.5),
    (P::WetGainDb, -3.0, 0.0),
    (P::Seed, 0.0, 65535.0),
];

/// One automation point every this many samples of the stream, whatever the
/// block size ("frequent automation": eight points per 256 frames).
const AUTOMATION_EVERY: usize = 32;

#[derive(Clone, Copy, PartialEq)]
enum Events {
    /// One point every [`AUTOMATION_EVERY`] samples.
    Frequent,
    /// [`MAX_EVENTS`] points in every block: the admission limit.
    Dense,
}

#[derive(Clone)]
struct Scenario {
    name: &'static str,
    rate: f64,
    block: usize,
    events: Events,
    /// Not part of the real-time claim: shown in its own section.
    stress: bool,
}

fn scenarios() -> Vec<Scenario> {
    let s = |name, rate, block, events, stress| Scenario { name, rate, block, events, stress };
    vec![
        s("primary", 48_000.0, 256, Events::Frequent, false),
        s("small block", 48_000.0, 64, Events::Frequent, false),
        s("96 kHz", 96_000.0, 128, Events::Frequent, false),
        s("192 kHz", 192_000.0, 256, Events::Frequent, false),
        s("16-frame partition", 48_000.0, 16, Events::Frequent, true),
        s("1-frame partition", 48_000.0, 1, Events::Frequent, true),
        s("dense events (4096 per block)", 48_000.0, 256, Events::Dense, true),
    ]
}

#[derive(Clone, Copy, Default)]
struct Quantiles {
    count: usize,
    p50: f64,
    p95: f64,
    p99: f64,
    p999: f64,
    max: f64,
}

fn quantiles(times: &mut [f64]) -> Quantiles {
    if times.is_empty() {
        return Quantiles::default();
    }
    times.sort_by(f64::total_cmp);
    let q = |f: f64| times[((times.len() - 1) as f64 * f) as usize];
    Quantiles { count: times.len(), p50: q(0.50), p95: q(0.95), p99: q(0.99), p999: q(0.999), max: times[times.len() - 1] }
}

struct Stats {
    all: Quantiles,
    with_hop: Quantiles,
    without_hop: Quantiles,
    over: usize,
    /// Audio seconds per second of processing.
    realtime_factor: f64,
    events_per_block: f64,
    /// Heap allocations and frees of this process during the timed calls
    /// (in-process engine only).
    allocations: Option<u64>,
    memory_bytes: Option<usize>,
}

/// Input that keeps every stage busy: a struck harmonic chord over
/// broadband noise, different left and right, looped.
fn input(rate: f64) -> Res<(Vec<f32>, Vec<f32>)> {
    let (mut l, mut r) = mut_core::analysis::stimulus("chord", rate, 4.0, 11).ok_or("the chord stimulus is missing")?;
    let mut rng = Rng::new(5);
    for i in 0..l.len() {
        l[i] = 0.5 * l[i] + (0.2 * rng.bipolar()) as f32;
        r[i] = 0.5 * r[i] + (0.2 * rng.bipolar()) as f32;
    }
    Ok((l, r))
}

fn run(source: &Source, sc: &Scenario, seconds: f64) -> Res<Stats> {
    let mut driver = source.open(sc.rate, 2, sc.block, &worst_patch(), true)?;
    let (in_l, in_r) = input(sc.rate)?;
    let (mut l, mut r) = (vec![0.0f32; sc.block], vec![0.0f32; sc.block]);
    let mut rng = Rng::new(1);
    let mut events: Vec<TimedEvent> = Vec::with_capacity(MAX_EVENTS);
    let warm_blocks = (sc.rate as usize).div_ceil(sc.block);
    let blocks = ((sc.rate * seconds) as usize / sc.block).max(64);
    let (mut hop, mut plain) = (Vec::with_capacity(blocks), Vec::with_capacity(blocks));
    let budget = sc.block as f64 / sc.rate;
    let (mut pos, mut over, mut total, mut event_count, mut allocations, mut peak) = (0usize, 0usize, 0.0f64, 0u64, 0u64, 0.0f32);
    let mut point = 0usize;
    for b in 0..warm_blocks + blocks {
        for i in 0..sc.block {
            l[i] = in_l[(pos + i) % in_l.len()];
            r[i] = in_r[(pos + i) % in_r.len()];
        }
        events.clear();
        match sc.events {
            Events::Frequent => {
                let mut at = pos.next_multiple_of(AUTOMATION_EVERY);
                while at < pos + sc.block {
                    let (id, lo, hi) = MOVING[point % MOVING.len()];
                    point += 1;
                    events.push(TimedEvent::new((at - pos) as u32, id, rng.range(lo, hi).round_if(id)));
                    at += AUTOMATION_EVERY;
                }
            }
            Events::Dense => {
                for i in 0..MAX_EVENTS {
                    let (id, lo, hi) = MOVING[i % MOVING.len()];
                    events.push(TimedEvent::new((i * sc.block / MAX_EVENTS) as u32, id, rng.range(lo, hi).round_if(id)));
                }
            }
        }
        let frames_before = driver.frames_done();
        let allocs_before = crate::alloc_events();
        let report = driver.process(&mut l, &mut r, &events)?;
        let allocs_after = crate::alloc_events();
        // A hop completes when the stream position crosses a multiple of 512.
        let has_hop = (pos + sc.block) / HOP > pos / HOP;
        if let (Some(before), Some(after)) = (frames_before, driver.frames_done()) {
            if (after > before) != has_hop {
                return Err(format!(
                    "{}: the engine completed {} frames in a block where the stream position says {}",
                    sc.name,
                    after - before,
                    has_hop
                )
                .into());
            }
        }
        pos += sc.block;
        for v in l.iter().chain(r.iter()) {
            if !v.is_finite() || v.abs() > mut_core::engine::WET_CEILING as f32 {
                return Err(format!("{} ({}): output sample {v} violates the wet bound", sc.name, source.kind()).into());
            }
            peak = peak.max(v.abs());
        }
        if b < warm_blocks {
            continue;
        }
        if has_hop { &mut hop } else { &mut plain }.push(report.seconds);
        over += usize::from(report.seconds > budget);
        total += report.seconds;
        event_count += events.len() as u64;
        allocations += allocs_after - allocs_before;
    }
    if peak == 0.0 {
        return Err(format!("{} ({}): the output was silent during the benchmark", sc.name, source.kind()).into());
    }
    if let Some(m) = driver.meter() {
        if m.dsp_faults != 0 || m.invalid_samples != 0 || m.rejected_event_sets != 0 {
            return Err(format!("{}: the engine reported a fault during the benchmark: {m:?}", sc.name).into());
        }
    }
    let mut all: Vec<f64> = hop.iter().chain(plain.iter()).copied().collect();
    Ok(Stats {
        all: quantiles(&mut all),
        with_hop: quantiles(&mut hop),
        without_hop: quantiles(&mut plain),
        over,
        realtime_factor: (blocks * sc.block) as f64 / sc.rate / total.max(1e-12),
        events_per_block: event_count as f64 / blocks as f64,
        allocations: (source.kind() == "core").then_some(allocations),
        memory_bytes: driver.memory_bytes(),
    })
}

trait RoundIf {
    fn round_if(self, id: P) -> f64;
}
impl RoundIf for f64 {
    /// Stepped parameters take whole numbers.
    fn round_if(self, id: P) -> f64 {
        if id.desc().is_stepped() {
            self.round()
        } else {
            self
        }
    }
}

pub fn cpu_model() -> String {
    std::fs::read_to_string("/proc/cpuinfo")
        .ok()
        .and_then(|s| s.lines().find(|l| l.starts_with("model name")).and_then(|l| l.split(':').nth(1)).map(|m| m.trim().to_owned()))
        .or_else(|| std::env::var("PROCESSOR_IDENTIFIER").ok())
        .unwrap_or_else(|| "unknown CPU".into())
}

/// The machine's load average as the kernel reports it (Linux), or a note that it is not available.
fn load_average() -> String {
    std::fs::read_to_string("/proc/loadavg")
        .map(|s| s.split_whitespace().take(3).collect::<Vec<_>>().join(" "))
        .unwrap_or_else(|_| "not available on this system".into())
}

/// The CPUs the scheduler may run this process on (Linux), as the kernel prints the list.
fn cpu_affinity() -> Option<String> {
    let status = std::fs::read_to_string("/proc/self/status").ok()?;
    status.lines().find_map(|l| l.strip_prefix("Cpus_allowed_list:")).map(|l| l.trim().to_owned())
}

fn kernel() -> String {
    std::fs::read_to_string("/proc/sys/kernel/osrelease").map(|s| s.trim().to_owned()).unwrap_or_default()
}

pub fn os_description() -> String {
    let kernel = kernel();
    if kernel.is_empty() {
        std::env::consts::OS.to_owned()
    } else {
        format!("{} {kernel}", std::env::consts::OS)
    }
}

/// `true` on a machine that cannot be the dedicated measurement machine by
/// its nature: WSL, or a CI runner.
fn shared_machine() -> Option<&'static str> {
    if kernel().to_lowercase().contains("microsoft") {
        Some("WSL2 (a virtual machine sharing its CPUs with Windows)")
    } else if std::env::var_os("GITHUB_ACTIONS").is_some() || std::env::var_os("CI").is_some() {
        Some("a shared CI runner")
    } else {
        None
    }
}

fn power_note() -> String {
    let governor = std::fs::read_to_string("/sys/devices/system/cpu/cpu0/cpufreq/scaling_governor").map(|s| s.trim().to_owned());
    match governor {
        Ok(g) => format!("CPU frequency governor `{g}`"),
        Err(_) => "CPU frequency governor and power plan not readable from here (not recorded)".to_owned(),
    }
}

fn us(t: f64) -> String {
    format!("{:.1}", t * 1e6)
}

fn row_all(out: &mut String, driver: &str, sc: &Scenario, s: &Stats) {
    let _ = writeln!(
        out,
        "| {} | {driver} | {} | {} | {:.1} | {} | {} | {} | {} | {} | {} | {} of {} | {:.1}× | {:.2} | {} |",
        sc.name,
        sc.rate as u32 / 1000,
        sc.block,
        1e6 * sc.block as f64 / sc.rate,
        s.all.count,
        us(s.all.p50),
        us(s.all.p95),
        us(s.all.p99),
        us(s.all.p999),
        us(s.all.max),
        s.over,
        s.all.count,
        s.realtime_factor,
        s.events_per_block,
        s.allocations.map_or("n/a".to_owned(), |a| a.to_string()),
    );
}

fn row_split(out: &mut String, driver: &str, sc: &Scenario, s: &Stats) {
    let q = |q: &Quantiles| {
        if q.count == 0 {
            "0 | – | – | – | – | –".to_owned()
        } else {
            format!("{} | {} | {} | {} | {} | {}", q.count, us(q.p50), us(q.p95), us(q.p99), us(q.p999), us(q.max))
        }
    };
    let _ =
        writeln!(out, "| {} | {driver} | {} | {} | {} | {} |", sc.name, sc.rate as u32 / 1000, sc.block, q(&s.with_hop), q(&s.without_hop));
}

const HEADER_ALL: &str = "| Scenario | Path | kHz | Block | Deadline µs | Blocks | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Over deadline | Real-time factor | Events per block | Allocations |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n";
const HEADER_SPLIT: &str = "| Scenario | Path | kHz | Block | Blocks with a hop | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Blocks without | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs |\n|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|\n";

/// The plugin binaries to measure: `--package DIR`, else the package of this
/// version in `dist/` if it exists. An explicit package that cannot be
/// loaded is an error; a missing default is reported as NOT RUN.
fn adapters(args: &Args) -> Res<(Vec<Source>, String)> {
    let (dir, explicit) = match args.get("--package") {
        Some(p) => (std::path::PathBuf::from(p), true),
        None => match crate::package::platform(None) {
            Ok(plat) => (crate::root().join("dist").join(crate::package::package_name(mut_core::VERSION, plat.os)), false),
            Err(_) => return Ok((Vec::new(), "NOT RUN: no package layout is defined for this platform".to_owned())),
        },
    };
    if !dir.is_dir() {
        if explicit {
            return Err(format!("{} is not a directory", dir.display()).into());
        }
        return Ok((
            Vec::new(),
            format!("NOT RUN: no package at `{}` (build one with `cargo xtask package`, or give `--package`)", crate::shown(&dir)),
        ));
    }
    let plat = crate::package::platform(None)?;
    crate::package::verify(&dir, &plat)?;
    let clap = ClapLibrary::load(&host::clap_path(&dir))?;
    let vst3 = Vst3Library::load(&host::vst3_path(&dir))?;
    let note = format!(
        "`{}` and `{}` of the verified package `{}`, loaded from disk and driven through `clap_entry` and `GetPluginFactory`",
        crate::package::CLAP_NAME,
        crate::package::VST3_NAME,
        crate::shown(&dir)
    );
    Ok((vec![Source::Clap(clap), Source::Vst3(vst3)], note))
}

pub fn bench(args: &Args) -> Res<()> {
    args.check(&["--seconds", "--package", "--target-minutes", "--out"], &["--enforce-target"])?;
    let seconds: f64 = args.num("--seconds", 10.0)?;
    if !(seconds.is_finite() && (0.5..=3600.0).contains(&seconds)) {
        return Err("--seconds must be between 0.5 and 3600".into());
    }
    let target_minutes: f64 = args.num("--target-minutes", 0.0)?;
    if !(target_minutes.is_finite() && (0.0..=120.0).contains(&target_minutes)) {
        return Err("--target-minutes must be between 0 and 120".into());
    }
    // The target is defined over 10 minutes of audio (TDD section 13): checked before anything runs.
    if args.flag("--enforce-target") && target_minutes < 10.0 {
        return Err("--enforce-target needs --target-minutes 10 or more: the TDD section 13 target is defined over 10 minutes".into());
    }
    let (plugins, plugin_note) = adapters(args)?;
    let mut sources = vec![Source::Core];
    sources.extend(plugins);

    let mut out = String::new();
    let _ = writeln!(out, "# Benchmark (TDD §13, MUT-06 / MUT-12)\n");
    let _ = writeln!(
        out,
        "`cargo xtask bench --seconds {seconds}{}{}`, Mutation {}.\n",
        args.get("--package").map(|p| format!(" --package {p}")).unwrap_or_default(),
        if target_minutes > 0.0 { format!(" --target-minutes {target_minutes}") } else { String::new() },
        mut_core::VERSION
    );
    let shared = shared_machine();
    let _ = writeln!(
        out,
        "**Informational, not the certification run.** {}The TDD's targets (48 kHz, 256 frames: p99 ≤ 1.6 ms, p99.9 ≤ 2.7 ms,\nno block over the 5.333 ms deadline in 10 minutes) are defined for a dedicated, disclosed x64 machine driving a real\naudio device. This is a software measurement: blocks are processed back to back on one thread at normal priority,\nfaster than real time, with whatever else the machine is doing. A block that took longer than its deadline here was\nusually pre-empted by the operating system; with an audio device it would be an xrun.\n",
        match shared {
            Some(what) => format!("This machine is {what}: its numbers cannot certify a real-time deadline. "),
            None => String::new(),
        }
    );
    let _ = writeln!(out, "## Machine\n");
    let _ = writeln!(out, "* CPU: {} ({} logical cores)", cpu_model(), std::thread::available_parallelism().map(|n| n.get()).unwrap_or(0));
    let _ = writeln!(out, "* OS: {}", os_description());
    if let Some(cpus) = cpu_affinity() {
        let _ = writeln!(out, "* CPUs this run was allowed on: {cpus}");
    }
    let _ = writeln!(out, "* Power: {}", power_note());
    let _ = writeln!(
        out,
        "* The thread is not pinned: on a CPU with performance and efficiency cores the scheduler may move it between the two\n  kinds during a run, which changes the time of the same work by a large factor from one scenario to the next."
    );
    let _ = writeln!(out, "* Load average of the machine when the run started (1, 5, 15 minutes): {}", load_average());
    let _ = writeln!(
        out,
        "* Compiler: Rust {}, target `{}`, profile: {}",
        env!("XTASK_RUSTC"),
        env!("XTASK_TARGET"),
        if cfg!(debug_assertions) {
            "**debug (not a valid measurement)**"
        } else {
            "release (opt-level 3, thin LTO, as in the workspace manifest)"
        }
    );
    let _ = writeln!(out, "* GUI: no editor is open; nothing is drawn");
    let _ = writeln!(out, "\n## What is measured\n");
    let _ = writeln!(
        out,
        "* **Patch:** the worst legal stereo stack: Warp Bend 1 (Shape 0.5), Replication 0.8, Diffusion 1 (Radius 12), Erosion 1,\n  Phase Mutation 1, Feedback 0.96 (Drift 3), Protect 0.5, Mix 1. FFT size 2048, hop 512, at every sample rate.\n* **Input:** a struck harmonic chord over broadband noise, different left and right.\n* **Automation:** one parameter point every {AUTOMATION_EVERY} samples of the stream (eight per 256 frames) at its sample offset, rotating\n  over Shape, Pivot, Interval, Density, Evolution, Drift, Protect, Wet Gain and Seed, inside ranges that keep every\n  operator at full work. The dense scenario sends {MAX_EVENTS} points in every block, the admission limit.\n* **Time:** wall clock around the process call alone (`Engine::process`, the plugin's `process`); building the host's\n  buffers and event lists is outside. The first second of audio of each run is not timed.\n* **Blocks with a hop:** blocks in which the stream position crosses a multiple of 512 samples, so an analysis frame\n  completes and the whole spectral chain runs (for the engine in this process this is checked against its frame\n  counter). With blocks of 256 frames that is every second block; with 1-frame blocks, one in 512.\n* **Paths:** `core` is `mut_core::Engine` in this process with telemetry on and a reader draining it, as with an open\n  editor. CLAP and VST3: {plugin_note}{}\n* **Allocations:** heap allocations plus frees of this process during the timed calls, counted by this tool's allocator.\n  It sees the engine in this process only; a plugin binary has its own allocator, which is checked by the counting\n  allocator of `mut06_realtime`, `mut09_clap_abi` and `mut10_vst3_abi`, not here (n/a).\n",
        if sources.len() > 1 { ". Their editor is closed, so they publish no telemetry." } else { "" }
    );
    let all = scenarios();
    let mut results: Vec<(usize, usize, Stats)> = Vec::new();
    for (si, source) in sources.iter().enumerate() {
        for (ci, sc) in all.iter().enumerate() {
            // The stress rows need fewer seconds to show what they show.
            let stats = run(source, sc, if sc.stress { seconds.min(5.0) } else { seconds })?;
            eprintln!(
                "{:5} {:30} {:3} kHz block {:4}: p50 {:8.1} p99 {:8.1} p99.9 {:8.1} max {:8.1} µs, {} over",
                source.kind(),
                sc.name,
                sc.rate as u32 / 1000,
                sc.block,
                stats.all.p50 * 1e6,
                stats.all.p99 * 1e6,
                stats.all.p999 * 1e6,
                stats.all.max * 1e6,
                stats.over
            );
            results.push((si, ci, stats));
        }
    }
    for (title, stress, text) in [
        ("Results", false, "The worst stack at the primary configuration and at the other profiled rates and block sizes."),
        (
            "Stress partitions and dense events (not a real-time claim)",
            true,
            "With blocks shorter than a hop the whole spectral work of a frame still arrives inside one block: a 16-frame block has a\ndeadline of 333 µs and a 1-frame block of 20.8 µs, and the block that completes a hop cannot meet either. The\nprimary budget does not cover such partitions (TDD §13); the rows show what they cost. 4096 events in every block\nis the admission limit, not a workload a host produces.",
        ),
    ] {
        let _ = writeln!(out, "## {title}\n\n{text}\n\n### All blocks\n");
        out.push_str(HEADER_ALL);
        for (si, ci, stats) in results.iter().filter(|r| all[r.1].stress == stress) {
            row_all(&mut out, sources[*si].kind(), &all[*ci], stats);
        }
        let _ = writeln!(out, "\n### Blocks with and without a completed analysis hop\n");
        out.push_str(HEADER_SPLIT);
        for (si, ci, stats) in results.iter().filter(|r| all[r.1].stress == stress) {
            row_split(&mut out, sources[*si].kind(), &all[*ci], stats);
        }
        out.push('\n');
    }
    let _ = writeln!(out, "## Memory\n");
    for channels in [1usize, 2] {
        let engine = mut_core::Engine::prepare(mut_core::PrepareSpec { sample_rate: 48_000.0, channels, max_block: 256 }, &worst_patch())?;
        let _ = writeln!(
            out,
            "* `Engine::memory_bytes()` of a {} engine: {} bytes ({:.1} KiB), allocated at preparation, the same at every sample rate and block size (FFT plans excluded).",
            if channels == 1 { "mono" } else { "stereo" },
            engine.memory_bytes(),
            engine.memory_bytes() as f64 / 1024.0
        );
    }
    if let Some(m) = results.first().and_then(|r| r.2.memory_bytes) {
        let _ = writeln!(out, "* The benchmarked stereo engine reported {m} bytes.");
    }

    let _ = writeln!(out, "\n## Against the TDD §13 targets (48 kHz, 256 frames)\n");
    let mut target_met = None;
    let verdict = |good: bool| if good { "within the target" } else { "ABOVE the target on this machine" };
    if target_minutes > 0.0 {
        let _ = writeln!(out, "The primary scenario again, over {target_minutes} minutes of audio per path.\n");
        out.push_str(HEADER_ALL);
        let mut lines = String::new();
        let mut split = String::new();
        let mut ok_all = true;
        for source in &sources {
            let stats = run(source, &all[0], target_minutes * 60.0)?;
            row_all(&mut out, source.kind(), &all[0], &stats);
            row_split(&mut split, source.kind(), &all[0], &stats);
            let ok = stats.all.p99 <= TARGET_P99 && stats.all.p999 <= TARGET_P999 && stats.over == 0;
            ok_all &= ok;
            let _ = writeln!(
                lines,
                "* {}: p99 {:.3} ms ({}); p99.9 {:.3} ms ({}); {} of {} blocks over the 5.333 ms deadline ({}).",
                source.kind(),
                stats.all.p99 * 1e3,
                verdict(stats.all.p99 <= TARGET_P99),
                stats.all.p999 * 1e3,
                verdict(stats.all.p999 <= TARGET_P999),
                stats.over,
                stats.all.count,
                verdict(stats.over == 0)
            );
        }
        let _ = writeln!(out, "\n{HEADER_SPLIT}{split}\n{lines}");
        target_met = Some(ok_all);
    } else {
        for (si, _, stats) in results.iter().filter(|r| r.1 == 0) {
            let _ = writeln!(
                out,
                "* {} over {seconds} s of audio: p99 {:.3} ms ({}); p99.9 {:.3} ms ({}); {} of {} blocks over the 5.333 ms deadline ({}).",
                sources[*si].kind(),
                stats.all.p99 * 1e3,
                verdict(stats.all.p99 <= TARGET_P99),
                stats.all.p999 * 1e3,
                verdict(stats.all.p999 <= TARGET_P999),
                stats.over,
                stats.all.count,
                verdict(stats.over == 0)
            );
        }
        let _ = writeln!(out, "\nThe target is defined over 10 minutes of audio; this run measured {seconds} s per scenario (`--target-minutes 10` runs the full length).");
    }
    let _ = writeln!(
        out,
        "\nWhatever the lines above say, this run {}.",
        match shared {
            Some(what) => format!("was made on {what} and is not the dedicated-hardware measurement the gate asks for"),
            None => "is the gate's measurement only if this machine was dedicated to it (nothing else running, a disclosed power plan) and the adapters' rows are present".to_owned(),
        }
    );
    let _ = writeln!(
        out,
        "\nLoad average when the run ended: {}. Other work on the machine during a run shows up in the upper percentiles and in\nthe count of blocks over the deadline; a run with a load average well above 1 is not a measurement of the plugin alone.",
        load_average()
    );
    match args.get("--out") {
        Some(path) => {
            if let Some(dir) = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
                std::fs::create_dir_all(dir)?;
            }
            std::fs::write(path, &out)?;
            println!("wrote {path}");
        }
        None => print!("{out}"),
    }
    if args.flag("--enforce-target") {
        match target_met {
            Some(true) => {}
            _ => return Err("the TDD section 13 target was not met in this run (see the report)".into()),
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quantiles_are_order_statistics() {
        let mut times: Vec<f64> = (1..=1000).rev().map(|i| i as f64).collect();
        let q = quantiles(&mut times);
        assert_eq!((q.count, q.p50, q.p95, q.p99, q.p999, q.max), (1000, 500.0, 950.0, 990.0, 999.0, 1000.0));
        assert_eq!(quantiles(&mut []).count, 0);
    }

    #[test]
    fn the_worst_patch_is_the_stack_of_the_tdd_and_the_automation_keeps_it() {
        let p = worst_patch();
        assert!(p.is_canonical());
        for (id, value) in [
            (P::WarpMix, 1.0),
            (P::WarpShape, 0.5),
            (P::Replication, 0.8),
            (P::Diffusion, 1.0),
            (P::RadiusBins, 12.0),
            (P::Erosion, 1.0),
            (P::Phase, 1.0),
            (P::Feedback, 0.96),
            (P::DriftBins, 3.0),
            (P::TransientProtect, 0.5),
            (P::Mix, 1.0),
            (P::Bypass, 0.0),
        ] {
            assert_eq!(p.get(id), value, "{}", id.desc().key);
        }
        // Feedback and Replication are at the top of their ranges: nothing was clamped down to them by accident.
        assert_eq!((P::Feedback.desc().max, P::Replication.desc().max, P::RadiusBins.desc().max), (0.96, 0.8, 12.0));
        for (id, lo, hi) in MOVING {
            let d = id.desc();
            assert!(lo >= d.min && hi <= d.max && lo < hi, "{}", d.key);
            assert!(![P::WarpMix, P::Replication, P::Diffusion, P::RadiusBins, P::Erosion, P::Phase, P::Feedback, P::Mix, P::Bypass]
                .contains(&id));
        }
    }

    /// A short run of every scenario through the engine: the split by hop is
    /// consistent with the engine's frame counter (checked inside `run`),
    /// both kinds of block occur, and the process call does not allocate.
    #[test]
    fn every_scenario_runs_through_the_engine_without_allocating() {
        for sc in scenarios() {
            let stats = run(&Source::Core, &sc, 0.1).unwrap();
            assert!(stats.all.count >= 64 && stats.with_hop.count > 0, "{}", sc.name);
            assert_eq!(stats.with_hop.count + stats.without_hop.count, stats.all.count);
            if sc.block < HOP {
                assert!(stats.without_hop.count > 0, "{}", sc.name);
            }
            assert_eq!(stats.allocations, Some(0), "{}: the engine allocated or freed during process", sc.name);
            assert!(stats.events_per_block > 0.0 && stats.realtime_factor > 0.0);
            if sc.events == Events::Dense {
                assert_eq!(stats.events_per_block, MAX_EVENTS as f64);
            } else {
                assert!((stats.events_per_block - sc.block as f64 / AUTOMATION_EVERY as f64).abs() < 0.01, "{}", sc.name);
            }
            assert_eq!(
                stats.memory_bytes,
                Some(
                    mut_core::Engine::prepare(
                        mut_core::PrepareSpec { sample_rate: sc.rate, channels: 2, max_block: sc.block },
                        &worst_patch()
                    )
                    .unwrap()
                    .memory_bytes()
                )
            );
        }
    }
}
