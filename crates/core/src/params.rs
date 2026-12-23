//! The one parameter schema: stable numeric IDs, keys, physical ranges,
//! normalized mappings, text and smoothing times (TDD section 7).
//!
//! Canonical values are *plain* (physical) `f64`s. Hosts that speak
//! normalized values (VST3) convert at the adapter boundary through
//! [`ParamDesc::to_plain`] / [`ParamDesc::to_normalized`]; nothing else in the
//! project defines a range, a default or a rounding rule.

/// Number of parameters.
pub const PARAM_COUNT: usize = 19;
/// Number of Warp modes.
pub const WARP_MODE_COUNT: usize = 3;
/// Warp mode names, indexed by the plain value of [`ParamId::WarpMode`].
pub const WARP_MODE_NAMES: [&str; WARP_MODE_COUNT] = ["Bend", "Translate", "Mirror"];

/// Parameter identity. The discriminant is the stable host-visible ID; it is
/// never recycled.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[repr(u32)]
pub enum ParamId {
    WarpMode = 100,
    WarpMix = 101,
    WarpShape = 102,
    PivotHz = 103,
    Replication = 104,
    IntervalSt = 105,
    Diffusion = 106,
    RadiusBins = 107,
    Erosion = 108,
    Density = 109,
    Phase = 110,
    EvolutionHz = 111,
    Seed = 112,
    Feedback = 113,
    DriftBins = 114,
    TransientProtect = 115,
    Mix = 116,
    WetGainDb = 117,
    Bypass = 118,
}

/// First stable ID; IDs are contiguous from here.
pub const FIRST_ID: u32 = 100;

impl ParamId {
    /// Every parameter in ID order.
    pub const ALL: [ParamId; PARAM_COUNT] = [
        ParamId::WarpMode,
        ParamId::WarpMix,
        ParamId::WarpShape,
        ParamId::PivotHz,
        ParamId::Replication,
        ParamId::IntervalSt,
        ParamId::Diffusion,
        ParamId::RadiusBins,
        ParamId::Erosion,
        ParamId::Density,
        ParamId::Phase,
        ParamId::EvolutionHz,
        ParamId::Seed,
        ParamId::Feedback,
        ParamId::DriftBins,
        ParamId::TransientProtect,
        ParamId::Mix,
        ParamId::WetGainDb,
        ParamId::Bypass,
    ];

    /// Stable host-visible ID.
    #[inline]
    pub const fn id(self) -> u32 {
        self as u32
    }

    /// Dense index `0..PARAM_COUNT`.
    #[inline]
    pub const fn index(self) -> usize {
        (self as u32 - FIRST_ID) as usize
    }

    /// Looks a parameter up by its stable ID.
    #[inline]
    pub fn from_id(id: u32) -> Option<ParamId> {
        if id >= FIRST_ID && ((id - FIRST_ID) as usize) < PARAM_COUNT {
            Some(ParamId::ALL[(id - FIRST_ID) as usize])
        } else {
            None
        }
    }

    /// Looks a parameter up by its dense index.
    #[inline]
    pub fn from_index(index: usize) -> Option<ParamId> {
        ParamId::ALL.get(index).copied()
    }

    /// Looks a parameter up by its state key.
    pub fn from_key(key: &str) -> Option<ParamId> {
        DESCRIPTORS.iter().find(|d| d.key == key).map(|d| d.id)
    }

    /// The descriptor of this parameter.
    #[inline]
    pub fn desc(self) -> &'static ParamDesc {
        &DESCRIPTORS[self.index()]
    }
}

/// How a parameter maps between normalized and plain values.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// `plain = min + n * (max - min)`.
    Linear,
    /// `plain = min * (max / min)^n`.
    Log,
    /// Integer steps between `min` and `max`.
    Int,
    /// Named choices `0..=max`.
    Choice,
    /// Off/on.
    Toggle,
}

/// Editor grouping, in pipeline order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Group {
    Warp,
    Replication,
    Diffusion,
    Erosion,
    Phase,
    Motion,
    Feedback,
    Protect,
    Output,
}

