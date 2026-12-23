//! The listening set (TDD section 8, MUT-11): the reference and every
//! factory preset on a representative set of the built-in stimuli, plus one
//! demonstration per operator and renders with a parameter automation
//! timeline. For each case the dry input, the latency-aligned wet output
//! (Mix 1) and a half mix (Mix 0.5) are written, with a manifest of what was
//! rendered and what was measured.
//!
//! The files are for people to listen to. The numbers in the manifest are
//! measurements of those files; they say nothing about whether a preset
//! sounds good.

use crate::offline::{self, Audio, RenderOptions, TimelineEvent, STIMULUS_SEED};
use crate::{db, Args, Res};
use mut_core::analysis::{a_weighted_rms, band_rms, centroid_hz, stimulus_description, STIMULI};
use mut_core::params::{round_sig, ParamId as P, Patch, DESCRIPTORS};
use mut_core::presets::FACTORY;
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};

const RATE: f64 = 48_000.0;
/// Band edges in hertz: below 200, 200 to 2 k, 2 k to 8 k, above 8 k.
const BAND_EDGES: [f64; 5] = [0.0, 200.0, 2_000.0, 8_000.0, 1.0e9];
const BAND_NAMES: [&str; 4] = ["< 200 Hz", "200 Hz – 2 kHz", "2 – 8 kHz", "> 8 kHz"];
/// A wet file this much below the dry input (A-weighted) is flagged.
pub const QUIET_FLAG_DB: f64 = 20.0;
/// A wet file whose ceiling changed more than this share of its samples is flagged.
pub const CEILING_FLAG_SHARE: f64 = 0.01;
/// The end of a tail is not written once every remaining sample is below
/// this magnitude (-120 dBFS). The engine is still run until it is quiet.
pub const TAIL_FLOOR: f32 = 1.0e-6;

/// How many frames of a rendered file are written: the part that lines up
/// with the input, and the tail up to the last sample at or above
/// [`TAIL_FLOOR`].
fn kept_frames(audio: &Audio, input_frames: usize) -> usize {
    let last = (0..audio.len()).rev().find(|i| audio.l[*i].abs() >= TAIL_FLOOR || audio.r.get(*i).is_some_and(|v| v.abs() >= TAIL_FLOOR));
    let audible = last.map_or(0, |i| i + 1);
    audible.max(input_frames).min(audio.len())
}

/// The stimuli every preset is rendered on.
const COMMON: [&str; 4] = ["chord", "guitar", "voice", "drums"];

/// Further stimuli per factory preset: the material its description names
/// and material that shows what its operators do.
fn extra_stimuli(preset: &str) -> &'static [&'static str] {
    match preset {
        "Reference" => &["sine", "impulses", "noise"],
        "Broken Harmonics" => &["stack", "fractal"],
        "Frequency Drift" => &["sine", "stack"],
        "Mirror World" => &["chirp", "stack"],
        "Shattered Glass" => &["stack", "attractor"],
        "Octave Swarm" => &["sine", "fractal"],
        "Spectral Fog" => &["offbin", "noise"],
        "Distant Particles" => &["fractal", "attractor"],
        "Hollow Signal" => &["noise", "chirp"],
        "Dissolving Voices" => &["fractal"],
        "Phase Fracture" => &["impulses"],
        "Metallic Whisper" => &["attractor"],
        "Recursive Decay" => &["impulses", "attractor"],
        "Inward Spiral" => &["attractor", "fractal"],
        "Entropic Trail" => &["noise", "fractal"],
        "Alien Orchestra" => &["stack", "attractor", "fractal"],
        "Percussive Ruin" => &["impulses", "noise"],
        _ => &["stack"],
    }
}

/// What a case is, for the manifest.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    Factory,
    Operator,
    Automation,
}

/// One patch on one stimulus.
#[derive(Clone, Debug)]
pub struct Case {
    pub kind: Kind,
    /// Factory preset name, or the name of the demonstration.
    pub name: String,
    pub description: String,
    pub patch: Patch,
    pub stimulus: &'static str,
    /// Parameter changes as (fraction of the stimulus length, parameter, value).
    pub automation: Vec<(f64, P, f64)>,
}

