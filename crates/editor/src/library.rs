//! User preset files: listing, bounded reading and atomic writing of
//! `.mutationpreset` documents. Runs on the editor thread only.

use mut_core::state::{Preset, StateError, MAX_STATE_BYTES, PRESET_EXTENSION};
use std::fs;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

/// Most entries listed from one directory.
pub const MAX_LISTED: usize = 512;

/// Why a preset file operation failed. The current patch is never changed
/// by a failed operation.
#[derive(Debug)]
pub enum LibraryError {
    /// The target file already exists and overwriting was not confirmed.
    Exists(PathBuf),
    /// The name has no usable characters.
    BadName,
    /// No user preset directory could be determined.
    NoDirectory,
    Io(std::io::Error),
    /// The file is not a valid Mutation preset.
    Invalid(StateError),
}

impl std::fmt::Display for LibraryError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            LibraryError::Exists(p) => write!(f, "{} already exists", p.display()),
            LibraryError::BadName => write!(f, "give the preset a name"),
            LibraryError::NoDirectory => write!(f, "no preset folder is available"),
            LibraryError::Io(e) => write!(f, "file error: {e}"),
            LibraryError::Invalid(e) => write!(f, "not loaded: {e}"),
        }
    }
}

impl std::error::Error for LibraryError {}

/// Per-user preset folder: `%APPDATA%\Mutation\Presets` on Windows,
/// `$XDG_DATA_HOME/mutation/presets` (default
/// `~/.local/share/mutation/presets`) elsewhere.
pub fn user_preset_dir() -> Option<PathBuf> {
    if cfg!(windows) {
        std::env::var_os("APPDATA").map(|p| PathBuf::from(p).join("Mutation").join("Presets"))
    } else if let Some(x) = std::env::var_os("XDG_DATA_HOME").filter(|v| !v.is_empty()) {
        Some(PathBuf::from(x).join("mutation").join("presets"))
    } else {
        std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".local/share/mutation/presets"))
    }
}

/// Turns a preset name into a safe file stem (letters, digits, space, `-`,
/// `_`; at most 64 characters).
pub fn file_stem(name: &str) -> Option<String> {
    let cleaned: String =
        name.trim().chars().map(|c| if c.is_alphanumeric() || c == ' ' || c == '-' || c == '_' { c } else { '_' }).take(64).collect();
    let cleaned = cleaned.trim().to_string();
    if cleaned.is_empty() || cleaned.chars().all(|c| c == '_') {
        return None;
    }
    // Windows reserves these names for devices, with any extension; a preset
    // called "NUL" must become a file on every system the folder may travel to.
    const RESERVED: [&str; 22] = [
        "CON", "PRN", "AUX", "NUL", "COM1", "COM2", "COM3", "COM4", "COM5", "COM6", "COM7", "COM8", "COM9", "LPT1", "LPT2", "LPT3", "LPT4",
        "LPT5", "LPT6", "LPT7", "LPT8", "LPT9",
    ];
    if RESERVED.iter().any(|r| r.eq_ignore_ascii_case(&cleaned)) {
        return Some(format!("{cleaned}_"));
    }
    Some(cleaned)
}

/// Lists preset files in `dir` (name, path), sorted by name.
pub fn list(dir: &Path) -> Vec<(String, PathBuf)> {
    let mut out = Vec::new();
    let Ok(entries) = fs::read_dir(dir) else { return out };
    for entry in entries.flatten().take(MAX_LISTED * 4) {
        let path = entry.path();
        let is_preset = path.extension().and_then(|e| e.to_str()).map(|e| e.eq_ignore_ascii_case(PRESET_EXTENSION));
        if is_preset == Some(true) && path.is_file() {
            if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                out.push((stem.to_string(), path));
            }
        }
        if out.len() >= MAX_LISTED {
            break;
        }
    }
    out.sort_by_key(|a| a.0.to_lowercase());
    out
}

