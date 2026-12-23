//! Versioned, host-independent state and preset documents (TDD section 8).
//!
//! One canonical JSON document is the CLAP state, both VST3 state streams
//! and the body of a `.mutationpreset` file. It holds the patch (plain
//! values by stable key) and nothing else: no audio history, no pattern
//! clock, no meter, no window size, no file reference.
//!
//! Loading is strict and transactional. A document is parsed and validated
//! completely into a new [`Patch`] before anything is applied; every key is
//! required, unknown and duplicate keys are errors, numbers must be finite,
//! in range and integral where the parameter is stepped. Any error leaves
//! the caller's current patch untouched.

use crate::params::{ParamId, Patch, DESCRIPTORS, PARAM_COUNT};
use serde::de::{self, Deserialize, Deserializer, MapAccess, SeqAccess, Visitor};
use std::fmt;

/// `kind` of a state document.
pub const STATE_KIND: &str = "mutation-state";
/// `kind` of a preset document.
pub const PRESET_KIND: &str = "mutation-preset";
/// Current (and only) schema version.
pub const STATE_VERSION: i64 = 1;
/// Largest accepted document in bytes.
pub const MAX_STATE_BYTES: usize = 64 * 1024;
/// Preset file extension (without the dot).
pub const PRESET_EXTENSION: &str = "mutationpreset";
/// Longest accepted preset name in bytes.
pub const MAX_NAME_BYTES: usize = 128;
/// Longest accepted preset description in bytes.
pub const MAX_DESCRIPTION_BYTES: usize = 512;

/// Why a document was rejected.
#[derive(Clone, Debug, PartialEq)]
pub enum StateError {
    /// Larger than [`MAX_STATE_BYTES`].
    TooLarge(usize),
    /// Not one valid UTF-8 JSON object (includes duplicate keys, truncation,
    /// trailing data and non-finite numbers).
    Malformed(String),
    /// `kind` is missing or names a different document type.
    WrongKind,
    /// `version` is missing, not an integer, or not supported by this build.
    UnsupportedVersion,
    /// A required key is missing.
    Missing(String),
    /// A key this schema does not define.
    Unknown(String),
    /// A key has the wrong type or a value outside its domain.
    BadField(String),
}

impl fmt::Display for StateError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            StateError::TooLarge(n) => write!(f, "document is {n} bytes; the limit is {MAX_STATE_BYTES}"),
            StateError::Malformed(e) => write!(f, "not a valid document: {e}"),
            StateError::WrongKind => write!(f, "not a Mutation document of the expected kind"),
            StateError::UnsupportedVersion => write!(f, "unsupported document version (this build reads version {STATE_VERSION})"),
            StateError::Missing(name) => write!(f, "required key `{name}` is missing"),
            StateError::Unknown(name) => write!(f, "unknown key `{name}`"),
            StateError::BadField(name) => write!(f, "key `{name}` has the wrong type or value"),
        }
    }
}

impl std::error::Error for StateError {}

/// JSON value that refuses duplicate object keys and keeps integers apart
/// from other numbers, so a document can never mean two different things
/// depending on which duplicate a reader keeps.
#[derive(Clone, Debug, PartialEq)]
enum J {
    Null,
    Bool(bool),
    Int(i64),
    Num(f64),
    Str(String),
    Arr(Vec<J>),
    Obj(Vec<(String, J)>),
}

struct JVisitor;

impl<'de> Visitor<'de> for JVisitor {
    type Value = J;

    fn expecting(&self, f: &mut fmt::Formatter) -> fmt::Result {
        f.write_str("a JSON value")
    }

    fn visit_bool<E>(self, v: bool) -> Result<J, E> {
        Ok(J::Bool(v))
    }

    fn visit_i64<E>(self, v: i64) -> Result<J, E> {
        Ok(J::Int(v))
    }

    fn visit_u64<E: de::Error>(self, v: u64) -> Result<J, E> {
        i64::try_from(v).map(J::Int).map_err(|_| E::custom("integer out of range"))
    }

    fn visit_f64<E: de::Error>(self, v: f64) -> Result<J, E> {
        if v.is_finite() {
            Ok(J::Num(v))
        } else {
            Err(E::custom("non-finite number"))
        }
    }

    fn visit_str<E>(self, v: &str) -> Result<J, E> {
        Ok(J::Str(v.to_owned()))
    }

    fn visit_string<E>(self, v: String) -> Result<J, E> {
        Ok(J::Str(v))
    }

    fn visit_unit<E>(self) -> Result<J, E> {
        Ok(J::Null)
    }

