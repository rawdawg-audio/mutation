//! The factory library: one neutral reference and sixteen curated patches
//! (TDD section 8). Each is a complete patch; loading one is an ordinary
//! atomic patch change.
//!
//! The descriptions say what a patch is meant to do. Whether it does so to
//! a listener's satisfaction is the owner's call (gate MUT-15); the numbers
//! measured for each are in `docs/verification/listening-manifest.md`.

use crate::params::{ParamId, Patch};
use ParamId as P;

/// A factory preset.
#[derive(Clone, Copy, Debug)]
pub struct FactoryPreset {
    pub name: &'static str,
    pub description: &'static str,
    /// Values that differ from the default patch.
    values: &'static [(ParamId, f64)],
}

impl FactoryPreset {
    /// The complete patch.
    pub fn patch(&self) -> Patch {
        let mut p = Patch::default();
        for (id, v) in self.values {
            p.set(*id, *v);
        }
        p
    }
}

/// Name of the neutral reference preset.
pub const REFERENCE: &str = "Reference";

/// The factory presets, reference first.
#[rustfmt::skip]
pub static FACTORY: [FactoryPreset; 17] = [
    FactoryPreset { name: REFERENCE,
        description: "Neutral: the input, delayed by the plugin latency. A starting point and a test fixture.",
        values: &[] },
    FactoryPreset { name: "Broken Harmonics",
        description: "Bend stretches the harmonic series away from 440 Hz: pitched sources turn inharmonic, bell-like.",
        values: &[(P::WarpMode, 0.0), (P::WarpMix, 1.0), (P::WarpShape, 0.16), (P::PivotHz, 440.0), (P::TransientProtect, 0.4), (P::Seed, 101.0)] },
    FactoryPreset { name: "Frequency Drift",
        description: "Translate moves every partial up by 150 Hz: harmonics stop lining up, a ring-modulator-like detune without the lower sideband.",
        values: &[(P::WarpMode, 1.0), (P::WarpMix, 1.0), (P::WarpShape, 0.075), (P::TransientProtect, 0.3), (P::Seed, 102.0)] },
    FactoryPreset { name: "Mirror World",
        description: "Mirror reflects the spectrum around 1.6 kHz: lows become highs, melodies invert. Wet gain is lowered because bass moved into the midrange sounds much louder.",
        values: &[(P::WarpMode, 2.0), (P::WarpMix, 1.0), (P::PivotHz, 1600.0), (P::TransientProtect, 0.25), (P::WetGainDb, -6.0), (P::Seed, 103.0)] },
    FactoryPreset { name: "Shattered Glass",
        description: "Bent partials with copies a fifth above and below, lightly smeared: brittle, glassy clusters.",
        values: &[(P::WarpMode, 0.0), (P::WarpMix, 0.85), (P::WarpShape, 0.3), (P::PivotHz, 700.0), (P::Replication, 0.6), (P::IntervalSt, 7.0),
                  (P::Diffusion, 0.15), (P::RadiusBins, 2.0), (P::TransientProtect, 0.5), (P::WetGainDb, 6.0), (P::Seed, 104.0)] },
    FactoryPreset { name: "Octave Swarm",
        description: "Octave copies above and below, smeared and gently recirculated: a chorus of octaves.",
        values: &[(P::Replication, 0.7), (P::IntervalSt, 12.0), (P::Diffusion, 0.4), (P::RadiusBins, 5.0), (P::Feedback, 0.3),
                  (P::TransientProtect, 0.45), (P::WetGainDb, 6.0), (P::Seed, 105.0)] },
    FactoryPreset { name: "Spectral Fog",
        description: "Heavy diffusion: partials blur into bands of noise-like breath around the original pitch. Mild.",
        values: &[(P::Diffusion, 0.85), (P::RadiusBins, 10.0), (P::Phase, 0.2), (P::Mix, 0.85), (P::TransientProtect, 0.5), (P::WetGainDb, 7.0), (P::Seed, 106.0)] },
    FactoryPreset { name: "Distant Particles",
        description: "Diffusion and deep moving phase with sparse erosion: the source dissolves into shimmering fragments.",
        values: &[(P::Diffusion, 0.6), (P::RadiusBins, 6.0), (P::Phase, 0.8), (P::Erosion, 0.5), (P::Density, 0.35), (P::EvolutionHz, 1.2),
                  (P::TransientProtect, 0.15), (P::WetGainDb, 8.0), (P::Seed, 107.0)] },
    FactoryPreset { name: "Hollow Signal",
        description: "Full-depth erosion: slow holes sweep through the spectrum like a many-band moving filter.",
        values: &[(P::Erosion, 1.0), (P::Density, 0.5), (P::EvolutionHz, 0.25), (P::TransientProtect, 0.2), (P::WetGainDb, 3.0), (P::Seed, 108.0)] },
    FactoryPreset { name: "Dissolving Voices",
        description: "Sparse erosion, phase motion and a short trail: sustained sources break up and smear. Made for voice.",
        values: &[(P::Erosion, 0.85), (P::Density, 0.4), (P::Phase, 0.55), (P::EvolutionHz, 0.6), (P::Feedback, 0.4),
                  (P::TransientProtect, 0.3), (P::WetGainDb, 4.0), (P::Seed, 109.0)] },
    FactoryPreset { name: "Phase Fracture",
        description: "Phase mutation only, fast: timbre stays, attacks soften and the image blurs. No protection.",
        values: &[(P::Phase, 1.0), (P::EvolutionHz, 2.5), (P::TransientProtect, 0.0), (P::Seed, 110.0)] },
    FactoryPreset { name: "Metallic Whisper",
        description: "A small downward translate blended with the source, phase motion and light erosion: a quiet metallic halo.",
        values: &[(P::WarpMode, 1.0), (P::WarpMix, 0.7), (P::WarpShape, -0.04), (P::Phase, 0.5), (P::Erosion, 0.4), (P::Density, 0.6),
                  (P::EvolutionHz, 0.15), (P::Mix, 0.8), (P::TransientProtect, 0.35), (P::WetGainDb, 4.0), (P::Seed, 111.0)] },
    FactoryPreset { name: "Recursive Decay",
        description: "Long spectral feedback drifting downward one bin per frame: every sound leaves a trail that sinks in pitch.",
        values: &[(P::Feedback, 0.82), (P::DriftBins, -1.0), (P::TransientProtect, 0.6), (P::WetGainDb, 9.0), (P::Seed, 112.0)] },
    FactoryPreset { name: "Inward Spiral",
        description: "Half-mirrored spectrum feeding a rising trail: reflections that climb away. Made for guitar.",
        values: &[(P::WarpMode, 2.0), (P::WarpMix, 0.6), (P::PivotHz, 2500.0), (P::Feedback, 0.8), (P::DriftBins, 2.0),
                  (P::TransientProtect, 0.45), (P::WetGainDb, 7.0), (P::Seed, 113.0)] },
    FactoryPreset { name: "Entropic Trail",
        description: "Eroded input into long, slowly rising feedback: holes move through a decaying cloud.",
        values: &[(P::Erosion, 0.7), (P::Density, 0.45), (P::EvolutionHz, 0.8), (P::Feedback, 0.85), (P::DriftBins, 1.0),
                  (P::TransientProtect, 0.3), (P::WetGainDb, 10.0), (P::Seed, 114.0)] },
    FactoryPreset { name: "Alien Orchestra",
        description: "All six operators at once: compressed ratios, copies an octave and a fifth away, smear, holes, phase motion and a sinking trail. Made for harmonic synths.",
        values: &[(P::WarpMode, 0.0), (P::WarpMix, 0.7), (P::WarpShape, -0.25), (P::PivotHz, 1200.0), (P::Replication, 0.5), (P::IntervalSt, 19.0),
                  (P::Diffusion, 0.3), (P::RadiusBins, 3.0), (P::Erosion, 0.4), (P::Density, 0.55), (P::Phase, 0.35), (P::EvolutionHz, 0.35),
                  (P::Feedback, 0.5), (P::DriftBins, -1.0), (P::TransientProtect, 0.35), (P::WetGainDb, 8.0), (P::Seed, 115.0)] },
    FactoryPreset { name: "Percussive Ruin",
        description: "Severe: shifted, copied, smeared, eroded and recirculated upward, with the attacks protected. Made for drums.",
        values: &[(P::WarpMode, 1.0), (P::WarpMix, 1.0), (P::WarpShape, 0.3), (P::Replication, 0.4), (P::IntervalSt, 5.0),
                  (P::Diffusion, 0.5), (P::RadiusBins, 8.0), (P::Erosion, 0.6), (P::Density, 0.4), (P::Phase, 0.7), (P::EvolutionHz, 1.5),
                  (P::Feedback, 0.7), (P::DriftBins, 3.0), (P::TransientProtect, 1.0), (P::WetGainDb, 5.0), (P::Seed, 116.0)] },
];

