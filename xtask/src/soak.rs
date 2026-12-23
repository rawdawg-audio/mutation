//! The soak run (TDD section 11, MUT-12): the engine, and each real plugin
//! binary through its ABI, for a wall-clock duration under seeded random
//! input, automation and state loads, with every block checked.
//!
//! A case is a sequence of rounds. A round is one fresh instance and is a
//! pure function of its seed: the sample rate, the layout, the patch, every
//! block size, every input sample, every event and every state load come
//! from one generator. That is what makes the replay check possible: the
//! start of every round is run a second time on a new instance and must
//! produce the same output hash.
//!
//! This is a software run on whatever machine executes it; it involves no
//! audio device and no host application.

use crate::bench::{cpu_model, os_description, worst_patch};
use crate::host::{self, ClapLibrary, Driver, Source, Vst3Library};
use crate::{Args, Res};
use mut_core::analysis::Rng;
use mut_core::engine::{INPUT_LIMIT, WET_CEILING};
use mut_core::events::TimedEvent;
use mut_core::params::{ParamId as P, Patch, DESCRIPTORS};
use mut_core::state::{state_from_bytes, state_to_bytes};
use sha2::{Digest, Sha256};
use std::time::{Duration, Instant};

const RATES: [f64; 7] = [32_000.0, 44_100.0, 48_000.0, 88_200.0, 96_000.0, 176_400.0, 192_000.0];
const BLOCKS: [usize; 9] = [1, 7, 64, 127, 256, 511, 512, 1024, 4096];
const MAX_BLOCK: usize = 4096;
/// Audio per round before its closing silence, in seconds.
const ROUND_SECONDS: f64 = 20.0;
/// Frames at the start of every round that are rendered twice and compared.
const REPLAY_FRAMES: u64 = 262_144;
/// Largest accepted growth of the resident set after warm-up, in KiB.
pub const RSS_BOUND_KIB: i64 = 16 * 1024;
/// Rounds before the resident set is first sampled.
const WARM_ROUNDS: u32 = 3;
/// Instances created, run for one block and destroyed at the start of a case.
const LIFECYCLES: usize = 64;

/// The parameters the worst-stack rounds automate (the amounts that make the
/// stack the worst case stay where they are).
const SECONDARY: [P; 9] =
    [P::WarpShape, P::PivotHz, P::IntervalSt, P::Density, P::EvolutionHz, P::DriftBins, P::TransientProtect, P::WetGainDb, P::Seed];

/// A state document cut off in the middle.
const TRUNCATED: &[u8] = b"{\"kind\":\"mutation-state\",\"version\":1,\"params\":{\"warp_mode\":1";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Mode {
    /// The worst stack; only secondary controls move. Mix 1: output is the wet signal.
    WorstStack,
    /// Random patches, automation and state loads with Mix 1 and Bypass 0: output is the wet signal.
    RandomWet,
    /// Everything random, Mix and Bypass included: output is a mix of dry and wet.
    RandomFree,
}

#[derive(Clone, Copy, Debug)]
struct Plan {
    seed: u64,
    rate: f64,
    channels: usize,
    mode: Mode,
}

fn plan(case_seed: u64, round: u32) -> Plan {
    Plan {
        seed: case_seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(round as u64),
        rate: RATES[round as usize % RATES.len()],
        channels: 1 + round as usize % 2,
        mode: [Mode::WorstStack, Mode::RandomWet, Mode::RandomFree][round as usize % 3],
    }
}

fn random_patch(rng: &mut Rng, mode: Mode) -> Patch {
    let mut patch = if mode == Mode::WorstStack { worst_patch() } else { Patch::default() };
    for d in DESCRIPTORS.iter() {
        let moves = match mode {
            Mode::WorstStack => SECONDARY.contains(&d.id),
            Mode::RandomWet => d.id != P::Mix && d.id != P::Bypass,
            Mode::RandomFree => true,
        };
        if moves {
            patch.set(d.id, d.to_plain(rng.unit()));
        }
    }
    if mode != Mode::RandomFree {
        patch.set(P::Mix, 1.0);
        patch.set(P::Bypass, 0.0);
    }
    patch
}