/// How the engine moves from the current to a new value.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Transition {
    /// One-pole per sample with this time constant in milliseconds, in the
    /// plain domain.
    Smooth(f64),
    /// One-pole per sample in the natural-log domain of the plain value.
    SmoothLog(f64),
    /// One-pole per sample in the linear-gain domain of a dB value.
    SmoothGain(f64),
    /// Linear ramp with exact endpoints over this many milliseconds.
    Ramp(f64),
    /// Taken at the next analysis frame (discrete selectors, seed).
    Frame,
}

/// Static description of one parameter.
#[derive(Clone, Copy, Debug)]
pub struct ParamDesc {
    pub id: ParamId,
    /// Stable key used in state and preset documents.
    pub key: &'static str,
    /// Display name.
    pub name: &'static str,
    pub kind: Kind,
    pub min: f64,
    pub max: f64,
    pub default: f64,
    pub unit: &'static str,
    pub transition: Transition,
    pub group: Group,
    /// One-sentence help shown by the editor.
    pub help: &'static str,
}

const fn p(
    id: ParamId,
    key: &'static str,
    name: &'static str,
    kind: Kind,
    min: f64,
    max: f64,
    default: f64,
    unit: &'static str,
    transition: Transition,
    group: Group,
    help: &'static str,
) -> ParamDesc {
    ParamDesc { id, key, name, kind, min, max, default, unit, transition, group, help }
}

use Group as G;
use Kind as K;
use ParamId as P;
use Transition as T;

/// The parameter table, indexed by [`ParamId::index`].
#[rustfmt::skip]
pub static DESCRIPTORS: [ParamDesc; PARAM_COUNT] = [
    p(P::WarpMode, "warp_mode", "Warp Mode", K::Choice, 0.0, 2.0, 0.0, "", T::Frame, G::Warp,
      "Bend spreads or compresses frequency ratios around Pivot, Translate shifts every frequency by the same number of hertz, Mirror reflects the spectrum around Pivot. A change fades the warped part out over two frames, switches, and fades it back in."),
    p(P::WarpMix, "warp_mix", "Warp", K::Linear, 0.0, 1.0, 0.0, "", T::Smooth(25.0), G::Warp,
      "How much of the spectrum takes the warped path; the rest stays where it was."),
    p(P::WarpShape, "warp_shape", "Shape", K::Linear, -1.0, 1.0, 0.0, "", T::Smooth(30.0), G::Warp,
      "Bend: exponent 2^(2*Shape) applied to the frequency ratio. Translate: shift of 2000 Hz times Shape. Not used by Mirror."),
    p(P::PivotHz, "pivot_hz", "Pivot", K::Log, 80.0, 8000.0, 1000.0, "Hz", T::SmoothLog(30.0), G::Warp,
      "The frequency Bend leaves in place and Mirror reflects around. Not used by Translate."),
    p(P::Replication, "replication", "Replication", K::Linear, 0.0, 0.8, 0.0, "", T::Smooth(25.0), G::Replication,
      "Share of the spectrum copied up and down by Interval (half each)."),
    p(P::IntervalSt, "interval_st", "Interval", K::Linear, 1.0, 24.0, 12.0, "st", T::Smooth(30.0), G::Replication,
      "Distance of the two copies from the original, in semitones."),
    p(P::Diffusion, "diffusion", "Diffusion", K::Linear, 0.0, 1.0, 0.0, "", T::Smooth(25.0), G::Diffusion,
      "Share of each frequency bin smeared onto its neighbours."),
    p(P::RadiusBins, "radius_bins", "Radius", K::Linear, 1.0, 12.0, 4.0, "bins", T::Smooth(30.0), G::Diffusion,
      "How far Diffusion reaches, in FFT bins to each side. The width in hertz depends on the sample rate."),
    p(P::Erosion, "erosion", "Erosion", K::Linear, 0.0, 1.0, 0.0, "", T::Smooth(25.0), G::Erosion,
      "Depth of the moving spectral holes."),
    p(P::Density, "density", "Density", K::Linear, 0.05, 0.95, 0.5, "", T::Smooth(30.0), G::Erosion,
      "How much of the moving mask lets sound through. Not an exact share of bins."),
    p(P::Phase, "phase", "Phase Mutation", K::Linear, 0.0, 1.0, 0.0, "", T::Smooth(30.0), G::Phase,
      "Depth of the slowly moving phase rotation (up to half a turn). Smears and decorrelates; at full depth attacks soften."),
    p(P::EvolutionHz, "evolution_hz", "Evolution", K::Log, 0.02, 4.0, 0.2, "Hz", T::SmoothLog(40.0), G::Motion,
      "Speed of the pattern that moves the Erosion holes and the Phase Mutation."),
    p(P::Seed, "seed", "Seed", K::Int, 0.0, 65535.0, 2026.0, "", T::Frame, G::Motion,
      "Selects the pattern. Same seed, same input, same result; a change glides over about 30 ms."),
    p(P::Feedback, "feedback", "Feedback", K::Linear, 0.0, 0.96, 0.0, "", T::Smooth(30.0), G::Feedback,
      "Share of the previous spectral frame fed into the next one. Bounded: it trades attack for trails and cannot run away."),
    p(P::DriftBins, "drift_bins", "Drift", K::Linear, -8.0, 8.0, 0.0, "bins/hop", T::Smooth(30.0), G::Feedback,
      "How far the fed-back spectrum moves each frame, in FFT bins. The speed in hertz depends on the sample rate."),
    p(P::TransientProtect, "transient_protect", "Protect", K::Linear, 0.0, 1.0, 0.35, "", T::Smooth(20.0), G::Protect,
      "How much of the unprocessed spectrum is restored on detected attacks."),
    p(P::Mix, "mix", "Mix", K::Linear, 0.0, 1.0, 1.0, "", T::Smooth(10.0), G::Output,
      "Linear blend of the delayed dry signal and the wet signal. Both are aligned to the reported latency."),
    p(P::WetGainDb, "wet_gain_db", "Wet Gain", K::Linear, -36.0, 12.0, 0.0, "dB", T::SmoothGain(20.0), G::Output,
      "Gain of the wet signal only, before its safety ceiling. The dry signal is never changed."),
    p(P::Bypass, "bypass", "Bypass", K::Toggle, 0.0, 1.0, 0.0, "", T::Ramp(5.0), G::Output,
      "Crossfades to the delayed dry signal over 5 ms. Latency stays the same and processing continues inside."),
];