/// A patch with one operator on and transient protection off, so the
/// operator is heard alone. Not factory presets.
fn operator_demos() -> Vec<Case> {
    let base = Patch::default().with(P::TransientProtect, 0.0);
    let demo = |name: &str, description: &str, patch: Patch, stimulus: &'static str| Case {
        kind: Kind::Operator,
        name: name.to_owned(),
        description: description.to_owned(),
        patch,
        stimulus,
        automation: Vec::new(),
    };
    vec![
        demo(
            "Operator: Warp Bend",
            "Warp only, Bend, Shape 0.5 around 1 kHz",
            base.with(P::WarpMode, 0.0).with(P::WarpMix, 1.0).with(P::WarpShape, 0.5).with(P::PivotHz, 1000.0),
            "stack",
        ),
        demo(
            "Operator: Warp Translate",
            "Warp only, Translate, Shape 0.2",
            base.with(P::WarpMode, 1.0).with(P::WarpMix, 1.0).with(P::WarpShape, 0.2),
            "stack",
        ),
        demo(
            "Operator: Warp Mirror",
            "Warp only, Mirror around 1 kHz",
            base.with(P::WarpMode, 2.0).with(P::WarpMix, 1.0).with(P::PivotHz, 1000.0),
            "chirp",
        ),
        demo(
            "Operator: Replication",
            "Replication only, 0.8, copies an octave above and below",
            base.with(P::Replication, 0.8).with(P::IntervalSt, 12.0),
            "sine",
        ),
        demo(
            "Operator: Diffusion",
            "Diffusion only, 1.0, radius 12 bins",
            base.with(P::Diffusion, 1.0).with(P::RadiusBins, 12.0),
            "offbin",
        ),
        demo(
            "Operator: Erosion",
            "Erosion only, 1.0, density 0.5, evolving at 1 Hz",
            base.with(P::Erosion, 1.0).with(P::Density, 0.5).with(P::EvolutionHz, 1.0),
            "noise",
        ),
        demo(
            "Operator: Phase Mutation",
            "Phase Mutation only, 1.0, evolving at 1 Hz",
            base.with(P::Phase, 1.0).with(P::EvolutionHz, 1.0),
            "impulses",
        ),
        demo("Operator: Feedback", "Feedback only, 0.9, no drift", base.with(P::Feedback, 0.9), "impulses"),
        demo(
            "Operator: Feedback with drift",
            "Feedback only, 0.9, drifting up 2 bins per hop",
            base.with(P::Feedback, 0.9).with(P::DriftBins, 2.0),
            "sine",
        ),
        demo(
            "Operator: Protect off",
            "Diffusion 1.0 (radius 12) and Phase 1.0 on drums, transient protection 0",
            base.with(P::Diffusion, 1.0).with(P::RadiusBins, 12.0).with(P::Phase, 1.0).with(P::EvolutionHz, 1.0),
            "drums",
        ),
        demo(
            "Operator: Protect full",
            "the same patch with transient protection 1: attacks blend back to the input",
            base.with(P::Diffusion, 1.0)
                .with(P::RadiusBins, 12.0)
                .with(P::Phase, 1.0)
                .with(P::EvolutionHz, 1.0)
                .with(P::TransientProtect, 1.0),
            "drums",
        ),
    ]
}

/// Renders in which parameters move while audio runs.
fn automation_demos() -> Vec<Case> {
    let mut sweep = vec![(0.10, P::WarpShape, 0.3), (0.10, P::PivotHz, 700.0)];
    // Warp comes in over a tenth of the file in twenty steps.
    for k in 0..=20 {
        sweep.push((0.15 + 0.10 * k as f64 / 20.0, P::WarpMix, round_sig(k as f64 / 20.0)));
    }
    for k in 0..=12 {
        sweep.push((0.35 + 0.08 * k as f64 / 12.0, P::Replication, round_sig(0.6 * k as f64 / 12.0)));
    }
    sweep.extend([
        (0.50, P::WarpMode, 2.0),
        (0.60, P::Feedback, 0.7),
        (0.60, P::DriftBins, 1.5),
        (0.72, P::Bypass, 1.0),
        (0.80, P::Bypass, 0.0),
        (0.88, P::WarpMode, 1.0),
        (0.92, P::Seed, 4242.0),
    ]);
    let mut gate = Vec::new();
    // Erosion density and evolution rate swept while the mask is fully on.
    for k in 0..=30 {
        gate.push((0.05 + 0.85 * k as f64 / 30.0, P::Density, round_sig(0.1 + 0.8 * k as f64 / 30.0)));
        gate.push((0.05 + 0.85 * k as f64 / 30.0, P::EvolutionHz, (0.1 * 30f64.powf(k as f64 / 30.0) * 1000.0).round() / 1000.0));
    }
    vec![
        Case {
            kind: Kind::Automation,
            name: "Automation: operator sweep".to_owned(),
            description: "starts neutral; Warp Bend fades in, Replication follows, the Warp mode switches to Mirror, Feedback with drift comes in, Bypass is engaged and released, the mode switches to Translate, the Seed changes".to_owned(),
            patch: Patch::default(),
            stimulus: "chord",
            automation: sweep,
        },
        Case {
            kind: Kind::Automation,
            name: "Automation: erosion sweep".to_owned(),
            description: "Erosion 1.0 while Density rises from 0.1 to 0.9 and Evolution from 0.1 Hz to 3 Hz".to_owned(),
            patch: Patch::default().with(P::Erosion, 1.0).with(P::Density, 0.1).with(P::EvolutionHz, 0.1).with(P::TransientProtect, 0.0),
            stimulus: "noise",
            automation: gate,
        },
    ]
}