fn random_event(rng: &mut Rng, mode: Mode, offset: u32) -> TimedEvent {
    let id = match mode {
        Mode::WorstStack => SECONDARY[rng.below(SECONDARY.len())],
        Mode::RandomWet => loop {
            let id = DESCRIPTORS[rng.below(DESCRIPTORS.len())].id;
            if id != P::Mix && id != P::Bypass {
                break id;
            }
        },
        Mode::RandomFree => DESCRIPTORS[rng.below(DESCRIPTORS.len())].id,
    };
    let d = id.desc();
    // Mostly inside the range; sometimes far outside it (finite: the engine clamps).
    let value = match rng.below(12) {
        0 if mode != Mode::WorstStack => d.max + 1.0e3,
        1 if mode != Mode::WorstStack => d.min - 1.0e3,
        2 => d.min,
        3 => d.max,
        _ => d.to_plain(rng.unit()),
    };
    TimedEvent { offset, id: id.id(), value }
}

#[derive(Clone, Copy, PartialEq, Debug)]
enum Signal {
    Noise,
    Tone,
    /// Square wave at the input limit: the extreme legal level.
    Extreme,
    Subnormal,
    Silence,
    /// Noise with NaN, infinities and samples far beyond the input limit.
    Invalid,
}

struct Generator {
    signal: Signal,
    left: usize,
    level: f64,
    step: f64,
    phase: f64,
    period: usize,
    count: usize,
}

impl Generator {
    fn new() -> Generator {
        Generator { signal: Signal::Silence, left: 0, level: 0.0, step: 0.0, phase: 0.0, period: 1, count: 0 }
    }

    fn next_segment(&mut self, rng: &mut Rng, rate: f64) {
        self.signal = match rng.below(16) {
            0..=5 => Signal::Noise,
            6..=8 => Signal::Tone,
            9..=10 => Signal::Extreme,
            11 => Signal::Subnormal,
            12..=13 => Signal::Silence,
            _ => Signal::Invalid,
        };
        self.level = [1.0e-3, 0.1, 0.5, 1.0, 4.0, INPUT_LIMIT as f64][rng.below(6)];
        self.left = match self.signal {
            Signal::Invalid => 64 + rng.below(1985),
            _ => (rng.range(0.05, 1.5) * rate) as usize,
        };
        self.step = std::f64::consts::TAU * rng.range(20.0, 0.45 * rate) / rate;
        self.period = 1 + rng.below(2000);
    }

    /// Fills one block and returns how many of its samples are invalid
    /// input (NaN, infinite or beyond the input limit) in the channels in use.
    fn fill(&mut self, rng: &mut Rng, rate: f64, left: &mut [f32], right: &mut [f32], channels: usize) -> u64 {
        let mut invalid = 0u64;
        for i in 0..left.len() {
            if self.left == 0 {
                self.next_segment(rng, rate);
            }
            self.left -= 1;
            self.count += 1;
            let sample = |rng: &mut Rng, channel: usize| -> f32 {
                match self.signal {
                    Signal::Noise => (self.level * rng.bipolar()) as f32,
                    Signal::Tone => (self.level * (self.phase + channel as f64).sin()) as f32,
                    Signal::Extreme => {
                        if (self.count / self.period + channel) % 2 == 0 {
                            INPUT_LIMIT
                        } else {
                            -INPUT_LIMIT
                        }
                    }
                    Signal::Subnormal => {
                        if rng.below(2) == 0 {
                            1.0e-40
                        } else {
                            -1.0e-40
                        }
                    }
                    Signal::Silence => 0.0,
                    Signal::Invalid => match rng.below(16) {
                        0 => f32::NAN,
                        1 => f32::INFINITY,
                        2 => f32::NEG_INFINITY,
                        3 => 1.0e30,
                        4 => -1.0e30,
                        5 => INPUT_LIMIT * 1.125,
                        _ => (0.5 * rng.bipolar()) as f32,
                    },
                }
            };
            left[i] = sample(rng, 0);
            right[i] = sample(rng, 1);
            self.phase += self.step;
            let bad = |v: f32| u64::from(!v.is_finite() || v.abs() > INPUT_LIMIT);
            invalid += bad(left[i]) + if channels == 2 { bad(right[i]) } else { 0 };
        }
        invalid
    }
}