/// Rounds to 12 significant digits, so a value that went through a
/// normalized host round trip reads back as what was set.
pub fn round_sig(v: f64) -> f64 {
    if v == 0.0 || !v.is_finite() {
        return v;
    }
    let mag = v.abs().log10().floor();
    let scale = 10f64.powf(11.0 - mag);
    if !scale.is_finite() || scale == 0.0 {
        return v;
    }
    (v * scale).round() / scale
}

impl ParamDesc {
    /// `true` for stepped (non-continuous) parameters.
    #[inline]
    pub fn is_stepped(&self) -> bool {
        matches!(self.kind, Kind::Int | Kind::Choice | Kind::Toggle)
    }

    /// Number of discrete steps minus one (`0` for continuous parameters).
    #[inline]
    pub fn step_count(&self) -> u32 {
        if self.is_stepped() {
            (self.max - self.min).round() as u32
        } else {
            0
        }
    }

    /// Normalized default.
    #[inline]
    pub fn default_normalized(&self) -> f64 {
        self.to_normalized(self.default)
    }

    /// Converts a normalized value to the plain domain. The input is clamped
    /// (non-finite reads as 0); stepped parameters round to the nearest step.
    pub fn to_plain(&self, normalized: f64) -> f64 {
        let n = if normalized.is_finite() { normalized.clamp(0.0, 1.0) } else { 0.0 };
        match self.kind {
            Kind::Linear => round_sig(self.min + n * (self.max - self.min)).clamp(self.min, self.max),
            Kind::Log => round_sig(self.min * (self.max / self.min).powf(n)).clamp(self.min, self.max),
            Kind::Int | Kind::Choice | Kind::Toggle => (self.min + n * (self.max - self.min)).round().clamp(self.min, self.max),
        }
    }