/// Every case of the listening set, in manifest order.
pub fn cases() -> Vec<Case> {
    let mut v = Vec::new();
    for preset in FACTORY.iter() {
        for stimulus in COMMON.iter().chain(extra_stimuli(preset.name).iter()) {
            v.push(Case {
                kind: Kind::Factory,
                name: preset.name.to_owned(),
                description: preset.description.to_owned(),
                patch: preset.patch(),
                stimulus,
                automation: Vec::new(),
            });
        }
    }
    v.extend(operator_demos());
    v.extend(automation_demos());
    v
}

/// Measurements of one file. Stereo files are measured per channel and
/// combined by power.
#[derive(Clone, Debug)]
pub struct Measured {
    pub frames: usize,
    pub channels: usize,
    pub rms: f64,
    pub peak: f64,
    pub bands: [f64; 4],
    pub a_weighted: f64,
    pub centroid_hz: f64,
}

pub fn measure(audio: &Audio, rate: f64) -> Measured {
    let channels = audio.slices();
    let n = channels.len() as f64;
    let combine = |f: &dyn Fn(&[f32]) -> f64| (channels.iter().map(|c| f(c).powi(2)).sum::<f64>() / n).sqrt();
    let mut bands = [0.0; 4];
    for (b, band) in bands.iter_mut().enumerate() {
        *band = combine(&|c| band_rms(c, rate, BAND_EDGES[b], BAND_EDGES[b + 1]));
    }
    // The centroid of the summed power spectra: each channel's centroid weighted by its power.
    let powers: Vec<f64> = channels.iter().map(|c| mut_core::analysis::rms(c).powi(2)).collect();
    let total: f64 = powers.iter().sum();
    let centroid = if total > 0.0 { channels.iter().zip(&powers).map(|(c, p)| centroid_hz(c, rate) * p).sum::<f64>() / total } else { 0.0 };
    Measured {
        frames: audio.len(),
        channels: channels.len(),
        rms: audio.rms(),
        peak: audio.peak(),
        bands,
        a_weighted: combine(&|c| a_weighted_rms(c, rate)),
        centroid_hz: centroid,
    }
}

fn sha256(path: &Path) -> Res<String> {
    Ok(Sha256::digest(std::fs::read(path)?).iter().map(|b| format!("{b:02x}")).collect())
}

fn slug(name: &str) -> String {
    let s: String = name.to_lowercase().chars().map(|c| if c.is_ascii_alphanumeric() { c } else { '-' }).collect();
    let mut out = String::new();
    for c in s.trim_matches('-').chars() {
        if !(c == '-' && out.ends_with('-')) {
            out.push(c);
        }
    }
    out
}

fn patch_text(p: &Patch) -> String {
    DESCRIPTORS.iter().map(|d| format!("{}={}", d.key, p.get(d.id))).collect::<Vec<_>>().join(" ")
}

/// One written file.
struct Entry {
    file: String,
    /// `dry`, `wet`, `mix` or `preset`.
    role: &'static str,
    case: Option<usize>,
    stimulus: &'static str,
    mix: Option<f64>,
    measured: Measured,
    /// The same measures over the part that lines up with the input (the file without its tail).
    body: Measured,
    /// Frames of tail in the file.
    tail_frames: usize,
    /// Frames of silence the engine was fed until it reported quiet.
    quiet_after: usize,
    protected: u64,
    invalid: u64,
    faults: u32,
    rejected: u32,
    hash: String,
    flags: Vec<String>,
}

fn level(a: f64) -> String {
    if a <= 0.0 {
        "silent".to_owned()
    } else {
        format!("{:.1}", db(a))
    }
}