/// Finds a factory preset by name (ASCII case-insensitive).
pub fn find(name: &str) -> Option<&'static FactoryPreset> {
    FACTORY.iter().find(|p| p.name.eq_ignore_ascii_case(name.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{Preset, MAX_DESCRIPTION_BYTES, MAX_NAME_BYTES};

    #[test]
    fn reference_is_the_default_and_the_only_neutral_preset() {
        assert_eq!(FACTORY[0].name, REFERENCE);
        assert_eq!(FACTORY[0].patch(), Patch::default());
        for p in FACTORY.iter().skip(1) {
            assert!(!p.patch().is_spectrally_neutral(), "{} changes nothing", p.name);
        }
        assert!(FACTORY.len() > 16, "sixteen creative presets plus the reference");
    }

    #[test]
    fn every_preset_is_a_valid_distinct_document() {
        for (i, p) in FACTORY.iter().enumerate() {
            let patch = p.patch();
            assert!(patch.is_canonical(), "{}", p.name);
            // Every listed value is in range as written (nothing was clamped).
            for (id, v) in p.values {
                assert_eq!(patch.get(*id), *v, "{}: {} was clamped", p.name, id.desc().key);
            }
            assert!(p.name.len() <= MAX_NAME_BYTES && p.description.len() <= MAX_DESCRIPTION_BYTES);
            let doc = Preset::new(p.name, p.description, &patch).unwrap();
            assert_eq!(Preset::from_bytes(&doc.to_bytes()).unwrap().patch, patch);
            for q in FACTORY.iter().skip(i + 1) {
                assert_ne!(p.name, q.name);
                assert_ne!(patch, q.patch(), "{} and {} are the same patch", p.name, q.name);
            }
            assert_eq!(find(&p.name.to_uppercase()).map(|f| f.name), Some(p.name));
        }
        assert!(find("no such preset").is_none());
    }

    #[test]
    fn the_library_covers_every_operator_alone_and_stacked() {
        let uses = |f: &dyn Fn(&Patch) -> bool| FACTORY.iter().filter(|p| f(&p.patch())).count();
        for mode in 0..3 {
            assert!(uses(&|p| p.get(P::WarpMix) > 0.0 && p.get(P::WarpMode) == mode as f64) >= 1, "warp mode {mode}");
        }
        assert!(uses(&|p| p.get(P::Replication) > 0.0) >= 2);
        assert!(uses(&|p| p.get(P::Diffusion) > 0.0) >= 2);
        assert!(uses(&|p| p.get(P::Erosion) > 0.0) >= 2);
        assert!(uses(&|p| p.get(P::Phase) > 0.0) >= 2);
        assert!(uses(&|p| p.get(P::Feedback) > 0.0) >= 2);
        assert!(uses(&|p| p.get(P::TransientProtect) == 0.0) >= 1);
        // Feedback presets carry make-up gain (the recurrence scales new
        // input by 1 - G); none goes beyond +10 dB of the +12 dB available.
        assert!(FACTORY.iter().all(|p| p.patch().get(P::WetGainDb) <= 10.0));
        // Long trails use whole-bin drifts (a fractional drift averages
        // neighbouring bins and shortens trails of noisy material).
        assert!(FACTORY.iter().filter(|p| p.patch().get(P::Feedback) >= 0.7).all(|p| p.patch().get(P::DriftBins).fract() == 0.0));
    }
}