    /// Converts a plain value to normalized. Finite out-of-range values are
    /// clamped (non-finite reads as the default); stepped parameters round to
    /// the nearest step.
    pub fn to_normalized(&self, plain: f64) -> f64 {
        let v = if plain.is_finite() { plain.clamp(self.min, self.max) } else { self.default };
        match self.kind {
            Kind::Linear => (v - self.min) / (self.max - self.min),
            Kind::Log => ((v / self.min).ln() / (self.max / self.min).ln()).clamp(0.0, 1.0),
            Kind::Int | Kind::Choice | Kind::Toggle => (v.round() - self.min) / (self.max - self.min),
        }
    }

    /// Canonicalizes an incoming plain value: `None` for NaN/Inf (ignored by
    /// the caller), finite values clamped to the range, stepped values
    /// rounded to the nearest step (half away from zero).
    #[inline]
    pub fn sanitize_plain(&self, plain: f64) -> Option<f64> {
        if !plain.is_finite() {
            return None;
        }
        let v = plain.max(self.min).min(self.max);
        Some(if self.is_stepped() { v.round().max(self.min).min(self.max) } else { v })
    }

    /// Canonicalizes an incoming normalized value into a plain value, or
    /// `None` for NaN/Inf.
    #[inline]
    pub fn sanitize_normalized(&self, normalized: f64) -> Option<f64> {
        if !normalized.is_finite() {
            return None;
        }
        Some(self.to_plain(normalized))
    }

    /// `true` if `plain` is exactly a value this parameter can hold (strict
    /// check used by state loading: in range, finite, integral if stepped).
    pub fn accepts_exact(&self, plain: f64) -> bool {
        plain.is_finite() && plain >= self.min && plain <= self.max && (!self.is_stepped() || plain.fract() == 0.0)
    }

    /// Formats a plain value for display. Allocates; never call on the audio
    /// thread.
    pub fn format_plain(&self, plain: f64) -> String {
        match self.id {
            ParamId::WarpMode => {
                let i = plain.round().clamp(0.0, (WARP_MODE_COUNT - 1) as f64) as usize;
                WARP_MODE_NAMES[i].to_string()
            }
            ParamId::Bypass => {
                if plain >= 0.5 {
                    "On".to_string()
                } else {
                    "Off".to_string()
                }
            }
            ParamId::Seed => format!("{}", plain.round() as i64),
            ParamId::PivotHz => format!("{plain:.1} Hz"),
            ParamId::EvolutionHz => format!("{plain:.3} Hz"),
            ParamId::IntervalSt => format!("{plain:.2} st"),
            ParamId::RadiusBins => format!("{plain:.2} bins"),
            ParamId::DriftBins => format!("{plain:+.2} bins/hop"),
            ParamId::WetGainDb => format!("{plain:+.1} dB"),
            ParamId::WarpShape => format!("{plain:+.3}"),
            _ => {
                debug_assert!(self.shows_percent());
                format!("{:.1} %", plain * 100.0)
            }
        }
    }

    /// Formats a normalized value for display.
    pub fn format_normalized(&self, normalized: f64) -> String {
        self.format_plain(self.to_plain(normalized))
    }

    /// `true` for the parameters that are shown as a percentage of their
    /// plain value (`0.5` reads "50.0 %").
    pub fn shows_percent(&self) -> bool {
        matches!(
            self.id,
            ParamId::WarpMix
                | ParamId::Replication
                | ParamId::Diffusion
                | ParamId::Erosion
                | ParamId::Density
                | ParamId::Phase
                | ParamId::Feedback
                | ParamId::TransientProtect
                | ParamId::Mix
        )
    }

