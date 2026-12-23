//! Mutation developer tools.
//!
//! ```text
//! cargo xtask render   --preset "Shattered Glass" | --preset-file FILE.mutationpreset
//!                      [--input chord | --input-file in.wav] [--seconds S] [--rate HZ] [--channels 1|2]
//!                      [--mix M] [--param key=value ...] [--event SECONDS:key=value ...] [--seed N]
//!                      [--tail] [--align] [--block N] --out out.wav
//! cargo xtask listen   --out artifacts/listening [--manifest docs/verification/listening-manifest.md]
//!                      [--seconds 6] [--only "PATCH NAME"] [--strict]
//! cargo xtask bench    [--seconds 10] [--package dist/<package>] [--target-minutes 10 [--enforce-target]]
//!                      [--out docs/verification/bench.md]
//! cargo xtask soak     --minutes 30 [--adapter core|clap|vst3|all] [--package dist/<package>] [--seed N]
//!                      [--log docs/verification/logs/soak.txt]
//! cargo xtask package  [--target x86_64-pc-windows-gnu] [--out dist]
//! cargo xtask install  --from dist/<package> [--clap-dir DIR] [--vst3-dir DIR] [--force]
//! cargo xtask abi-smoke --package dist/<package> [--expect-version X.Y.Z]
//!                      (or --clap <file> and/or --vst3 <bundle-or-file>; exit codes in xtask/src/abi.rs)
//! ```
//!
//! `render`: the input is a built-in stimulus (`mut_core::analysis::STIMULI`) or a mono or stereo
//! WAV file (16/24/32-bit PCM or 32-bit float). A file is processed at its own sample rate, which
//! must be one the engine supports (32 to 192 kHz); `--rate` with another value is refused:
//! nothing is ever resampled, downmixed or normalized. `--align` removes the 2048 frames of
//! latency so the output lines up with the input; `--tail` keeps feeding silence until the
//! engine is quiet (at most `TAIL_FRAMES`). The output is 32-bit float.
//!
//! Everything here runs the production engine or loads the real plugin
//! binaries through their exported entry points; nothing is simulated and
//! nothing opens an audio device.

mod abi;
mod bench;
mod host;
mod listen;
mod offline;
mod package;
mod soak;

use mut_core::params::{ParamId, Patch};
use mut_core::presets;
use mut_core::state::Preset;
use offline::RenderOptions;
use std::path::{Path, PathBuf};

pub type Res<T> = Result<T, Box<dyn std::error::Error>>;

/// The system allocator, counting every allocation and every free of the
/// calling thread. The benchmark reads the count around `Engine::process`.
struct CountingAllocator;

thread_local! {
    // Const-initialised and without a destructor: reading it never allocates.
    static ALLOC_EVENTS: std::cell::Cell<u64> = const { std::cell::Cell::new(0) };
}

fn count_alloc_event() {
    // `try_with`: a thread that is shutting down may free memory after its thread-locals are gone.
    let _ = ALLOC_EVENTS.try_with(|c| c.set(c.get() + 1));
}