pub fn run(args: &Args) -> Res<()> {
    args.check(&["--out", "--manifest", "--seconds", "--only"], &["--strict"])?;
    let out = PathBuf::from(args.get("--out").ok_or("--out <directory> is required")?);
    let seconds: f64 = args.num("--seconds", 6.0)?;
    if !(seconds.is_finite() && (1.0..=60.0).contains(&seconds)) {
        return Err("--seconds must be between 1 and 60".into());
    }
    let only = args.get("--only");
    std::fs::create_dir_all(&out)?;
    // Files of an earlier run must not stand next to a new manifest.
    for old in std::fs::read_dir(&out)? {
        let p = old?.path();
        if p.extension().is_some_and(|e| e == "wav") {
            std::fs::remove_file(&p)?;
        }
    }
    let all = cases();
    let selected: Vec<usize> = (0..all.len()).filter(|i| only.is_none_or(|o| all[*i].name.eq_ignore_ascii_case(o))).collect();
    if selected.is_empty() {
        return Err(format!("--only `{}` matches no case", only.unwrap_or("")).into());
    }
    let latency = mut_core::LATENCY_FRAMES as usize;
    let options = RenderOptions { block: 512, align: true, tail: true };
    let mut entries: Vec<Entry> = Vec::new();
    let mut dry: Vec<(&'static str, Audio, Measured)> = Vec::new();
    let mut timelines: Vec<(usize, Vec<TimelineEvent>)> = Vec::new();
    for stimulus in STIMULI {
        if !selected.iter().any(|i| all[*i].stimulus == stimulus) {
            continue;
        }
        let audio = offline::stimulus(stimulus, RATE, seconds, STIMULUS_SEED, 2)?;
        let file = format!("dry--{stimulus}.wav");
        offline::write_wav(&out.join(&file), &audio, RATE as u32)?;
        let measured = measure(&audio, RATE);
        entries.push(Entry {
            hash: sha256(&out.join(&file))?,
            file,
            role: "dry",
            case: None,
            stimulus,
            mix: None,
            body: measured.clone(),
            measured: measured.clone(),
            tail_frames: 0,
            quiet_after: 0,
            protected: 0,
            invalid: 0,
            faults: 0,
            rejected: 0,
            flags: Vec::new(),
        });
        dry.push((stimulus, audio, measured));
    }
    for &index in &selected {
        let case = &all[index];
        let (_, input, dry_measured) = dry.iter().find(|d| d.0 == case.stimulus).ok_or("a case names a stimulus that was not generated")?;
        let timeline: Vec<TimelineEvent> = {
            let mut t: Vec<TimelineEvent> =
                case.automation.iter().map(|(at, id, v)| ((at * input.len() as f64).round() as u64, *id, *v)).collect();
            t.sort_by_key(|e| e.0);
            t
        };
        // Wet (Mix 1), a half mix (Mix 0.5), and the patch exactly as saved when its own Mix is neither.
        let own_mix = case.patch.get(P::Mix);
        let mut roles: Vec<(&'static str, f64)> = vec![("wet", 1.0), ("mix", 0.5)];
        if own_mix != 1.0 && own_mix != 0.5 {
            roles.push(("preset", own_mix));
        }
        for (role, mix) in roles {
            let mut rendered = offline::render(&case.patch.with(P::Mix, mix), RATE, input, &timeline, &options)?;
            // The engine ran until it was quiet; what is written ends where the rest is below -120 dBFS.
            let quiet_after = rendered.tail_frames;
            let kept = kept_frames(&rendered.audio, input.len());
            rendered.audio.truncate(kept);
            rendered.tail_frames = kept - input.len();
            let file = format!("{}--{}--{role}.wav", slug(&case.name), case.stimulus);
            offline::write_wav(&out.join(&file), &rendered.audio, RATE as u32)?;
            let mut body = rendered.audio.clone();
            body.truncate(input.len());
            let (measured, body) = (measure(&rendered.audio, RATE), measure(&body, RATE));
            let m = &rendered.meter;
            let samples = (rendered.audio.len() * rendered.audio.channels()) as f64;
            let mut flags = Vec::new();
            if !rendered.audio.is_finite() {
                flags.push("FAULT: non-finite sample".to_owned());
            }
            if m.dsp_faults != 0 || m.invalid_samples != 0 || m.rejected_event_sets != 0 {
                flags.push(format!(
                    "FAULT: {} DSP faults, {} invalid input samples, {} rejected event sets",
                    m.dsp_faults, m.invalid_samples, m.rejected_event_sets
                ));
            }
            if !rendered.quiet {
                flags.push(format!("FAULT: not quiet {} frames after the input ended", mut_core::TAIL_FRAMES));
            }
            if role == "wet" {
                if rendered.audio.peak() > mut_core::engine::WET_CEILING {
                    flags.push(format!("FAULT: wet peak {} above the ceiling", rendered.audio.peak()));
                }
                let drop = db(dry_measured.a_weighted) - db(body.a_weighted);
                if dry_measured.a_weighted > 0.0 && drop > QUIET_FLAG_DB {
                    flags.push(format!("QUIET: {drop:.1} dB(A) below the dry input"));
                }
            }
            if m.protected_samples as f64 > CEILING_FLAG_SHARE * samples {
                flags.push(format!("CEILING: the ceiling changed {:.2} % of the samples", 100.0 * m.protected_samples as f64 / samples));
            }
            entries.push(Entry {
                hash: sha256(&out.join(&file))?,
                file,
                role,
                case: Some(index),
                stimulus: case.stimulus,
                mix: Some(mix),
                measured,
                body,
                tail_frames: rendered.tail_frames,
                quiet_after,
                protected: m.protected_samples,
                invalid: m.invalid_samples,
                faults: m.dsp_faults,
                rejected: m.rejected_event_sets,
                flags,
            });
        }
        if !timeline.is_empty() {
            timelines.push((index, timeline));
        }
        eprintln!("rendered {} on {}", case.name, case.stimulus);
    }

    let (commit, dirty) = crate::revision();
    let flagged: Vec<&Entry> = entries.iter().filter(|e| !e.flags.is_empty()).collect();
    let faults = flagged.iter().filter(|e| e.flags.iter().any(|f| f.starts_with("FAULT"))).count();
    let mut m = String::new();
    let _ = writeln!(m, "# Listening set (MUT-11)\n");
    let _ = writeln!(
        m,
        "**These are measurements, not listening results.** The machine that rendered these files has no sound device and\nnobody has auditioned them. The numbers show what was rendered and that each file is finite and bounded; whether a\npreset is musical, recognizable or useful is for the owner to judge by ear (gate MUT-15, the empty checklist at the\nend). Preset descriptions state design intent, not a listening impression.\n"
    );
    let _ = writeln!(
        m,
        "Generated by `cargo xtask listen --out {} --seconds {seconds}{}` with the production engine: Mutation {}, revision\n`{commit}`{}, target `{}`. {} Hz, 32-bit float stereo, **never normalized**: the stimuli peak at about 0.5 and\nevery file has the level the engine produced.\n",
        out.display(),
        only.map(|o| format!(" --only \"{o}\"")).unwrap_or_default(),
        mut_core::VERSION,
        if dirty { " **with uncommitted changes in the working tree**" } else { " (clean working tree)" },
        env!("XTASK_TARGET"),
        RATE
    );
    let _ = writeln!(
        m,
        "* `dry--<stimulus>.wav` is the input. `<patch>--<stimulus>--wet.wav` is the output at Mix 1 and `…--mix.wav` at\n  Mix 0.5; `…--preset.wav` (only for a patch whose own Mix is neither) is the patch exactly as saved.\n* **Latency:** the engine's {latency} frames ({:.1} ms at {} Hz) are removed from every rendered file, so it lines up\n  with its dry file sample for sample.\n* **Tail:** after the input ends, silence is fed until the engine reports quiet (at most {} frames; *Quiet after*\n  is how many it took). The tail is written up to the last sample at or above -120 dBFS (*Tail*), so a rendered file is longer than its dry file by that much. Nothing else is cut and nothing is faded.\n* Stimulus seed {STIMULUS_SEED}; each patch's own Seed is in the patch list.\n",
        1000.0 * latency as f64 / RATE,
        RATE,
        mut_core::TAIL_FRAMES
    );
    let _ = writeln!(m, "## Flags\n");
    let _ = writeln!(
        m,
        "A rendered file is flagged when its wet output is more than {QUIET_FLAG_DB} dB below the dry input (A-weighted, over the part\nthat lines up with the input), when the ceiling changed more than {} % of its samples, or on any fault (a\nnon-finite sample, a DSP fault, an invalid input sample, a rejected event set, a wet peak above {}, or an\nengine that is not quiet at the end of the tail).\n",
        100.0 * CEILING_FLAG_SHARE,
        mut_core::engine::WET_CEILING
    );
    if flagged.is_empty() {
        let _ = writeln!(m, "No file is flagged ({} files).", entries.len());
    } else {
        let _ = writeln!(m, "| File | Flag |\n|---|---|");
        for e in &flagged {
            let _ = writeln!(m, "| `{}` | {} |", e.file, e.flags.join("; "));
        }
        let _ = writeln!(m, "\n{} of {} files flagged, {faults} of them with a fault.", flagged.len(), entries.len());
    }
    let _ = writeln!(m, "\n## Files\n");
    let _ = writeln!(
        m,
        "Levels are in dBFS (RMS over all channels, peak of any sample); *dB(A)* is the A-weighted RMS. *vs dry* compares the\nA-weighted level of the part that lines up with the input with that of the dry file. *Centroid* is the spectral\ncentroid of the same part, next to the dry file's. *Ceiling* counts wet samples the safety ceiling changed (and their\nshare of the file); *invalid* counts input samples the engine had to sanitize; *faults* counts frames zeroed by the\nDSP fault guard plus rejected event sets.\n"
    );
    let _ = writeln!(m, "| File | Patch | Stimulus | Mix | Length | Tail | Quiet after | RMS | Peak | dB(A) | vs dry | Centroid | Dry centroid | Ceiling | Invalid | Faults | Flags |");
    let _ = writeln!(m, "|---|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---|");
    for e in &entries {
        let dry_m = &dry.iter().find(|d| d.0 == e.stimulus).ok_or("missing dry measurement")?.2;
        let samples = (e.measured.frames * e.measured.channels).max(1) as f64;
        let _ = writeln!(
            m,
            "| `{}` | {} | {} | {} | {:.2} s | {} | {} | {} | {} | {} | {} | {:.0} Hz | {:.0} Hz | {} | {} | {} | {} |",
            e.file,
            e.case.map_or("(input)", |i| all[i].name.as_str()),
            e.stimulus,
            e.mix.map_or("–".to_owned(), |v| format!("{v}")),
            e.measured.frames as f64 / RATE,
            if e.role == "dry" { "–".to_owned() } else { format!("{} fr", e.tail_frames) },
            if e.role == "dry" { "–".to_owned() } else { format!("{} fr", e.quiet_after) },
            level(e.measured.rms),
            level(e.measured.peak),
            level(e.measured.a_weighted),
            if e.role == "dry" || dry_m.a_weighted <= 0.0 || e.body.a_weighted <= 0.0 {
                "–".to_owned()
            } else {
                format!("{:+.1} dB", db(e.body.a_weighted) - db(dry_m.a_weighted))
            },
            e.body.centroid_hz,
            dry_m.centroid_hz,
            if e.role == "dry" { "–".to_owned() } else { format!("{} ({:.2} %)", e.protected, 100.0 * e.protected as f64 / samples) },
            e.invalid,
            e.faults as u64 + e.rejected as u64,
            if e.flags.is_empty() {
                String::new()
            } else {
                e.flags.iter().map(|f| f.split(':').next().unwrap_or("")).collect::<Vec<_>>().join(", ")
            }
        );
    }
    let _ = writeln!(m, "\n## Band levels and hashes\n");
    let _ = writeln!(m, "RMS per band in dBFS over the whole file, and the SHA-256 of the file as written.\n");
    let _ = writeln!(m, "| File | {} | SHA-256 |", BAND_NAMES.join(" | "));
    let _ = writeln!(m, "|---|---:|---:|---:|---:|---|");
    for e in &entries {
        let b = &e.measured.bands;
        let _ = writeln!(m, "| `{}` | {} | {} | {} | {} | `{}` |", e.file, level(b[0]), level(b[1]), level(b[2]), level(b[3]), e.hash);
    }
    let _ = writeln!(m, "\n## Stimuli\n");
    let _ = writeln!(m, "Original, generated from formulas and a seeded generator (`mut_core::analysis::stimulus`, seed {STIMULUS_SEED}); no recorded or\nthird-party audio.\n");
    for (name, _, _) in &dry {
        let _ = writeln!(m, "* **{name}**: {}.", stimulus_description(name).unwrap_or(""));
    }
    let _ = writeln!(m, "\n## Patches (plain values, schema order)\n");
    let mut seen: Vec<&str> = Vec::new();
    for &index in &selected {
        let case = &all[index];
        if seen.contains(&case.name.as_str()) {
            continue;
        }
        seen.push(&case.name);
        let what = match case.kind {
            Kind::Factory => "factory preset",
            Kind::Operator => "operator demonstration, not a factory preset",
            Kind::Automation => "automation render, not a factory preset; the patch it starts from",
        };
        let _ = writeln!(
            m,
            "* **{}** ({what}; Seed {}): {}\n  `{}`",
            case.name,
            case.patch.get(P::Seed),
            case.description,
            patch_text(&case.patch)
        );
    }
    let _ = writeln!(m, "\n## Event timelines\n");
    if timelines.is_empty() {
        let _ = writeln!(m, "No render of this run has timed parameter events.");
    } else {
        let _ = writeln!(
            m,
            "Every other render has no parameter events: its patch is constant. In these, each event takes effect at its frame\n(frames of the dry file at {RATE} Hz); Mix is set by the file's role and is not part of the timeline.\n"
        );
        for (index, timeline) in &timelines {
            let case = &all[*index];
            let _ = writeln!(m, "**{}** on `{}` ({} events): {}.\n", case.name, case.stimulus, timeline.len(), case.description);
            let _ = writeln!(m, "```text");
            for (frame, id, value) in timeline {
                let _ = writeln!(m, "frame {frame:>7} ({:>6.3} s)  {} = {}", *frame as f64 / RATE, id.desc().key, value);
            }
            let _ = writeln!(m, "```\n");
        }
    }
    let _ = writeln!(m, "## Owner listening checklist (MUT-15; not done by this tool)\n");
    let _ = writeln!(m, "Nothing below is ticked by a program. Each line is for the owner, by ear, on real monitors or headphones.\n");
    for line in [
        "Reference: the wet file is indistinguishable from the dry file.",
        "Each operator demonstration is a recognizable transformation of its input (Bend, Translate, Mirror, Replication, Diffusion, Erosion, Phase Mutation, Feedback, Feedback with drift).",
        "Protect: the attacks of `operator-protect-full--drums--wet.wav` are clearer than those of `operator-protect-off--drums--wet.wav`.",
        "Every factory preset does what its description says on the material it names (guitar, voice, drums, harmonic synth material).",
        "The stacked presets (Alien Orchestra, Percussive Ruin, Shattered Glass) are interesting rather than noise.",
        "The subtle presets are useful as subtle; the severe presets are useful as severe.",
        "The mix files: dry and wet line up (no flam, no comb filtering that sounds like a delay error).",
        "No systematic clicks, zipper noise or pumping, also in the automation renders (parameter sweeps, mode switches, bypass in and out).",
        "No preset is deafening, and none is dead on the material it is meant for; levels are comparable from preset to preset.",
        "Feedback tails decay musically and end; nothing rings forever or sounds out of silence.",
        "Sign-off for a public release: yes / no, with the date and the revision listened to.",
    ] {
        let _ = writeln!(m, "- [ ] {line}");
    }
    std::fs::write(out.join("manifest.md"), &m)?;
    let json: Vec<serde_json::Value> = entries
        .iter()
        .map(|e| {
            let case = e.case.map(|i| &all[i]);
            let timeline = e.case.and_then(|i| timelines.iter().find(|t| t.0 == i)).map(|t| &t.1);
            serde_json::json!({
                "file": e.file,
                "role": e.role,
                "patch_name": case.map(|c| c.name.clone()),
                "stimulus": e.stimulus,
                "stimulus_description": stimulus_description(e.stimulus),
                "stimulus_seed": STIMULUS_SEED,
                "mutation_version": mut_core::VERSION,
                "revision": commit,
                "dirty": dirty,
                "target": env!("XTASK_TARGET"),
                "sample_rate": RATE,
                "channels": e.measured.channels,
                "frames": e.measured.frames,
                "latency_frames_removed": if e.role == "dry" { 0 } else { latency },
                "tail_frames": e.tail_frames,
                "silent_frames_until_quiet": e.quiet_after,
                "mix": e.mix,
                "params": case.map(|c| DESCRIPTORS.iter().map(|d| (d.key.to_owned(), serde_json::json!(c.patch.get(d.id)))).collect::<serde_json::Map<_, _>>()),
                "events": timeline.map(|t| t.iter().map(|(f, id, v)| serde_json::json!({"frame": f, "key": id.desc().key, "value": v})).collect::<Vec<_>>()).unwrap_or_default(),
                "rms": e.measured.rms,
                "peak": e.measured.peak,
                "band_rms": {"edges_hz": [200, 2000, 8000], "values": e.measured.bands},
                "a_weighted_rms": e.measured.a_weighted,
                "aligned_part": {"a_weighted_rms": e.body.a_weighted, "centroid_hz": e.body.centroid_hz},
                "protected_samples": e.protected,
                "invalid_samples": e.invalid,
                "dsp_faults": e.faults,
                "rejected_event_sets": e.rejected,
                "flags": e.flags,
                "sha256": e.hash,
            })
        })
        .collect();
    std::fs::write(out.join("manifest.json"), serde_json::to_string_pretty(&json)? + "\n")?;
    if let Some(path) = args.get("--manifest") {
        if let Some(dir) = Path::new(path).parent().filter(|d| !d.as_os_str().is_empty()) {
            std::fs::create_dir_all(dir)?;
        }
        std::fs::write(path, &m)?;
        println!("wrote {path}");
    }
    println!(
        "rendered {} files to {} ({} cases on {} stimuli); {} flagged, {faults} with a fault. These are measurements, not listening results.",
        entries.len(),
        out.display(),
        selected.len(),
        dry.len(),
        flagged.len()
    );
    for e in &flagged {
        println!("  flagged: {}: {}", e.file, e.flags.join("; "));
    }
    if faults != 0 {
        return Err(format!("{faults} file(s) of the listening set have a fault (see the manifest)").into());
    }
    if args.flag("--strict") && !flagged.is_empty() {
        return Err(format!("--strict: {} file(s) are flagged (see the manifest)", flagged.len()).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// MUT-11: the set covers the reference and every factory preset on at
    /// least four stimuli, the material each description names, and every
    /// operator alone.
    #[test]
    fn the_set_covers_every_preset_its_named_material_and_every_operator() {
        let all = cases();
        assert_eq!(FACTORY.len(), 17);
        for preset in FACTORY.iter() {
            let on: Vec<&str> = all.iter().filter(|c| c.kind == Kind::Factory && c.name == preset.name).map(|c| c.stimulus).collect();
            assert!(on.len() >= 4, "{} is rendered on {} stimuli", preset.name, on.len());
            for common in COMMON {
                assert!(on.contains(&common), "{} is not rendered on {common}", preset.name);
            }
            let text = preset.description.to_lowercase();
            for (word, stimuli) in
                [("guitar", &["guitar"][..]), ("voice", &["voice"]), ("drums", &["drums"]), ("harmonic synth", &["attractor", "fractal"])]
            {
                if text.contains(word) {
                    assert!(stimuli.iter().all(|s| on.contains(s)), "{} names {word} and is not rendered on {stimuli:?}", preset.name);
                }
            }
            let mut unique = on.clone();
            unique.sort();
            unique.dedup();
            assert_eq!(unique.len(), on.len(), "{} has a stimulus twice", preset.name);
        }
        for c in &all {
            assert!(STIMULI.contains(&c.stimulus), "{}: unknown stimulus {}", c.name, c.stimulus);
            assert!(c.patch.is_canonical(), "{}", c.name);
            assert!(
                c.automation.iter().all(|(at, id, v)| (0.0..1.0).contains(at) && id.desc().accepts_exact(*v)),
                "{}: a bad event",
                c.name
            );
        }
        // Every stimulus is used by some case.
        for s in STIMULI {
            assert!(all.iter().any(|c| c.stimulus == s), "stimulus {s} is never rendered");
        }
        // One demonstration per operator with nothing else on.
        let demos: Vec<&Case> = all.iter().filter(|c| c.kind == Kind::Operator).collect();
        let alone = |f: &dyn Fn(&Patch) -> bool| demos.iter().any(|c| f(&c.patch));
        let amounts = [P::WarpMix, P::Replication, P::Diffusion, P::Erosion, P::Phase, P::Feedback];
        for (i, id) in amounts.iter().enumerate() {
            assert!(
                alone(&|p| amounts.iter().enumerate().all(|(j, o)| (p.get(*o) > 0.0) == (i == j))),
                "{} is never demonstrated alone",
                id.desc().name
            );
        }
        for mode in 0..3 {
            assert!(alone(&|p| p.get(P::WarpMix) > 0.0 && p.get(P::WarpMode) == mode as f64), "warp mode {mode}");
        }
        assert!(all.iter().any(|c| c.kind == Kind::Automation && c.automation.len() > 10), "a render with an automation timeline");
        // File names are unique.
        let mut names: Vec<String> = all.iter().map(|c| format!("{}--{}", slug(&c.name), c.stimulus)).collect();
        names.sort();
        let before = names.len();
        names.dedup();
        assert_eq!(names.len(), before, "two cases would write the same file");
        assert_eq!(slug("Operator: Warp Bend"), "operator-warp-bend");
    }

    /// The measures read what they claim: a sine's level, band, weighting
    /// and centroid.
    #[test]
    fn the_measures_read_a_known_signal() {
        let tone = mut_core::analysis::sine(48_000, 1_000.0, RATE, 0.5, 0.0);
        let m = measure(&Audio { l: tone.clone(), r: tone }, RATE);
        assert_eq!((m.frames, m.channels), (48_000, 2));
        assert!((m.rms - 0.5 / 2f64.sqrt()).abs() < 1e-4 && (m.peak - 0.5).abs() < 1e-4, "rms {} peak {}", m.rms, m.peak);
        assert!((db(m.bands[1]) - db(m.rms)).abs() < 0.01, "a 1 kHz tone is in the 200 Hz – 2 kHz band");
        // The band sums use an unwindowed transform: a tone leaks a little into the other bands.
        assert!(m.bands.iter().enumerate().all(|(i, b)| i == 1 || db(*b) < db(m.rms) - 40.0), "{:?}", m.bands);
        assert!((db(m.a_weighted) - db(m.rms)).abs() < 0.05, "A-weighting is 0 dB at 1 kHz");
        assert!((m.centroid_hz - 1_000.0).abs() < 1.0, "centroid {}", m.centroid_hz);
        let low = mut_core::analysis::sine(48_000, 50.0, RATE, 0.5, 0.0);
        let low = measure(&Audio { l: low, r: Vec::new() }, RATE);
        assert_eq!(low.channels, 1);
        assert!(db(low.a_weighted) - db(low.rms) < -29.0, "50 Hz is about 30 dB down A-weighted");
        let silent = measure(&Audio::silence(2, 4800), RATE);
        assert_eq!((silent.rms, silent.peak, silent.a_weighted, silent.centroid_hz), (0.0, 0.0, 0.0, 0.0));
        assert_eq!(level(0.0), "silent");
    }

    #[test]
    fn a_tail_is_written_to_its_last_audible_sample_and_the_body_is_never_cut() {
        let mut audio = Audio::silence(2, 10_000);
        assert_eq!(kept_frames(&audio, 4_000), 4_000, "a silent tail is not written");
        assert_eq!(kept_frames(&audio, 20_000), 10_000, "never longer than what was rendered");
        audio.r[5_000] = 2.0e-6;
        assert_eq!(kept_frames(&audio, 4_000), 5_001, "up to the last audible sample");
        audio.l[9_999] = -1.0e-6;
        assert_eq!(kept_frames(&audio, 4_000), 10_000);
        audio.l[9_999] = 0.9e-6;
        assert_eq!(kept_frames(&audio, 4_000), 5_001, "below the floor");
        assert_eq!(kept_frames(&audio, 6_000), 6_000, "the part that lines up with the input is kept whole");
        let mono = Audio { l: vec![0.5; 100], r: Vec::new() };
        assert_eq!(kept_frames(&mono, 10), 100);
    }
}