    /// Parses display text back to a plain value (clamped and stepped like
    /// [`sanitize_plain`](Self::sanitize_plain)).
    ///
    /// The text is a number, optionally followed by the parameter's own
    /// unit: what [`format_plain`](Self::format_plain) writes, with or
    /// without the unit. Mode names and `on`/`off` are accepted for the two
    /// named parameters. Three rules follow from how values are *shown*:
    ///
    /// * a parameter shown as a percentage is typed as a percentage, with or
    ///   without the sign: `30` and `30 %` are both 0.30 (so `0.3` is 0.3 %);
    /// * a frequency may carry `k` or `kHz`: `1.6 kHz` is 1600 Hz;
    /// * any other trailing text is not a value: `None`, never a guess.
    pub fn parse_plain(&self, text: &str) -> Option<f64> {
        let t = text.trim();
        if t.is_empty() || t.len() > 64 {
            return None;
        }
        match self.id {
            ParamId::WarpMode => {
                if let Some(i) = WARP_MODE_NAMES.iter().position(|m| m.eq_ignore_ascii_case(t)) {
                    return Some(i as f64);
                }
            }
            ParamId::Bypass => {
                if t.eq_ignore_ascii_case("on") {
                    return Some(1.0);
                }
                if t.eq_ignore_ascii_case("off") {
                    return Some(0.0);
                }
            }
            _ => {}
        }
        let (number, rest) = leading_number(t)?;
        let suffix = rest.trim();
        let plain = if self.shows_percent() {
            if !(suffix.is_empty() || suffix == "%") {
                return None;
            }
            number / 100.0
        } else if self.unit == "Hz" {
            if suffix.is_empty() || suffix.eq_ignore_ascii_case("hz") {
                number
            } else if suffix.eq_ignore_ascii_case("k") || suffix.eq_ignore_ascii_case("khz") {
                number * 1000.0
            } else {
                return None;
            }
        } else if suffix.is_empty()
            || suffix.eq_ignore_ascii_case(self.unit)
            || (self.id == ParamId::DriftBins && suffix.eq_ignore_ascii_case("bins"))
        {
            number
        } else {
            return None;
        };
        self.sanitize_plain(plain)
    }
}

/// Splits `text` into the decimal number it starts with and the rest:
/// an optional sign, digits with an optional fraction (at least one digit),
/// and an exponent only if it is complete (`e`, an optional sign, a digit).
/// `None` if there is no number or it is not finite.
fn leading_number(text: &str) -> Option<(f64, &str)> {
    let b = text.as_bytes();
    let mut i = 0;
    if i < b.len() && (b[i] == b'+' || b[i] == b'-') {
        i += 1;
    }
    let mut digits = 0;
    while i < b.len() && b[i].is_ascii_digit() {
        i += 1;
        digits += 1;
    }
    if i < b.len() && b[i] == b'.' {
        i += 1;
        while i < b.len() && b[i].is_ascii_digit() {
            i += 1;
            digits += 1;
        }
    }
    if digits == 0 {
        return None;
    }
    if i < b.len() && (b[i] == b'e' || b[i] == b'E') {
        let mut j = i + 1;
        if j < b.len() && (b[j] == b'+' || b[j] == b'-') {
            j += 1;
        }
        if j < b.len() && b[j].is_ascii_digit() {
            while j < b.len() && b[j].is_ascii_digit() {
                j += 1;
            }
            i = j;
        }
    }
    let number: f64 = text[..i].parse().ok()?;
    number.is_finite().then_some((number, &text[i..]))
}

/// A complete set of plain parameter values: the patch.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Patch(pub [f64; PARAM_COUNT]);

impl Default for Patch {
    fn default() -> Self {
        Patch(std::array::from_fn(|i| DESCRIPTORS[i].default))
    }
}

impl Patch {
    /// Plain value.
    #[inline]
    pub fn get(&self, id: ParamId) -> f64 {
        self.0[id.index()]
    }

    /// Normalized value.
    #[inline]
    pub fn normalized(&self, id: ParamId) -> f64 {
        id.desc().to_normalized(self.0[id.index()])
    }

    /// Sets a plain value after canonicalizing it. Returns `false` (and
    /// changes nothing) for NaN/Inf.
    #[inline]
    pub fn set(&mut self, id: ParamId, plain: f64) -> bool {
        match id.desc().sanitize_plain(plain) {
            Some(v) => {
                self.0[id.index()] = v;
                true
            }
            None => false,
        }
    }