#[derive(Default, Debug)]
struct RoundResult {
    blocks: u64,
    frames: u64,
    peak_wet: f32,
    peak_free: f32,
    invalid_injected: u64,
    events: u64,
    state_loads: u64,
    refused_loads: u64,
    /// Silent frames fed before the driver first said quiet.
    tail_frames: u64,
    /// Hash of the output of the first [`REPLAY_FRAMES`] frames (to the end of the block that reaches them).
    prefix_hash: Option<[u8; 32]>,
    protected: u64,
}

/// Runs one round on a fresh instance. With `replay`, stops once the prefix
/// hash is known.
fn run_round(source: &Source, plan: &Plan, replay: bool) -> Res<RoundResult> {
    let mut rng = Rng::new(plan.seed);
    let patch = random_patch(&mut rng, plan.mode);
    let mut driver = source.open(plan.rate, plan.channels, MAX_BLOCK, &patch, true)?;
    let what = |driver: &dyn Driver| {
        format!("{} round seed {} ({:?}, {} Hz, {} ch)", driver.kind(), plan.seed, plan.mode, plan.rate, plan.channels)
    };
    let bound = if plan.mode == Mode::RandomFree { INPUT_LIMIT } else { WET_CEILING as f32 };
    let mut result = RoundResult::default();
    let mut hasher = Sha256::new();
    let (mut l, mut r) = (vec![0.0f32; MAX_BLOCK], vec![0.0f32; MAX_BLOCK]);
    let mut events: Vec<TimedEvent> = Vec::new();
    let mut generator = Generator::new();
    let round_frames = (ROUND_SECONDS * plan.rate) as u64;
    let tail = mut_core::TAIL_FRAMES as u64;
    // Phase 0: silence into a fresh instance, no events (nothing may come out, and it is quiet).
    // Phase 1: the random programme. Phase 2: silence for the documented tail, with events during
    // its first quarter only. Phase 3: silence after it (exact zero, quiet).
    //
    // The engine's `quiet` says that nothing is left to sound. A plugin's "quiet" (CLAP sleep,
    // VST3 silence flags) may also wait until every control has stopped moving, so that nothing
    // changes while the host does not call it: that is why the events stop early in phase 2, and
    // why a plugin is asked for quiet at the end of phase 3, the engine exactly at the bound.
    let strict = driver.kind() == "core";
    let (mut phase, mut phase_frames, mut quiet) = (0u8, 0u64, false);
    loop {
        let mut n = BLOCKS[rng.below(BLOCKS.len())];
        if phase == 2 {
            // The last block of the tail ends exactly on the documented bound, where quiet is due.
            n = n.min((tail - phase_frames) as usize);
        }
        let (bl, br) = (&mut l[..n], &mut r[..n]);
        if phase == 1 {
            result.invalid_injected += generator.fill(&mut rng, plan.rate, bl, br, plan.channels);
        } else {
            bl.fill(0.0);
            br.fill(0.0);
        }
        events.clear();
        // The generator is asked the same questions in every phase, so a round is one programme
        // whatever is done with the answers.
        let mut offsets: Vec<u32> = (0..rng.below(10)).map(|_| rng.below(n) as u32).collect();
        offsets.sort_unstable();
        let with_events = phase == 1 || (phase == 2 && phase_frames < tail / 4);
        for at in offsets {
            let event = random_event(&mut rng, plan.mode, at);
            if with_events {
                events.push(event);
            }
        }
        if phase == 1 {
            match rng.below(200) {
                0 => {
                    let next = random_patch(&mut rng, plan.mode);
                    driver.load_state(&state_to_bytes(&next)).map_err(|e| format!("{}: a valid state was refused: {e}", what(&*driver)))?;
                    result.state_loads += 1;
                }
                1 => {
                    // A corrupt document is refused as a whole and changes nothing.
                    let before = driver.save_state()?;
                    if driver.load_state(TRUNCATED).is_ok() {
                        return Err(format!("{}: a truncated state document was accepted", what(&*driver)).into());
                    }
                    if driver.save_state()? != before {
                        return Err(format!("{}: a refused state changed the patch", what(&*driver)).into());
                    }
                    state_from_bytes(&before).map_err(|e| format!("{}: the saved state is not a valid document: {e}", what(&*driver)))?;
                    result.refused_loads += 1;
                }
                _ => {}
            }
        }
        result.events += events.len() as u64;
        let report = driver.process(bl, br, &events).map_err(|e| format!("{}: block {}: {e}", what(&*driver), result.blocks))?;
        let used: &[&[f32]] = if plan.channels == 2 { &[&*bl, &*br] } else { &[&*bl] };
        for channel in used {
            for v in channel.iter() {
                if !v.is_finite() || v.abs() > bound {
                    return Err(format!("{}: block {}: output sample {v} violates the bound {bound}", what(&*driver), result.blocks).into());
                }
                if (phase == 0 || phase == 3) && *v != 0.0 {
                    return Err(format!(
                        "{}: block {}: output {v:e} {}",
                        what(&*driver),
                        result.blocks,
                        if phase == 0 { "out of silence on a fresh instance" } else { "after the documented tail of silence" }
                    )
                    .into());
                }
                if plan.mode == Mode::RandomFree {
                    result.peak_free = result.peak_free.max(v.abs());
                } else {
                    result.peak_wet = result.peak_wet.max(v.abs());
                }
            }
            if result.prefix_hash.is_none() {
                for v in channel.iter() {
                    hasher.update(v.to_bits().to_le_bytes());
                }
            }
        }
        result.blocks += 1;
        result.frames += n as u64;
        phase_frames += n as u64;
        if result.prefix_hash.is_none() && result.frames >= REPLAY_FRAMES {
            result.prefix_hash = Some(hasher.finalize_reset().into());
            if replay {
                return Ok(result);
            }
        }
        match phase {
            0 => {
                if !report.quiet {
                    return Err(format!("{}: a fresh instance fed silence, with no event, does not report quiet", what(&*driver)).into());
                }
                if phase_frames >= 4096 {
                    (phase, phase_frames) = (1, 0);
                }
            }
            1 => {
                if phase_frames >= round_frames {
                    (phase, phase_frames, quiet) = (2, 0, false);
                }
            }
            2 => {
                if report.quiet && !quiet {
                    quiet = true;
                    result.tail_frames = phase_frames;
                }
                if !report.quiet && quiet {
                    if strict || !with_events {
                        return Err(
                            format!("{}: quiet was reported and then withdrawn while the input stayed silent", what(&*driver)).into()
                        );
                    }
                    // A plugin whose controls were moved again is awake again; its output is still checked.
                    quiet = false;
                }
                if phase_frames >= tail {
                    if strict && !quiet {
                        return Err(format!(
                            "{}: not quiet after {phase_frames} frames of silence (the documented tail is {tail})",
                            what(&*driver)
                        )
                        .into());
                    }
                    (phase, phase_frames) = (3, 0);
                }
            }
            _ => {
                if report.quiet && !quiet {
                    quiet = true;
                    result.tail_frames = tail + phase_frames;
                }
                if !report.quiet && quiet {
                    return Err(format!(
                        "{}: quiet was withdrawn after the tail while the input stayed silent and no event arrived",
                        what(&*driver)
                    )
                    .into());
                }
                if phase_frames >= 16_384 {
                    if !quiet {
                        return Err(format!(
                            "{}: no quiet reported {} frames after the input ended and {} frames after the last event",
                            what(&*driver),
                            tail + phase_frames,
                            tail - tail / 4 + phase_frames
                        )
                        .into());
                    }
                    break;
                }
            }
        }
    }
    if let Some(m) = driver.meter() {
        if m.dsp_faults != 0 || m.rejected_event_sets != 0 || m.ignored_events != 0 {
            return Err(format!(
                "{}: the engine counted {} DSP faults, {} rejected event sets, {} ignored events",
                what(&*driver),
                m.dsp_faults,
                m.rejected_event_sets,
                m.ignored_events
            )
            .into());
        }
        if m.invalid_samples != result.invalid_injected {
            return Err(format!(
                "{}: {} invalid input samples were injected and the engine counted {}",
                what(&*driver),
                result.invalid_injected,
                m.invalid_samples
            )
            .into());
        }
        if !m.quiet {
            return Err(format!("{}: the meter does not say quiet at the end of the round", what(&*driver)).into());
        }
        result.protected = m.protected_samples;
    }
    Ok(result)
}