    fn visit_none<E>(self) -> Result<J, E> {
        Ok(J::Null)
    }

    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<J, A::Error> {
        let mut out = Vec::new();
        while let Some(v) = seq.next_element::<J>()? {
            out.push(v);
        }
        Ok(J::Arr(out))
    }

    fn visit_map<A: MapAccess<'de>>(self, mut map: A) -> Result<J, A::Error> {
        let mut out: Vec<(String, J)> = Vec::new();
        // A set, so the check stays linear for documents with very many keys.
        let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
        while let Some(key) = map.next_key::<String>()? {
            if !seen.insert(key.clone()) {
                return Err(de::Error::custom(format!("duplicate key `{key}`")));
            }
            let value = map.next_value::<J>()?;
            out.push((key, value));
        }
        Ok(J::Obj(out))
    }
}

impl<'de> Deserialize<'de> for J {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<J, D::Error> {
        d.deserialize_any(JVisitor)
    }
}

fn parse(bytes: &[u8]) -> Result<Vec<(String, J)>, StateError> {
    if bytes.len() > MAX_STATE_BYTES {
        return Err(StateError::TooLarge(bytes.len()));
    }
    // `from_slice` requires valid UTF-8 and rejects anything but whitespace
    // after the value.
    let j: J = serde_json::from_slice(bytes).map_err(|e| StateError::Malformed(e.to_string()))?;
    match j {
        J::Obj(members) => Ok(members),
        _ => Err(StateError::Malformed("top level is not an object".into())),
    }
}

fn get<'a>(members: &'a [(String, J)], key: &str) -> Option<&'a J> {
    members.iter().find(|(k, _)| k == key).map(|(_, v)| v)
}

fn check_keys(members: &[(String, J)], allowed: &[&str]) -> Result<(), StateError> {
    for (k, _) in members {
        if !allowed.contains(&k.as_str()) {
            return Err(StateError::Unknown(k.clone()));
        }
    }
    Ok(())
}

fn check_header(members: &[(String, J)], kind: &str) -> Result<(), StateError> {
    match get(members, "kind") {
        Some(J::Str(k)) if k == kind => {}
        _ => return Err(StateError::WrongKind),
    }
    match get(members, "version") {
        Some(J::Int(v)) if *v == STATE_VERSION => Ok(()),
        _ => Err(StateError::UnsupportedVersion),
    }
}

fn patch_from(value: Option<&J>) -> Result<Patch, StateError> {
    let Some(value) = value else {
        return Err(StateError::Missing("params".into()));
    };
    let J::Obj(members) = value else {
        return Err(StateError::BadField("params".into()));
    };
    for (k, _) in members {
        if ParamId::from_key(k).is_none() {
            return Err(StateError::Unknown(k.clone()));
        }
    }
    let mut values = [0.0; PARAM_COUNT];
    for d in DESCRIPTORS.iter() {
        let v = match get(members, d.key) {
            None => return Err(StateError::Missing(d.key.into())),
            Some(J::Int(i)) => *i as f64,
            Some(J::Num(n)) => *n,
            Some(_) => return Err(StateError::BadField(d.key.into())),
        };
        if !d.accepts_exact(v) {
            return Err(StateError::BadField(d.key.into()));
        }
        // Normalize -0.0 so equal patches serialize to equal bytes.
        values[d.id.index()] = if v == 0.0 { 0.0 } else { v };
    }
    Ok(Patch(values))
}

fn write_number(out: &mut String, d: &crate::params::ParamDesc, v: f64) {
    if d.is_stepped() {
        out.push_str(&format!("{}", v.round() as i64));
    } else {
        // serde_json writes the shortest text that reads back to the same
        // f64 and always keeps a fraction or exponent for non-integers.
        out.push_str(&serde_json::to_string(&v).unwrap_or_else(|_| "0.0".into()));
    }
}

fn write_params(out: &mut String, patch: &Patch, indent: &str) {
    out.push_str("{\n");
    for (i, d) in DESCRIPTORS.iter().enumerate() {
        out.push_str(indent);
        out.push_str("  \"");
        out.push_str(d.key);
        out.push_str("\": ");
        write_number(out, d, patch.0[i]);
        out.push_str(if i + 1 == PARAM_COUNT { "\n" } else { ",\n" });
    }
    out.push_str(indent);
    out.push('}');
}

/// The canonical form of a patch: every value clamped, stepped and with
/// `-0.0` normalized, so that it serializes and reloads to itself.
pub fn canonical(patch: &Patch) -> Patch {
    let mut p = Patch::default();
    for id in ParamId::ALL {
        p.set(id, patch.get(id));
        if p.0[id.index()] == 0.0 {
            p.0[id.index()] = 0.0;
        }
    }
    p
}