// SAFETY: every call is forwarded unchanged to the system allocator, which
// upholds the `GlobalAlloc` contract; the counter is a plain thread-local
// integer and never allocates or unwinds.
unsafe impl std::alloc::GlobalAlloc for CountingAllocator {
    unsafe fn alloc(&self, layout: std::alloc::Layout) -> *mut u8 {
        count_alloc_event();
        // SAFETY: the caller's contract is passed on as is.
        unsafe { std::alloc::System.alloc(layout) }
    }
    unsafe fn dealloc(&self, ptr: *mut u8, layout: std::alloc::Layout) {
        count_alloc_event();
        // SAFETY: the caller's contract is passed on as is.
        unsafe { std::alloc::System.dealloc(ptr, layout) }
    }
    unsafe fn alloc_zeroed(&self, layout: std::alloc::Layout) -> *mut u8 {
        count_alloc_event();
        // SAFETY: the caller's contract is passed on as is.
        unsafe { std::alloc::System.alloc_zeroed(layout) }
    }
    unsafe fn realloc(&self, ptr: *mut u8, layout: std::alloc::Layout, new_size: usize) -> *mut u8 {
        count_alloc_event();
        // SAFETY: the caller's contract is passed on as is.
        unsafe { std::alloc::System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static ALLOCATOR: CountingAllocator = CountingAllocator;

/// Heap allocations, reallocations and frees made by the calling thread so far.
pub fn alloc_events() -> u64 {
    ALLOC_EVENTS.with(|c| c.get())
}

/// Longest audio a single `render` call accepts or produces, in seconds.
pub const MAX_RENDER_SECONDS: f64 = 1800.0;

/// Minimal `--key value` argument reader.
pub struct Args(pub Vec<String>);

impl Args {
    pub fn get(&self, key: &str) -> Option<&str> {
        self.0.iter().position(|a| a == key).and_then(|i| self.0.get(i + 1)).map(|s| s.as_str())
    }
    pub fn all(&self, key: &str) -> Vec<&str> {
        self.0.iter().enumerate().filter(|(_, a)| *a == key).filter_map(|(i, _)| self.0.get(i + 1)).map(|s| s.as_str()).collect()
    }
    pub fn flag(&self, key: &str) -> bool {
        self.0.iter().any(|a| a == key)
    }
    pub fn num<T: std::str::FromStr>(&self, key: &str, default: T) -> Res<T> {
        match self.get(key) {
            Some(v) => v.parse().map_err(|_| format!("{key}: `{v}` is not a valid number").into()),
            None => Ok(default),
        }
    }
    /// Refuses options the command does not have (a misspelt option must not
    /// be ignored) and options that are missing their value. `valued` take
    /// one argument, `flags` none.
    pub fn check(&self, valued: &[&str], flags: &[&str]) -> Res<()> {
        let mut i = 0;
        while i < self.0.len() {
            let a = self.0[i].as_str();
            if valued.contains(&a) {
                if i + 1 >= self.0.len() {
                    return Err(format!("{a} needs a value").into());
                }
                i += 2;
            } else if flags.contains(&a) {
                i += 1;
            } else {
                return Err(format!("unknown option `{a}` (options: {})", [valued, flags].concat().join(", ")).into());
            }
        }
        Ok(())
    }
}

/// Repository root (the directory that holds the workspace manifest).
/// A path as reports show it: relative to the workspace when it is inside
/// it, so that a report does not carry the directory layout of the machine
/// it was made on.
pub fn shown(path: &std::path::Path) -> String {
    let absolute = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
    match (std::fs::canonicalize(root()), absolute) {
        (Ok(root), absolute) if absolute.starts_with(&root) => absolute.strip_prefix(&root).unwrap_or(&absolute).display().to_string(),
        _ => path.display().to_string(),
    }
}

pub fn root() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).parent().expect("xtask lives in the workspace").to_path_buf()
}

/// The commit the tool was run from and whether the tree had changes
/// (`("unknown", false)` outside a git checkout).
pub fn revision() -> (String, bool) {
    let run = |args: &[&str]| std::process::Command::new("git").args(args).current_dir(root()).output().ok().filter(|o| o.status.success());
    let Some(head) = run(&["rev-parse", "HEAD"]) else { return ("unknown".into(), false) };
    let dirty = run(&["status", "--porcelain"]).is_some_and(|o| !o.stdout.is_empty());
    (String::from_utf8_lossy(&head.stdout).trim().to_owned(), dirty)
}

/// The patch a command line asks for: `--preset NAME` (a factory preset) or
/// `--preset-file FILE` (a `.mutationpreset` document), default the neutral
/// default patch; then `--param key=value` overrides in plain units and
/// `--mix M`. Returns the patch and a description of where it came from.
pub fn patch_from(args: &Args) -> Res<(Patch, String)> {
    let (mut patch, mut what) = match (args.get("--preset"), args.get("--preset-file")) {
        (Some(_), Some(_)) => return Err("give --preset or --preset-file, not both".into()),
        (Some(name), None) => {
            let p = presets::find(name).ok_or_else(|| {
                format!("unknown factory preset `{name}` (factory presets: {})", presets::FACTORY.map(|p| p.name).join(", "))
            })?;
            (p.patch(), format!("factory preset `{}`", p.name))
        }
        (None, Some(file)) => {
            let bytes = std::fs::read(file).map_err(|e| format!("{file}: {e}"))?;
            let p = Preset::from_bytes(&bytes).map_err(|e| format!("{file}: not a valid Mutation preset: {e}"))?;
            (p.patch, format!("preset file `{file}` (`{}`)", p.name))
        }
        (None, None) => (Patch::default(), "the default patch (neutral)".to_owned()),
    };
    let mut pairs: Vec<(String, String)> = Vec::new();
    for kv in args.all("--param") {
        let (k, val) = kv.split_once('=').ok_or("--param expects key=value (plain units)")?;
        pairs.push((k.to_owned(), val.to_owned()));
    }
    if let Some(mix) = args.get("--mix") {
        pairs.push(("mix".to_owned(), mix.to_owned()));
    }
    for (k, val) in pairs {
        let (id, plain) = parse_assignment(&k, &val)?;
        patch.set(id, plain);
        what.push_str(&format!(", {k}={plain}"));
    }
    Ok((patch, what))
}

/// `key`, `value` → a parameter and an exact, in-range plain value. Nothing
/// is clamped or rounded here: a value the state format would refuse is an
/// error.
pub fn parse_assignment(key: &str, value: &str) -> Res<(ParamId, f64)> {
    let id = ParamId::from_key(key).ok_or_else(|| {
        format!("unknown parameter key `{key}` (keys: {})", mut_core::DESCRIPTORS.iter().map(|d| d.key).collect::<Vec<_>>().join(", "))
    })?;
    let plain: f64 = value.parse().map_err(|_| format!("{key}: `{value}` is not a number"))?;
    let d = id.desc();
    if !d.accepts_exact(plain) {
        return Err(format!(
            "{key}={value} is not a valid value ({} … {}{})",
            d.min,
            d.max,
            if d.is_stepped() { ", whole numbers" } else { "" }
        )
        .into());
    }
    Ok((id, plain))
}

fn render(args: &Args) -> Res<()> {
    args.check(
        &[
            "--preset",
            "--preset-file",
            "--input",
            "--input-file",
            "--seconds",
            "--rate",
            "--channels",
            "--mix",
            "--param",
            "--event",
            "--block",
            "--seed",
            "--out",
        ],
        &["--tail", "--align"],
    )?;
    let (patch, what) = patch_from(args)?;
    let out = PathBuf::from(args.get("--out").ok_or("--out <wav> is required")?);
    let channels_arg: Option<usize> = match args.get("--channels") {
        None => None,
        Some("1") => Some(1),
        Some("2") => Some(2),
        Some(other) => return Err(format!("--channels must be 1 or 2, not `{other}`").into()),
    };
    let seconds_arg: Option<f64> = match args.get("--seconds") {
        Some(_) => Some(args.num("--seconds", 0.0)?),
        None => None,
    };
    if let Some(s) = seconds_arg {
        if !(s.is_finite() && s > 0.0 && s <= MAX_RENDER_SECONDS) {
            return Err(format!("--seconds must be above 0 and at most {MAX_RENDER_SECONDS}").into());
        }
    }
    let (input, rate, source) = match (args.get("--input"), args.get("--input-file")) {
        (Some(_), Some(_)) => return Err("give --input or --input-file, not both".into()),
        (_, Some(file)) => {
            let (mut audio, file_rate, format) = offline::read_wav(Path::new(file))?;
            // The file's rate is the processing rate. Nothing is resampled.
            if let Some(asked) = args.get("--rate") {
                let asked: f64 = asked.parse().map_err(|_| format!("--rate: `{asked}` is not a number"))?;
                if asked != file_rate as f64 {
                    return Err(format!(
                        "{file} is sampled at {file_rate} Hz but --rate {asked} was given; this tool never resamples: omit --rate or convert the file first"
                    )
                    .into());
                }
            }
            if let Some(s) = seconds_arg {
                audio.truncate((s * file_rate as f64).round() as usize);
            }
            match (channels_arg, audio.channels()) {
                (Some(2), 1) => audio.r = audio.l.clone(),
                (Some(1), 2) => {
                    return Err(format!(
                        "{file} is stereo and --channels 1 was given; this tool never downmixes: omit --channels or give a mono file"
                    )
                    .into())
                }
                _ => {}
            }
            (audio, file_rate as f64, format!("file `{file}` ({format})"))
        }
        (name, None) => {
            let name = name.unwrap_or("chord");
            let rate: f64 = args.num("--rate", 48_000.0)?;
            let seconds = seconds_arg.unwrap_or(10.0);
            let seed: u64 = args.num("--seed", offline::STIMULUS_SEED)?;
            let audio = offline::stimulus(name, rate, seconds, seed, channels_arg.unwrap_or(2))?;
            (
                audio,
                rate,
                format!("built-in stimulus `{name}` (seed {seed}): {}", mut_core::analysis::stimulus_description(name).unwrap_or("")),
            )
        }
    };
    let mut timeline = Vec::new();
    for spec in args.all("--event") {
        let (at, kv) = spec.split_once(':').ok_or("--event expects SECONDS:key=value")?;
        let (k, v) = kv.split_once('=').ok_or("--event expects SECONDS:key=value")?;
        let at: f64 = at.parse().map_err(|_| format!("--event: `{at}` is not a time in seconds"))?;
        if !(at.is_finite() && at >= 0.0) {
            return Err("--event: the time must be zero or more seconds".into());
        }
        let (id, plain) = parse_assignment(k, v)?;
        timeline.push(((at * rate).round() as u64, id, plain));
    }
    timeline.sort_by_key(|e| e.0);
    let block: usize = args.num("--block", 512)?;
    let options = RenderOptions { block, align: args.flag("--align"), tail: args.flag("--tail") };
    let rendered = offline::render(&patch, rate, &input, &timeline, &options)?;
    offline::write_wav(&out, &rendered.audio, rate as u32)?;
    let m = &rendered.meter;
    println!(
        "wrote {} ({} channel(s), {} frames, {:.3} s at {} Hz, 32-bit float, not normalized)",
        out.display(),
        rendered.audio.channels(),
        rendered.audio.len(),
        rendered.audio.len() as f64 / rate,
        rate
    );
    println!("  patch:  {what}");
    println!(
        "  input:  {source}; {} frames, RMS {:.6} ({:.2} dBFS), peak {:.6} ({:.2} dBFS)",
        input.len(),
        input.rms(),
        db(input.rms()),
        input.peak(),
        db(input.peak())
    );
    println!(
        "  output: RMS {:.6} ({:.2} dBFS), peak {:.6} ({:.2} dBFS); latency {} frames{}; tail appended: {} frames{}",
        rendered.audio.rms(),
        db(rendered.audio.rms()),
        rendered.audio.peak(),
        db(rendered.audio.peak()),
        mut_core::LATENCY_FRAMES,
        if options.align { " (removed: the output lines up with the input)" } else { " (not removed: the output starts 2048 frames late)" },
        rendered.tail_frames,
        if options.tail {
            if rendered.quiet {
                ", the engine was quiet at the end"
            } else {
                ", the engine was NOT quiet at the end"
            }
        } else {
            ""
        },
    );
    println!(
        "  counters: {} wet samples changed by the ceiling (protection), {} invalid input samples, {} DSP faults, {} rejected event sets, {} ignored events; {} timed events applied",
        m.protected_samples,
        m.invalid_samples,
        m.dsp_faults,
        m.rejected_event_sets,
        m.ignored_events,
        timeline.len()
    );
    if m.dsp_faults != 0 || m.rejected_event_sets != 0 {
        return Err("the engine reported a DSP fault or rejected an event set during an offline render".into());
    }
    if options.tail && !rendered.quiet {
        return Err(format!("the engine was not quiet {} frames after the input ended", mut_core::TAIL_FRAMES).into());
    }
    Ok(())
}

/// Linear amplitude to decibels, floored at -200 dB for printing.
pub fn db(a: f64) -> f64 {
    mut_core::analysis::db(a).max(-200.0)
}

fn usage() {
    eprintln!("usage: cargo xtask <render|listen|bench|soak|package|install|abi-smoke> [options]\nsee xtask/src/main.rs for the options of each command");
}

fn main() {
    let mut argv: Vec<String> = std::env::args().skip(1).collect();
    if argv.is_empty() {
        usage();
        std::process::exit(2);
    }
    let cmd = argv.remove(0);
    let args = Args(argv);
    let result = match cmd.as_str() {
        "render" => render(&args),
        "listen" => listen::run(&args),
        "bench" => bench::bench(&args),
        "soak" => soak::soak(&args),
        "package" => package::package(&args),
        "install" => package::install(&args),
        "abi-smoke" => abi::run(&args),
        _ => {
            usage();
            std::process::exit(2);
        }
    };
    if let Err(e) = result {
        eprintln!("xtask {cmd}: {e}");
        std::process::exit(1);
    }
}