fn rss_kib() -> Option<u64> {
    let statm = std::fs::read_to_string("/proc/self/statm").ok()?;
    let pages: u64 = statm.split_whitespace().nth(1)?.parse().ok()?;
    Some(pages * 4)
}

/// Creates, runs for one block and destroys instances in every layout.
fn lifecycles(source: &Source) -> Res<Option<i64>> {
    let mut before = None;
    let (mut l, mut r) = (vec![0.25f32; 256], vec![-0.25f32; 256]);
    for i in 0..8 + LIFECYCLES {
        if i == 8 {
            before = rss_kib();
        }
        let mut driver = source.open(RATES[i % RATES.len()], 1 + i % 2, 256, &worst_patch(), true)?;
        driver.process(&mut l, &mut r, &[])?;
        let state = driver.save_state()?;
        state_from_bytes(&state).map_err(|e| format!("{}: the saved state is not a valid document: {e}", source.kind()))?;
    }
    Ok(match (before, rss_kib()) {
        (Some(a), Some(b)) => Some(b as i64 - a as i64),
        _ => None,
    })
}

fn run_case(source: &Source, minutes: f64, seed: u64, say: &mut dyn FnMut(String)) -> Res<()> {
    let kind = source.kind();
    let deadline = Instant::now() + Duration::from_secs_f64(minutes * 60.0);
    say(format!("{kind}: {minutes} minutes, seed {seed}"));
    let growth = lifecycles(source)?;
    say(format!(
        "{kind}: {LIFECYCLES} instances created, run and destroyed after 8 warm-up instances; resident set change {}",
        growth.map_or("NOT CHECKED (not available on this system)".to_owned(), |g| format!("{g} KiB"))
    ));
    if growth.is_some_and(|g| g > RSS_BOUND_KIB / 4) {
        return Err(
            format!("{kind}: creating and destroying {LIFECYCLES} instances grew the resident set by {} KiB", growth.unwrap_or(0)).into()
        );
    }
    let mut total = RoundResult::default();
    let (mut rounds, mut warm_rss, mut longest_tail, mut replays) = (0u32, None, 0u64, 0u32);
    let mut next_report = Instant::now() + Duration::from_secs(300);
    let mut covered: Vec<(u32, usize, Mode)> = Vec::new();
    while Instant::now() < deadline {
        let p = plan(seed, rounds);
        let first = run_round(source, &p, false)?;
        let again = run_round(source, &p, true)?;
        if first.prefix_hash.is_none() || first.prefix_hash != again.prefix_hash {
            return Err(format!(
                "{kind}: round seed {} ({:?}, {} Hz, {} ch) is not deterministic: the first {REPLAY_FRAMES} frames hash differently on a second instance",
                p.seed, p.mode, p.rate, p.channels
            )
            .into());
        }
        replays += 1;
        total.blocks += first.blocks + again.blocks;
        total.frames += first.frames + again.frames;
        total.peak_wet = total.peak_wet.max(first.peak_wet);
        total.peak_free = total.peak_free.max(first.peak_free);
        total.invalid_injected += first.invalid_injected;
        total.events += first.events;
        total.state_loads += first.state_loads;
        total.refused_loads += first.refused_loads;
        total.protected += first.protected;
        longest_tail = longest_tail.max(first.tail_frames);
        if !covered.contains(&(p.rate as u32, p.channels, p.mode)) {
            covered.push((p.rate as u32, p.channels, p.mode));
        }
        rounds += 1;
        if rounds == WARM_ROUNDS {
            warm_rss = rss_kib();
        }
        if Instant::now() >= next_report {
            next_report += Duration::from_secs(300);
            say(format!(
                "  {kind}: {rounds} rounds, {} blocks, {:.2} hours of audio at the rounds' rates, resident set {}",
                total.blocks,
                total.frames as f64 / 48_000.0 / 3600.0,
                rss_kib().map_or_else(|| "not available".to_owned(), |kib| format!("{kib} KiB"))
            ));
        }
    }
    if rounds == 0 {
        return Err(format!("{kind}: no round was run: nothing was checked").into());
    }
    let mono = covered.iter().filter(|c| c.1 == 1).count();
    say(format!(
        "{kind}: finished {rounds} rounds ({} instances), {} blocks, {} frames; {} of the 42 combinations of 7 sample rates, mono/stereo and 3 modes ({mono} mono, {} stereo)",
        2 * rounds,
        total.blocks,
        total.frames,
        covered.len(),
        covered.len() - mono
    ));
    say(format!(
        "{kind}: {} timed events, {} state loads, {} corrupt states refused without effect, {} invalid input samples injected{}",
        total.events,
        total.state_loads,
        total.refused_loads,
        total.invalid_injected,
        if kind == "core" {
            format!(
                " and counted exactly by the engine, 0 DSP faults, 0 rejected event sets; the ceiling changed {} wet samples",
                total.protected
            )
        } else {
            " (the plugin's counters cannot be read through the ABI; its output was checked)".to_owned()
        }
    ));
    say(format!(
        "{kind}: every output sample finite; largest output where the output is the wet signal (Mix 1) {:.6} (bound {WET_CEILING}); largest in the free-mix rounds {:.4} (bound {INPUT_LIMIT})",
        total.peak_wet, total.peak_free
    ));
    say(format!(
        "{kind}: silence in, silence out and quiet on every fresh instance; after every round the output was exactly zero from the documented tail of {} frames on, and {} was reported within {longest_tail} frames of silence at most{}",
        mut_core::TAIL_FRAMES,
        match kind {
            "core" => "quiet",
            "CLAP" => "sleep (CLAP_PROCESS_SLEEP)",
            _ => "silence on every output channel (the VST3 silence flags)",
        },
        if kind == "core" { "" } else { " (a plugin may also wait for its controls to settle; the events stop a quarter of the way into the tail)" }
    ));
    say(format!(
        "{kind}: deterministic replay: the first {REPLAY_FRAMES} frames of all {replays} rounds hashed identically on a second instance"
    ));
    // Growth is measured from the end of the warm-up rounds to the end of the run: only when a round ran after them.
    let growth = match (warm_rss, rss_kib()) {
        (Some(a), Some(b)) if rounds > WARM_ROUNDS => Some(b as i64 - a as i64),
        _ => None,
    };
    say(match growth {
        Some(g) => format!("{kind}: resident set growth after {WARM_ROUNDS} warm-up rounds: {g} KiB (bound {RSS_BOUND_KIB} KiB)"),
        None if rounds <= WARM_ROUNDS => {
            format!("{kind}: resident set growth: NOT CHECKED, no round ran after the {WARM_ROUNDS} warm-up rounds")
        }
        None => format!("{kind}: resident set growth: NOT CHECKED, the resident set size is not available on this system"),
    });
    if let Some(g) = growth {
        if g > RSS_BOUND_KIB {
            return Err(format!("{kind}: the resident set grew by {g} KiB after warm-up (bound {RSS_BOUND_KIB} KiB)").into());
        }
    }
    Ok(())
}