/// Serializes a patch as a state document. Allocates; never call on the
/// audio thread.
pub fn state_to_bytes(patch: &Patch) -> Vec<u8> {
    let patch = canonical(patch);
    let mut out = String::with_capacity(640);
    out.push_str("{\n  \"kind\": \"");
    out.push_str(STATE_KIND);
    out.push_str("\",\n  \"version\": 1,\n  \"params\": ");
    write_params(&mut out, &patch, "  ");
    out.push_str("\n}\n");
    out.into_bytes()
}

/// Parses and validates a state document.
pub fn state_from_bytes(bytes: &[u8]) -> Result<Patch, StateError> {
    let members = parse(bytes)?;
    check_header(&members, STATE_KIND)?;
    check_keys(&members, &["kind", "version", "params"])?;
    patch_from(get(&members, "params"))
}

/// A named patch as stored in a `.mutationpreset` file.
#[derive(Clone, Debug, PartialEq)]
pub struct Preset {
    pub name: String,
    pub description: String,
    pub patch: Patch,
}

fn text_ok(s: &str, max_bytes: usize) -> bool {
    s.len() <= max_bytes && !s.chars().any(|c| c.is_control())
}

impl Preset {
    /// Builds a preset, checking the name and description limits.
    pub fn new(name: &str, description: &str, patch: &Patch) -> Result<Preset, StateError> {
        let name = name.trim();
        if name.is_empty() || !text_ok(name, MAX_NAME_BYTES) {
            return Err(StateError::BadField("name".into()));
        }
        if !text_ok(description, MAX_DESCRIPTION_BYTES) {
            return Err(StateError::BadField("description".into()));
        }
        Ok(Preset { name: name.to_owned(), description: description.to_owned(), patch: canonical(patch) })
    }

    /// Serializes the preset document.
    pub fn to_bytes(&self) -> Vec<u8> {
        let mut out = String::with_capacity(900);
        out.push_str("{\n  \"kind\": \"");
        out.push_str(PRESET_KIND);
        out.push_str("\",\n  \"version\": 1,\n  \"name\": ");
        out.push_str(&serde_json::to_string(&self.name).unwrap_or_else(|_| "\"\"".into()));
        out.push_str(",\n  \"description\": ");
        out.push_str(&serde_json::to_string(&self.description).unwrap_or_else(|_| "\"\"".into()));
        out.push_str(",\n  \"params\": ");
        write_params(&mut out, &canonical(&self.patch), "  ");
        out.push_str("\n}\n");
        out.into_bytes()
    }

    /// Parses and validates a preset document.
    pub fn from_bytes(bytes: &[u8]) -> Result<Preset, StateError> {
        let members = parse(bytes)?;
        check_header(&members, PRESET_KIND)?;
        check_keys(&members, &["kind", "version", "name", "description", "params"])?;
        let name = match get(&members, "name") {
            None => return Err(StateError::Missing("name".into())),
            Some(J::Str(s)) if !s.trim().is_empty() && text_ok(s, MAX_NAME_BYTES) && s.trim() == s => s.clone(),
            Some(_) => return Err(StateError::BadField("name".into())),
        };
        let description = match get(&members, "description") {
            None => String::new(),
            Some(J::Str(s)) if text_ok(s, MAX_DESCRIPTION_BYTES) => s.clone(),
            Some(_) => return Err(StateError::BadField("description".into())),
        };
        let patch = patch_from(get(&members, "params"))?;
        Ok(Preset { name, description, patch })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const GOLDEN: &str = r#"{
  "kind": "mutation-state",
  "version": 1,
  "params": {
    "warp_mode": 0,
    "warp_mix": 0.0,
    "warp_shape": 0.0,
    "pivot_hz": 1000.0,
    "replication": 0.0,
    "interval_st": 12.0,
    "diffusion": 0.0,
    "radius_bins": 4.0,
    "erosion": 0.0,
    "density": 0.5,
    "phase": 0.0,
    "evolution_hz": 0.2,
    "seed": 2026,
    "feedback": 0.0,
    "drift_bins": 0.0,
    "transient_protect": 0.35,
    "mix": 1.0,
    "wet_gain_db": 0.0,
    "bypass": 0
  }
}
"#;

    #[test]
    fn the_default_state_is_the_golden_document() {
        assert_eq!(String::from_utf8(state_to_bytes(&Patch::default())).unwrap(), GOLDEN);
        assert_eq!(state_from_bytes(GOLDEN.as_bytes()), Ok(Patch::default()));
    }