    /// Sets from a normalized value. Returns `false` for NaN/Inf.
    #[inline]
    pub fn set_normalized(&mut self, id: ParamId, normalized: f64) -> bool {
        match id.desc().sanitize_normalized(normalized) {
            Some(v) => {
                self.0[id.index()] = v;
                true
            }
            None => false,
        }
    }

    /// Builder form of [`set`](Self::set).
    pub fn with(mut self, id: ParamId, plain: f64) -> Self {
        self.set(id, plain);
        self
    }

    /// `true` if every value is exactly representable by its parameter.
    pub fn is_canonical(&self) -> bool {
        DESCRIPTORS.iter().all(|d| d.accepts_exact(self.0[d.id.index()]))
    }

    /// `true` if no spectral operator changes the signal: the wet path is
    /// the plain STFT reconstruction of the input.
    pub fn is_spectrally_neutral(&self) -> bool {
        let warp_idle = self.get(P::WarpMix) == 0.0 || (self.get(P::WarpMode) != 2.0 && self.get(P::WarpShape) == 0.0);
        warp_idle
            && self.get(P::Replication) == 0.0
            && self.get(P::Diffusion) == 0.0
            && self.get(P::Erosion) == 0.0
            && self.get(P::Phase) == 0.0
            && self.get(P::Feedback) == 0.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids_keys_and_indices_are_the_contract() {
        let expected: [(u32, &str); PARAM_COUNT] = [
            (100, "warp_mode"),
            (101, "warp_mix"),
            (102, "warp_shape"),
            (103, "pivot_hz"),
            (104, "replication"),
            (105, "interval_st"),
            (106, "diffusion"),
            (107, "radius_bins"),
            (108, "erosion"),
            (109, "density"),
            (110, "phase"),
            (111, "evolution_hz"),
            (112, "seed"),
            (113, "feedback"),
            (114, "drift_bins"),
            (115, "transient_protect"),
            (116, "mix"),
            (117, "wet_gain_db"),
            (118, "bypass"),
        ];
        for (i, (id, key)) in expected.iter().enumerate() {
            let d = &DESCRIPTORS[i];
            assert_eq!(d.id.id(), *id);
            assert_eq!(d.key, *key);
            assert_eq!(d.id.index(), i);
            assert_eq!(ParamId::from_id(*id), Some(d.id));
            assert_eq!(ParamId::from_key(key), Some(d.id));
            assert_eq!(ParamId::from_index(i), Some(d.id));
        }
        assert_eq!(ParamId::from_id(99), None);
        assert_eq!(ParamId::from_id(119), None);
        assert_eq!(ParamId::from_id(0), None);
        assert_eq!(ParamId::from_key("nope"), None);
    }

    #[test]
    fn defaults_are_the_neutral_patch_of_the_contract() {
        let d = Patch::default();
        let want = [0.0, 0.0, 0.0, 1000.0, 0.0, 12.0, 0.0, 4.0, 0.0, 0.5, 0.0, 0.2, 2026.0, 0.0, 0.0, 0.35, 1.0, 0.0, 0.0];
        assert_eq!(d.0, want);
        assert!(d.is_canonical());
        assert!(d.is_spectrally_neutral());
    }

    #[test]
    fn mappings_round_trip_and_clamp() {
        for d in DESCRIPTORS.iter() {
            assert_eq!(d.to_plain(0.0), d.min, "{}", d.key);
            assert_eq!(d.to_plain(1.0), d.max, "{}", d.key);
            assert_eq!(d.to_plain(-3.0), d.min);
            assert_eq!(d.to_plain(7.0), d.max);
            assert_eq!(d.to_plain(f64::NAN), d.min);
            assert_eq!(d.to_normalized(d.min), 0.0);
            assert!((d.to_normalized(d.max) - 1.0).abs() < 1e-15);
            assert_eq!(d.sanitize_plain(f64::NAN), None);
            assert_eq!(d.sanitize_plain(f64::INFINITY), None);
            assert_eq!(d.sanitize_plain(d.max + 1e9), Some(d.max));
            assert_eq!(d.sanitize_plain(d.min - 1e9), Some(d.min));
            for k in 0..=200 {
                let n = k as f64 / 200.0;
                let plain = d.to_plain(n);
                assert!(plain >= d.min && plain <= d.max);
                let back = d.to_plain(d.to_normalized(plain));
                let tol = 1e-9 * (d.max - d.min).abs().max(1.0);
                assert!((back - plain).abs() <= tol, "{}: {plain} -> {back}", d.key);
                if d.is_stepped() {
                    assert_eq!(plain.fract(), 0.0);
                    assert_eq!(back, plain);
                }
            }
        }
        let pivot = ParamId::PivotHz.desc();
        assert!((pivot.to_plain(0.5) - 800.0).abs() < 1e-9);
        let evo = ParamId::EvolutionHz.desc();
        assert!((evo.to_plain(0.5) - (0.02f64 * 4.0).sqrt()).abs() < 1e-9);
    }

    #[test]
    fn every_step_of_stepped_parameters_survives_normalization() {
        let seed = ParamId::Seed.desc();
        assert_eq!(seed.step_count(), 65535);
        for v in 0..=65535u32 {
            let n = seed.to_normalized(v as f64);
            assert_eq!(seed.to_plain(n), v as f64);
        }
        assert_eq!(ParamId::WarpMode.desc().step_count(), 2);
        assert_eq!(ParamId::Bypass.desc().step_count(), 1);
        assert_eq!(ParamId::Mix.desc().step_count(), 0);
        assert_eq!(seed.sanitize_plain(12.5), Some(13.0));
        assert_eq!(seed.sanitize_plain(-0.4), Some(0.0));
    }

    #[test]
    fn text_round_trips() {
        for d in DESCRIPTORS.iter() {
            for k in 0..=20 {
                let plain = d.to_plain(k as f64 / 20.0);
                let text = d.format_plain(plain);
                let back = d.parse_plain(&text).unwrap_or_else(|| panic!("{}: cannot parse {text:?}", d.key));
                let tol = match d.id {
                    ParamId::PivotHz => 0.051,
                    ParamId::WetGainDb => 0.051,
                    _ => 0.00051 * (d.max - d.min).abs().max(1.0),
                };
                assert!((back - plain).abs() <= tol, "{}: {plain} -> {text:?} -> {back}", d.key);
            }
        }
        assert_eq!(ParamId::WarpMode.desc().parse_plain("mirror"), Some(2.0));
        assert_eq!(ParamId::Bypass.desc().parse_plain("ON"), Some(1.0));
        assert_eq!(ParamId::Mix.desc().parse_plain(""), None);
        assert_eq!(ParamId::Mix.desc().parse_plain("abc"), None);
        assert_eq!(ParamId::Mix.desc().parse_plain("nan"), None);
        assert_eq!(ParamId::Mix.desc().parse_plain("inf"), None);
        assert_eq!(ParamId::WetGainDb.desc().parse_plain("+99 dB"), Some(12.0));
    }

    #[test]
    fn typed_values_mean_what_the_display_shows() {
        let close = |got: Option<f64>, want: f64| got.is_some_and(|v| (v - want).abs() <= 1e-12 * want.abs().max(1.0));
        // A parameter shown as a percentage is typed as one, sign or not.
        for id in ParamId::ALL {
            let d = id.desc();
            assert_eq!(d.shows_percent(), d.format_plain(d.default).ends_with('%'), "{}", d.key);
        }
        let mix = ParamId::Mix.desc();
        assert!(close(mix.parse_plain("30"), 0.30), "a bare 30 is 30 %, not the maximum");
        assert!(close(mix.parse_plain("30 %"), 0.30));
        assert!(close(mix.parse_plain("30%"), 0.30));
        assert!(close(mix.parse_plain(" 12.5 "), 0.125));
        assert!(close(mix.parse_plain("0.3"), 0.003));
        assert_eq!(mix.parse_plain("100"), Some(1.0));
        assert_eq!(mix.parse_plain("250"), Some(1.0), "out of range is clamped");
        assert!(close(ParamId::Feedback.desc().parse_plain("96"), 0.96));
        assert!(close(ParamId::Replication.desc().parse_plain("75"), 0.75));
        assert_eq!(ParamId::Erosion.desc().parse_plain("75 dB"), None, "a foreign unit is not a value");
        // Exponents, complete or not.
        let evo = ParamId::EvolutionHz.desc();
        assert!(close(evo.parse_plain("1e-1"), 0.1));
        assert!(close(evo.parse_plain("2.5E-1 Hz"), 0.25));
        assert!(close(evo.parse_plain("2e0"), 2.0));
        assert!(close(ParamId::PivotHz.desc().parse_plain("1.2e3"), 1200.0));
        assert_eq!(evo.parse_plain("1e"), None, "a dangling exponent is trailing text");
        assert_eq!(evo.parse_plain("e3"), None);
        assert_eq!(evo.parse_plain("."), None);
        assert_eq!(evo.parse_plain("-"), None);
        // Frequencies may be typed the way the editor shows them.
        let pivot = ParamId::PivotHz.desc();
        assert!(close(pivot.parse_plain("1.6 kHz"), 1600.0));
        assert!(close(pivot.parse_plain("1.6k"), 1600.0));
        assert!(close(pivot.parse_plain("440"), 440.0));
        assert!(close(pivot.parse_plain("440 hz"), 440.0));
        assert_eq!(pivot.parse_plain("440 st"), None);
        assert_eq!(pivot.parse_plain("20 kHz"), Some(8000.0));
        // Units of the other parameters; nothing else.
        assert_eq!(ParamId::IntervalSt.desc().parse_plain("7 st"), Some(7.0));
        assert_eq!(ParamId::IntervalSt.desc().parse_plain("7 semitones"), None);
        assert_eq!(ParamId::DriftBins.desc().parse_plain("-1.5 bins/hop"), Some(-1.5));
        assert_eq!(ParamId::DriftBins.desc().parse_plain("-1.5 bins"), Some(-1.5));
        assert_eq!(ParamId::RadiusBins.desc().parse_plain("4 bins"), Some(4.0));
        assert_eq!(ParamId::WetGainDb.desc().parse_plain("-3"), Some(-3.0));
        assert_eq!(ParamId::WetGainDb.desc().parse_plain("-3 db"), Some(-3.0));
        assert_eq!(ParamId::WarpShape.desc().parse_plain("-.25"), Some(-0.25));
        assert_eq!(ParamId::WarpShape.desc().parse_plain("+0.250"), Some(0.25));
        assert_eq!(ParamId::Seed.desc().parse_plain("103"), Some(103.0));
        assert_eq!(ParamId::Seed.desc().parse_plain("103 x"), None);
        assert_eq!(ParamId::WarpMode.desc().parse_plain("1"), Some(1.0));
        assert_eq!(ParamId::Bypass.desc().parse_plain("1"), Some(1.0));
    }

    #[test]
    fn patch_setters_canonicalize() {
        let mut p = Patch::default();
        assert!(!p.set(ParamId::Mix, f64::NAN));
        assert_eq!(p.get(ParamId::Mix), 1.0);
        assert!(p.set(ParamId::Mix, -4.0));
        assert_eq!(p.get(ParamId::Mix), 0.0);
        assert!(p.set(ParamId::WarpMode, 1.4));
        assert_eq!(p.get(ParamId::WarpMode), 1.0);
        assert!(p.set_normalized(ParamId::Seed, 1.0));
        assert_eq!(p.get(ParamId::Seed), 65535.0);
        assert!(!Patch::default().with(ParamId::WarpMix, 0.5).with(ParamId::WarpShape, 0.3).is_spectrally_neutral());
        assert!(Patch::default().with(ParamId::WarpMix, 0.5).is_spectrally_neutral());
        assert!(!Patch::default().with(ParamId::WarpMix, 0.5).with(ParamId::WarpMode, 2.0).is_spectrally_neutral());
    }
}