/// `cargo xtask soak --minutes M [--adapter core|clap|vst3|all] [--package DIR] [--seed N] [--log FILE]`.
/// With `all`, the three cases run one after the other, `M` minutes each.
pub fn soak(args: &Args) -> Res<()> {
    args.check(&["--minutes", "--adapter", "--package", "--seed", "--log"], &[])?;
    let mut log = String::new();
    let result = run_soak(args, &mut log);
    if let Err(e) = &result {
        // A failed run replaces an earlier log too: a stale pass must not stay behind.
        let line = format!("SOAK FAILED: {e}");
        println!("{line}");
        log.push_str(&line);
        log.push('\n');
    }
    if let Some(path) = args.get("--log") {
        if let Some(dir) = std::path::Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, &log)?;
    }
    result
}

fn run_soak(args: &Args, log: &mut String) -> Res<()> {
    let minutes: f64 = args.num("--minutes", 30.0)?;
    if !(minutes.is_finite() && minutes > 0.0 && minutes <= 24.0 * 60.0) {
        return Err("--minutes must be a positive number of at most 1440: nothing would be run".into());
    }
    let seed: u64 = args.num("--seed", 2026)?;
    let adapter = args.get("--adapter").unwrap_or("core");
    if !["core", "clap", "vst3", "all"].contains(&adapter) {
        return Err(format!("--adapter must be core, clap, vst3 or all, not `{adapter}`").into());
    }
    let mut sources = Vec::new();
    if adapter == "core" || adapter == "all" {
        sources.push(Source::Core);
    }
    if adapter != "core" {
        let plat = crate::package::platform(None)?;
        let dir = match args.get("--package") {
            Some(p) => std::path::PathBuf::from(p),
            None => crate::root().join("dist").join(crate::package::package_name(mut_core::VERSION, plat.os)),
        };
        // Only binaries of a complete, intact package are soaked: what is tested is what would ship.
        crate::package::verify(&dir, &plat).map_err(|e| format!("--adapter {adapter} needs a package ({}): {e}", dir.display()))?;
        if adapter == "clap" || adapter == "all" {
            sources.push(Source::Clap(ClapLibrary::load(&host::clap_path(&dir))?));
        }
        if adapter == "vst3" || adapter == "all" {
            sources.push(Source::Vst3(Vst3Library::load(&host::vst3_path(&dir))?));
        }
    }
    let mut say = |line: String| {
        println!("{line}");
        log.push_str(&line);
        log.push('\n');
    };
    let (commit, dirty) = crate::revision();
    say(format!(
        "soak: Mutation {}, revision {commit}{}, {} on {}, Rust {}, target {}",
        mut_core::VERSION,
        if dirty { " (uncommitted changes)" } else { "" },
        cpu_model(),
        os_description(),
        env!("XTASK_RUSTC"),
        env!("XTASK_TARGET")
    ));
    say(format!(
        "soak: cases: {}; {minutes} minutes each; rounds of {ROUND_SECONDS} s of audio plus the documented tail of silence, block sizes {BLOCKS:?}, sample rates {RATES:?}",
        sources.iter().map(|s| s.kind()).collect::<Vec<_>>().join(", ")
    ));
    if sources.iter().any(|s| s.kind() == "CLAP") {
        say("soak: the CLAP library logs every state it refuses to the standard error stream (`[CLAP_PLUGIN_ERROR] not a valid document`): those lines are the corrupt documents of this run being refused, as they must be".to_owned());
    }
    for source in &sources {
        run_case(source, minutes, seed, &mut say)?;
    }
    say("soak passed: no invariant violation in any case".to_owned());
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plans_cover_every_rate_layout_and_mode() {
        let mut seen = Vec::new();
        for round in 0..42 {
            let p = plan(7, round);
            let key = (p.rate as u32, p.channels, p.mode);
            assert!(!seen.contains(&key), "round {round} repeats {key:?}");
            seen.push(key);
            assert_ne!(p.seed, plan(7, round + 1).seed);
            assert_ne!(p.seed, plan(8, round).seed);
        }
        assert_eq!(seen.len(), 42);
    }

    #[test]
    fn random_patches_and_events_respect_their_mode() {
        let mut rng = Rng::new(3);
        for _ in 0..200 {
            let worst = random_patch(&mut rng, Mode::WorstStack);
            assert!(worst.is_canonical());
            for id in
                [P::WarpMix, P::Replication, P::Diffusion, P::RadiusBins, P::Erosion, P::Phase, P::Feedback, P::Mix, P::Bypass, P::WarpMode]
            {
                assert_eq!(worst.get(id), worst_patch().get(id), "{} moved in the worst stack", id.desc().key);
            }
            let wet = random_patch(&mut rng, Mode::RandomWet);
            assert!(wet.is_canonical() && wet.get(P::Mix) == 1.0 && wet.get(P::Bypass) == 0.0);
            assert!(random_patch(&mut rng, Mode::RandomFree).is_canonical());
            let e = random_event(&mut rng, Mode::WorstStack, 3);
            assert!(SECONDARY.iter().any(|p| p.id() == e.id) && e.value.is_finite() && e.offset == 3);
            let e = random_event(&mut rng, Mode::RandomWet, 0);
            assert!(e.id != P::Mix.id() && e.id != P::Bypass.id() && e.value.is_finite());
        }
        assert!(state_from_bytes(TRUNCATED).is_err(), "the corrupt document is corrupt");
    }

    #[test]
    fn the_generator_counts_exactly_what_the_engine_calls_invalid() {
        let mut rng = Rng::new(11);
        let mut g = Generator::new();
        // Short blocks, so that the short segments of invalid samples are seen as the current kind too.
        let (mut l, mut r) = (vec![0.0f32; 64], vec![0.0f32; 64]);
        let (mut counted, mut expected, mut kinds) = (0u64, 0u64, Vec::new());
        for _ in 0..40_000 {
            counted += g.fill(&mut rng, 48_000.0, &mut l, &mut r, 2);
            expected += l.iter().chain(r.iter()).filter(|v| mut_core::engine::sanitize_input(**v).1).count() as u64;
            if !kinds.contains(&g.signal) {
                kinds.push(g.signal);
            }
            assert!(l.iter().chain(r.iter()).all(|v| !v.is_finite() || v.abs() <= 1.0e30));
        }
        assert_eq!(counted, expected);
        assert!(counted > 0, "invalid samples are injected");
        assert_eq!(kinds.len(), 6, "every kind of signal occurs: {kinds:?}");
        // Mono counts the left channel only.
        let mut g = Generator::new();
        let mut rng = Rng::new(11);
        let mut mono = 0;
        let mut left_only = 0;
        for _ in 0..40_000 {
            mono += g.fill(&mut rng, 48_000.0, &mut l, &mut r, 1);
            left_only += l.iter().filter(|v| mut_core::engine::sanitize_input(**v).1).count() as u64;
        }
        assert_eq!(mono, left_only);
    }

    /// One whole round of each mode through the engine, and its replay.
    #[test]
    fn a_round_of_each_mode_passes_and_replays_through_the_engine() {
        for round in 0..3 {
            let p = plan(2026, round);
            let first = run_round(&Source::Core, &p, false).unwrap();
            let again = run_round(&Source::Core, &p, true).unwrap();
            assert!(first.prefix_hash.is_some() && first.prefix_hash == again.prefix_hash, "{:?}", p.mode);
            assert!(again.frames < first.frames, "the replay stops after the prefix");
            assert!(first.frames as f64 >= ROUND_SECONDS * p.rate + mut_core::TAIL_FRAMES as f64);
            assert!(first.tail_frames > 0 && first.tail_frames <= mut_core::TAIL_FRAMES as u64, "tail {}", first.tail_frames);
            assert!(first.events > 0 && first.blocks > 0);
            if p.mode == Mode::RandomFree {
                assert!(first.peak_free > 0.0);
            } else {
                assert!(first.peak_wet > 0.0 && first.peak_wet <= WET_CEILING as f32);
            }
            // Another seed is another programme.
            let other = run_round(&Source::Core, &Plan { seed: p.seed + 1, ..p }, true).unwrap();
            assert_ne!(other.prefix_hash, first.prefix_hash);
        }
    }

    #[test]
    fn creating_and_destroying_engines_does_not_grow_the_process() {
        let growth = lifecycles(&Source::Core).unwrap();
        if let Some(g) = growth {
            assert!(g <= RSS_BOUND_KIB / 4, "resident set grew by {g} KiB");
        }
    }
}