    #[test]
    fn floats_round_trip_exactly() {
        let mut p = Patch::default();
        p.set(ParamId::WarpShape, -0.1 - 0.2);
        p.set(ParamId::PivotHz, 80.0 * 100f64.powf(0.3333333333333333));
        p.set(ParamId::EvolutionHz, 0.020000000000000004);
        p.set(ParamId::DriftBins, -7.999999999999999);
        p.set(ParamId::Seed, 65535.0);
        p.set(ParamId::WarpMode, 2.0);
        p.set(ParamId::Bypass, 1.0);
        let back = state_from_bytes(&state_to_bytes(&p)).unwrap();
        for i in 0..PARAM_COUNT {
            assert_eq!(back.0[i].to_bits(), p.0[i].to_bits(), "{}", DESCRIPTORS[i].key);
        }
        // Negative zero is normalized so equal patches give equal bytes.
        let mut z = Patch::default();
        z.0[ParamId::WarpShape.index()] = -0.0;
        assert_eq!(state_to_bytes(&z), state_to_bytes(&Patch::default()));
    }

    fn with(replace: &str, by: &str) -> Vec<u8> {
        assert!(GOLDEN.contains(replace), "{replace}");
        GOLDEN.replacen(replace, by, 1).into_bytes()
    }

    #[test]
    fn strict_validation_rejects_every_kind_of_bad_document() {
        use StateError::*;
        let bad = |bytes: Vec<u8>| state_from_bytes(&bytes).unwrap_err();
        assert!(matches!(bad(b"".to_vec()), Malformed(_)));
        assert!(matches!(bad(b"[]".to_vec()), Malformed(_)));
        assert!(matches!(bad(b"null".to_vec()), Malformed(_)));
        assert!(matches!(bad(GOLDEN.as_bytes()[..GOLDEN.len() - 10].to_vec()), Malformed(_)), "truncated");
        assert!(matches!(bad(format!("{GOLDEN} x").into_bytes()), Malformed(_)), "trailing garbage");
        assert!(matches!(bad(format!("{GOLDEN}{GOLDEN}").into_bytes()), Malformed(_)), "two documents");
        assert!(matches!(bad(vec![0xff, 0xfe, 0x00]), Malformed(_)), "not UTF-8");
        assert!(matches!(bad(with("\"mix\": 1.0", "\"mix\": 1.0,\n    \"mix\": 0.5")), Malformed(_)), "duplicate key");
        assert!(matches!(bad(with("\"version\": 1,", "\"version\": 1,\n  \"version\": 1,")), Malformed(_)), "duplicate top-level key");
        assert_eq!(bad(with("mutation-state", "mutation-preset")), WrongKind);
        assert_eq!(bad(with("\"kind\": \"mutation-state\",", "")), WrongKind);
        assert_eq!(bad(with("\"kind\": \"mutation-state\"", "\"kind\": 7")), WrongKind);
        assert_eq!(bad(with("\"version\": 1", "\"version\": 2")), UnsupportedVersion);
        assert_eq!(bad(with("\"version\": 1", "\"version\": 1.0")), UnsupportedVersion);
        assert_eq!(bad(with("\"version\": 1", "\"version\": \"1\"")), UnsupportedVersion);
        assert_eq!(bad(with("\"version\": 1,", "")), UnsupportedVersion);
        assert_eq!(bad(with("\"version\": 1,", "\"version\": 1,\n  \"extra\": 0,")), Unknown("extra".into()));
        assert_eq!(bad(with("\"mix\": 1.0,", "\"mix\": 1.0,\n    \"mix2\": 1.0,")), Unknown("mix2".into()));
        assert_eq!(bad(with("    \"mix\": 1.0,\n", "")), Missing("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": \"1.0\"")), BadField("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": true")), BadField("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": null")), BadField("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": [1.0]")), BadField("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": 1.0000001")), BadField("mix".into()));
        assert_eq!(bad(with("\"mix\": 1.0", "\"mix\": -0.1")), BadField("mix".into()));
        assert_eq!(bad(with("\"seed\": 2026", "\"seed\": 2026.5")), BadField("seed".into()));
        assert_eq!(bad(with("\"seed\": 2026", "\"seed\": 65536")), BadField("seed".into()));
        assert_eq!(bad(with("\"seed\": 2026", "\"seed\": -1")), BadField("seed".into()));
        assert_eq!(bad(with("\"warp_mode\": 0", "\"warp_mode\": 3")), BadField("warp_mode".into()));
        assert_eq!(bad(with("\"bypass\": 0", "\"bypass\": 0.5")), BadField("bypass".into()));
        assert_eq!(bad(with("\"pivot_hz\": 1000.0", "\"pivot_hz\": 79.9")), BadField("pivot_hz".into()));
        assert!(matches!(bad(with("\"mix\": 1.0", "\"mix\": NaN")), Malformed(_)));
        assert!(matches!(bad(with("\"mix\": 1.0", "\"mix\": 1e999")), Malformed(_) | BadField(_)));
        assert_eq!(bad(with("\"params\": {", "\"params\": [], \"x\": {")), Unknown("x".into()));
        let no_params = "{\"kind\":\"mutation-state\",\"version\":1}";
        assert_eq!(bad(no_params.as_bytes().to_vec()), Missing("params".into()));
        let bad_params = "{\"kind\":\"mutation-state\",\"version\":1,\"params\":7}";
        assert_eq!(bad(bad_params.as_bytes().to_vec()), BadField("params".into()));
        // Oversized: rejected before parsing.
        let mut big = GOLDEN.as_bytes().to_vec();
        big.resize(MAX_STATE_BYTES + 1, b' ');
        assert_eq!(bad(big), TooLarge(MAX_STATE_BYTES + 1));
        // Exactly at the limit (padded with whitespace) is fine.
        let mut edge = GOLDEN.as_bytes().to_vec();
        edge.resize(MAX_STATE_BYTES, b' ');
        assert_eq!(state_from_bytes(&edge), Ok(Patch::default()));
        // Integral stepped values may be written as floats; integers may
        // stand for continuous values.
        assert!(state_from_bytes(&with("\"seed\": 2026", "\"seed\": 2026.0")).is_ok());
        assert!(state_from_bytes(&with("\"mix\": 1.0", "\"mix\": 1")).is_ok());
    }

    #[test]
    fn presets_round_trip_and_enforce_their_limits() {
        let patch = Patch::default().with(ParamId::Erosion, 0.75).with(ParamId::Seed, 7.0);
        let p = Preset::new("  Hollow \"Signal\" \u{00e9}  ", "Moving holes.", &patch).unwrap();
        assert_eq!(p.name, "Hollow \"Signal\" \u{00e9}");
        let bytes = p.to_bytes();
        assert_eq!(Preset::from_bytes(&bytes), Ok(p.clone()));
        // A preset is not a state and the other way round.
        assert_eq!(state_from_bytes(&bytes), Err(StateError::WrongKind));
        assert_eq!(Preset::from_bytes(&state_to_bytes(&patch)), Err(StateError::WrongKind));
        // The description is optional; everything else is required.
        let text = String::from_utf8(bytes).unwrap();
        let without = text.replacen("  \"description\": \"Moving holes.\",\n", "", 1);
        assert_eq!(Preset::from_bytes(without.as_bytes()).unwrap().description, "");
        let no_name = text.replacen("  \"name\": \"Hollow \\\"Signal\\\" \u{00e9}\",\n", "", 1);
        assert_eq!(Preset::from_bytes(no_name.as_bytes()), Err(StateError::Missing("name".into())));
        // Limits.
        assert!(Preset::new("", "", &patch).is_err());
        assert!(Preset::new("   ", "", &patch).is_err());
        assert!(Preset::new(&"n".repeat(MAX_NAME_BYTES), "", &patch).is_ok());
        assert!(Preset::new(&"n".repeat(MAX_NAME_BYTES + 1), "", &patch).is_err());
        assert!(Preset::new("x", &"d".repeat(MAX_DESCRIPTION_BYTES), &patch).is_ok());
        assert!(Preset::new("x", &"d".repeat(MAX_DESCRIPTION_BYTES + 1), &patch).is_err());
        assert!(Preset::new("a\nb", "", &patch).is_err());
        let long = text.replacen("Moving holes.", &"d".repeat(MAX_DESCRIPTION_BYTES + 1), 1);
        assert_eq!(Preset::from_bytes(long.as_bytes()), Err(StateError::BadField("description".into())));
        let extra = text.replacen("\"version\": 1,", "\"version\": 1,\n  \"script\": \"rm\",", 1);
        assert_eq!(Preset::from_bytes(extra.as_bytes()), Err(StateError::Unknown("script".into())));
        let numeric_name = text.replacen("\"name\": \"Hollow \\\"Signal\\\" \u{00e9}\"", "\"name\": 5", 1);
        assert_eq!(Preset::from_bytes(numeric_name.as_bytes()), Err(StateError::BadField("name".into())));
    }
}