/// Reads and validates a preset file. Reads at most one byte more than the
/// size limit, so a huge or endless file cannot exhaust memory.
pub fn load(path: &Path) -> Result<Preset, LibraryError> {
    let file = fs::File::open(path).map_err(LibraryError::Io)?;
    let mut bytes = Vec::new();
    file.take(MAX_STATE_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(LibraryError::Io)?;
    Preset::from_bytes(&bytes).map_err(LibraryError::Invalid)
}

/// Writes `preset` to `<dir>/<name>.mutationpreset`. The document is
/// written to a temporary file in the same folder and renamed into place, so
/// a crash never leaves a half-written preset. An existing file is replaced
/// only when `overwrite` is set.
pub fn save(dir: &Path, preset: &Preset, overwrite: bool) -> Result<PathBuf, LibraryError> {
    let stem = file_stem(&preset.name).ok_or(LibraryError::BadName)?;
    fs::create_dir_all(dir).map_err(LibraryError::Io)?;
    let target = dir.join(format!("{stem}.{PRESET_EXTENSION}"));
    if target.exists() && !overwrite {
        return Err(LibraryError::Exists(target));
    }
    let tmp = dir.join(format!(".{stem}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut f = fs::OpenOptions::new().write(true).create(true).truncate(true).open(&tmp)?;
        f.write_all(&preset.to_bytes())?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, &target)
    })();
    match result {
        Ok(()) => Ok(target),
        Err(e) => {
            let _ = fs::remove_file(&tmp);
            Err(LibraryError::Io(e))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use mut_core::params::{ParamId, Patch};
    use mut_core::state::state_to_bytes;

    fn temp_dir(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mut-library-{tag}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&d);
        d
    }

    fn preset(name: &str) -> Preset {
        Preset { name: name.into(), description: String::new(), patch: Patch::default() }
    }

    #[test]
    fn save_list_load_roundtrip_without_leftovers() {
        let dir = temp_dir("roundtrip");
        let p = preset("My Patch 1");
        let path = save(&dir, &p, false).unwrap();
        assert_eq!(path.file_name().unwrap().to_str().unwrap(), "My Patch 1.mutationpreset");
        assert_eq!(load(&path).unwrap(), p);
        let listed = list(&dir);
        assert_eq!(listed.len(), 1);
        assert_eq!(listed[0].0, "My Patch 1");
        // No temporary files remain.
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn never_overwrites_without_confirmation() {
        let dir = temp_dir("overwrite");
        let mut p = preset("Same");
        save(&dir, &p, false).unwrap();
        p.patch.set(ParamId::Mix, 0.25);
        assert!(matches!(save(&dir, &p, false), Err(LibraryError::Exists(_))));
        assert_eq!(load(&dir.join("Same.mutationpreset")).unwrap().patch.get(ParamId::Mix), 1.0, "the existing file is untouched");
        save(&dir, &p, true).unwrap();
        assert_eq!(load(&dir.join("Same.mutationpreset")).unwrap().patch.get(ParamId::Mix), 0.25);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn names_are_sanitized_and_empty_names_refused() {
        assert_eq!(file_stem("  a/b\\c:d  ").as_deref(), Some("a_b_c_d"));
        assert_eq!(file_stem("../../etc/passwd").as_deref(), Some("______etc_passwd"));
        assert_eq!(file_stem("   "), None);
        assert_eq!(file_stem("///"), None);
        assert_eq!(file_stem("NUL").as_deref(), Some("NUL_"));
        assert_eq!(file_stem("com1").as_deref(), Some("com1_"));
        assert_eq!(file_stem("Console").as_deref(), Some("Console"));
        assert_eq!(file_stem(&"x".repeat(200)).unwrap().len(), 64);
        let dir = temp_dir("names");
        assert!(matches!(save(&dir, &preset(" "), false), Err(LibraryError::BadName)));
        let path = save(&dir, &preset("../escape"), false).unwrap();
        assert_eq!(path.parent().unwrap(), dir);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn invalid_and_oversized_files_are_refused() {
        let dir = temp_dir("invalid");
        fs::create_dir_all(&dir).unwrap();
        let bad = dir.join("bad.mutationpreset");
        fs::write(&bad, b"not json").unwrap();
        assert!(matches!(load(&bad), Err(LibraryError::Invalid(_))));
        let state_not_preset = dir.join("state.mutationpreset");
        fs::write(&state_not_preset, state_to_bytes(&Patch::default())).unwrap();
        assert!(matches!(load(&state_not_preset), Err(LibraryError::Invalid(StateError::WrongKind))));
        let huge = dir.join("huge.mutationpreset");
        fs::write(&huge, vec![b' '; MAX_STATE_BYTES * 2]).unwrap();
        assert!(matches!(load(&huge), Err(LibraryError::Invalid(StateError::TooLarge(_)))));
        assert!(matches!(load(&dir.join("missing.mutationpreset")), Err(LibraryError::Io(_))));
        // Other file types are not listed.
        fs::write(dir.join("notes.txt"), b"x").unwrap();
        assert_eq!(list(&dir).len(), 3);
        fs::remove_dir_all(&dir).unwrap();
    }
}
