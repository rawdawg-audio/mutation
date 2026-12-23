//! Packaging: release build, standard bundle layout, notices, checksums,
//! verification of a package, and a user-level install. Nothing here needs
//! elevated rights and nothing is installed unless `install` is run.

use crate::{root, Args, Res};
use sha2::{Digest, Sha256};
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const CLAP_NAME: &str = "Mutation.clap";
pub const VST3_NAME: &str = "Mutation.vst3";

pub struct Platform {
    /// Name used in the package directory.
    pub os: &'static str,
    /// VST3 architecture folder.
    pub vst3_arch: &'static str,
    /// File name Cargo gives a `cdylib` called `name`.
    lib: fn(&str) -> String,
    /// File name of the binary inside the VST3 bundle.
    pub vst3_binary: &'static str,
}

pub fn platform(target: Option<&str>) -> Res<Platform> {
    let windows = match target {
        Some(t) => t.contains("windows"),
        None => cfg!(windows),
    };
    let linux = match target {
        Some(t) => t.contains("linux"),
        None => cfg!(target_os = "linux"),
    };
    if let Some(t) = target {
        if !t.starts_with("x86_64-") {
            return Err(format!("only x86_64 packages are defined (target `{t}`)").into());
        }
    }
    if windows {
        Ok(Platform { os: "windows", vst3_arch: "x86_64-win", lib: |n| format!("{n}.dll"), vst3_binary: "Mutation.vst3" })
    } else if linux {
        Ok(Platform { os: "linux", vst3_arch: "x86_64-linux", lib: |n| format!("lib{n}.so"), vst3_binary: "Mutation.so" })
    } else {
        Err("only Windows x64 and Linux x86_64 packages are defined".into())
    }
}

/// Name of the package directory and archive for `version` on `os`.
pub fn package_name(version: &str, os: &str) -> String {
    format!("mutation-{version}-{os}-x86_64")
}

/// The payload of a package, as paths relative to its root (`/` separators),
/// without `SHA256SUMS`.
pub fn payload(plat: &Platform) -> Vec<String> {
    vec![
        "INSTALL.txt".to_owned(),
        "LICENSE".to_owned(),
        CLAP_NAME.to_owned(),
        format!("{VST3_NAME}/Contents/{}/{}", plat.vst3_arch, plat.vst3_binary),
        "THIRD-PARTY-NOTICES.md".to_owned(),
    ]
}

fn sha256(path: &Path) -> Res<String> {
    let bytes = std::fs::read(path)?;
    Ok(Sha256::digest(&bytes).iter().map(|b| format!("{b:02x}")).collect())
}

fn files_under(dir: &Path, out: &mut Vec<PathBuf>) -> Res<()> {
    let mut entries: Vec<_> = std::fs::read_dir(dir)?.collect::<Result<_, _>>()?;
    entries.sort_by_key(|e| e.path());
    for e in entries {
        let p = e.path();
        if p.is_dir() {
            files_under(&p, out)?;
        } else {
            out.push(p);
        }
    }
    Ok(())
}

const INSTALL: &str = r#"Mutation - installation (no administrator rights needed)

Mutation is an audio effect plugin (CLAP and VST3). It needs a host: insert it
on a track or bus that carries audio. It reports a fixed latency of 2048
samples, which hosts compensate automatically.

Linux (Ubuntu), per user:
  CLAP:  copy "Mutation.clap"             to  ~/.clap/
  VST3:  copy the folder "Mutation.vst3"  to  ~/.vst3/

Windows x64, per user:
  CLAP:  copy "Mutation.clap"             to  %LOCALAPPDATA%\Programs\Common\CLAP\
  VST3:  copy the folder "Mutation.vst3"  to  %LOCALAPPDATA%\Programs\Common\VST3\

Then rescan plugins in your host and add Mutation as an effect.
Hosts may also look in other folders you configured.

System-wide folders (/usr/lib/clap, /usr/lib/vst3, %COMMONPROGRAMFILES%\CLAP,
%COMMONPROGRAMFILES%\VST3) also work but need administrator rights; this
package never writes there by itself.

To remove the plugin, delete the files you copied. User presets live in
~/.local/share/mutation/presets (Linux) or %APPDATA%\Mutation\Presets (Windows).

This is an UNSIGNED build: the files are not code-signed. Verify the download
with SHA256SUMS before copying anything:
  Linux:    sha256sum -c SHA256SUMS      (run inside this folder)
  Windows:  Get-FileHash -Algorithm SHA256 Mutation.clap   (compare with SHA256SUMS)
Licence: GNU AGPL v3 or later, see LICENSE and THIRD-PARTY-NOTICES.md.
"#;

pub fn package(args: &Args) -> Res<()> {
    args.check(&["--target", "--out"], &[])?;
    let target = args.get("--target");
    let plat = platform(target)?;
    let root = root();
    // Always built here (cargo does nothing if they are current): a package
    // is named after the workspace version, so it must not be assembled
    // from binaries of an earlier one that happen to lie in `target`.
    let mut cmd = Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()));
    cmd.current_dir(&root).args(["build", "--release", "--locked", "-p", "mutation-clap", "-p", "mutation-vst3"]);
    if let Some(t) = target {
        cmd.args(["--target", t]);
    }
    if !cmd.status()?.success() {
        return Err("release build failed".into());
    }
    // Where cargo put the libraries: `CARGO_TARGET_DIR` if it is set (a
    // relative one is relative to the workspace root, where cargo was run),
    // else `target` in the workspace.
    let mut built = match std::env::var_os("CARGO_TARGET_DIR") {
        Some(dir) if !dir.is_empty() => root.join(dir),
        _ => root.join("target"),
    };
    if let Some(t) = target {
        built = built.join(t);
    }
    let built = built.join("release");
    // The workspace version: the version the plugins report.
    let version = env!("CARGO_PKG_VERSION");
    let name = package_name(version, plat.os);
    let out_root = match args.get("--out") {
        Some(o) => PathBuf::from(o),
        None => root.join("dist"),
    };
    let out = out_root.join(&name);
    if out.exists() {
        std::fs::remove_dir_all(&out)?;
    }
    let vst3_dir = out.join(VST3_NAME).join("Contents").join(plat.vst3_arch);
    std::fs::create_dir_all(&vst3_dir)?;
    let clap_src = built.join((plat.lib)("mutation_clap"));
    let vst3_src = built.join((plat.lib)("mutation_vst3"));
    for p in [&clap_src, &vst3_src] {
        if !p.is_file() {
            return Err(format!("missing build output {}", p.display()).into());
        }
    }
    std::fs::copy(&clap_src, out.join(CLAP_NAME))?;
    std::fs::copy(&vst3_src, vst3_dir.join(plat.vst3_binary))?;
    std::fs::copy(root.join("LICENSE"), out.join("LICENSE"))?;
    let notices = root.join("THIRD-PARTY-NOTICES.md");
    if !notices.is_file() {
        return Err(
            "THIRD-PARTY-NOTICES.md is missing (generate it with `cargo about generate about.hbs -o THIRD-PARTY-NOTICES.md`)".into()
        );
    }
    std::fs::copy(&notices, out.join("THIRD-PARTY-NOTICES.md"))?;
    std::fs::write(out.join("INSTALL.txt"), INSTALL)?;

    let mut files = Vec::new();
    files_under(&out, &mut files)?;
    let mut sums = String::new();
    for f in &files {
        let rel = f.strip_prefix(&out)?.to_string_lossy().replace('\\', "/");
        writeln!(sums, "{}  {rel}", sha256(f)?)?;
    }
    std::fs::write(out.join("SHA256SUMS"), &sums)?;
    // What was just written is exactly a valid package, or this fails.
    verify(&out, &plat)?;
    println!("packaged {}", out.display());
    print!("{sums}");
    Ok(())
}

/// Checks a package directory: `SHA256SUMS` lists exactly the payload,
/// every listed file exists with that hash, and nothing else is in the
/// directory. Any deviation is an error.
pub fn verify(dir: &Path, plat: &Platform) -> Res<()> {
    let sums_path = dir.join("SHA256SUMS");
    let sums = std::fs::read_to_string(&sums_path).map_err(|e| format!("{}: {e}", sums_path.display()))?;
    let mut listed: Vec<(String, String)> = Vec::new();
    for line in sums.lines() {
        let (hash, rel) = line.split_once("  ").ok_or_else(|| format!("SHA256SUMS: malformed line `{line}`"))?;
        if hash.len() != 64
            || !hash.chars().all(|c| c.is_ascii_hexdigit())
            || rel.contains("..")
            || rel.starts_with('/')
            || rel.contains('\\')
        {
            return Err(format!("SHA256SUMS: malformed line `{line}`").into());
        }
        listed.push((rel.to_owned(), hash.to_owned()));
    }
    let mut names: Vec<String> = listed.iter().map(|l| l.0.clone()).collect();
    names.sort();
    let mut expected = payload(plat);
    expected.sort();
    if names != expected {
        return Err(format!("SHA256SUMS lists {names:?}; a {} package holds exactly {expected:?}", plat.os).into());
    }
    for (rel, hash) in listed.iter() {
        let path = dir.join(rel);
        if !path.is_file() {
            return Err(format!("{rel} is missing from the package").into());
        }
        let actual = sha256(&path)?;
        if &actual != hash {
            return Err(format!("{rel}: checksum mismatch (SHA256SUMS {hash}, file {actual})").into());
        }
    }
    let mut on_disk = Vec::new();
    files_under(dir, &mut on_disk)?;
    for f in on_disk {
        let rel = f.strip_prefix(dir)?.to_string_lossy().replace('\\', "/");
        if rel != "SHA256SUMS" && !expected.contains(&rel) {
            return Err(format!("unexpected file in the package: {rel}").into());
        }
    }
    Ok(())
}

fn copy_tree(from: &Path, to: &Path) -> Res<()> {
    if from.is_dir() {
        std::fs::create_dir_all(to)?;
        for e in std::fs::read_dir(from)? {
            let e = e?;
            copy_tree(&e.path(), &to.join(e.file_name()))?;
        }
    } else {
        if let Some(d) = to.parent() {
            std::fs::create_dir_all(d)?;
        }
        std::fs::copy(from, to)?;
    }
    Ok(())
}

/// Copies a verified package into per-user plugin folders (or the folders
/// given). Refuses to replace an installed plugin unless `--force` is given.
pub fn install(args: &Args) -> Res<()> {
    args.check(&["--from", "--clap-dir", "--vst3-dir"], &["--force"])?;
    let from = PathBuf::from(args.get("--from").ok_or("--from <package directory> is required")?);
    let plat = platform(None)?;
    // Never install something that is not a complete, intact package.
    verify(&from, &plat)?;
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let local = std::env::var_os("LOCALAPPDATA").map(PathBuf::from);
    let default_dir = |unix: &str, win: &str| -> Option<PathBuf> {
        if cfg!(windows) {
            local.as_ref().map(|l| l.join("Programs").join("Common").join(win))
        } else {
            home.as_ref().map(|h| h.join(unix))
        }
    };
    let clap_dir = args.get("--clap-dir").map(PathBuf::from).or_else(|| default_dir(".clap", "CLAP")).ok_or("no CLAP folder")?;
    let vst3_dir = args.get("--vst3-dir").map(PathBuf::from).or_else(|| default_dir(".vst3", "VST3")).ok_or("no VST3 folder")?;
    let (clap_to, vst3_to) = (clap_dir.join(CLAP_NAME), vst3_dir.join(VST3_NAME));
    let force = args.flag("--force");
    // "Exists" includes a symbolic link whose target is gone (a developer's
    // link into `target/`): writing through it would create a file outside
    // the folder that was asked for.
    for existing in [&clap_to, &vst3_to] {
        if present(existing) && !force {
            return Err(format!("{} already exists; nothing was installed (pass --force to replace it)", existing.display()).into());
        }
    }
    for existing in [&clap_to, &vst3_to] {
        remove_existing(existing)?;
    }
    copy_tree(&from.join(CLAP_NAME), &clap_to)?;
    copy_tree(&from.join(VST3_NAME), &vst3_to)?;
    println!("installed CLAP to {}", clap_to.display());
    println!("installed VST3 to {}", vst3_to.display());
    Ok(())
}

/// `true` if something has this name, including a symbolic link that
/// points nowhere.
fn present(path: &Path) -> bool {
    path.symlink_metadata().is_ok()
}

/// Removes the file, the folder or the link itself (never what a link points to).
fn remove_existing(path: &Path) -> Res<()> {
    let removed = match path.symlink_metadata() {
        // A link is a file on Unix; on Windows a link to a folder is removed
        // like an (empty) folder. Neither follows the link.
        Ok(meta) if meta.file_type().is_symlink() => std::fs::remove_file(path).or_else(|_| std::fs::remove_dir(path)),
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(_) => return Ok(()),
    };
    removed.map_err(|e| format!("could not remove {}: {e}", path.display()).into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp(tag: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mut-package-{tag}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&d);
        d
    }

    /// A package with the right layout and stand-in file contents.
    fn fake_package(dir: &Path, plat: &Platform) {
        let mut sums = String::new();
        let mut names = payload(plat);
        names.sort();
        for rel in names {
            let path = dir.join(&rel);
            std::fs::create_dir_all(path.parent().unwrap()).unwrap();
            std::fs::write(&path, format!("contents of {rel}")).unwrap();
            writeln!(sums, "{}  {rel}", sha256(&path).unwrap()).unwrap();
        }
        std::fs::write(dir.join("SHA256SUMS"), sums).unwrap();
    }

    #[test]
    fn names_and_layouts_are_the_documented_ones() {
        assert_eq!(package_name("0.1.0", "linux"), "mutation-0.1.0-linux-x86_64");
        assert_eq!(package_name("1.2.3-rc.1", "windows"), "mutation-1.2.3-rc.1-windows-x86_64");
        let linux = platform(Some("x86_64-unknown-linux-gnu")).unwrap();
        assert_eq!(payload(&linux)[3], "Mutation.vst3/Contents/x86_64-linux/Mutation.so");
        let win = platform(Some("x86_64-pc-windows-msvc")).unwrap();
        assert_eq!(payload(&win)[3], "Mutation.vst3/Contents/x86_64-win/Mutation.vst3");
        assert_eq!(platform(Some("x86_64-pc-windows-gnu")).unwrap().os, "windows");
        assert!(platform(Some("aarch64-apple-darwin")).is_err());
        assert!(platform(Some("aarch64-unknown-linux-gnu")).is_err(), "x86_64 only");
        assert!(
            INSTALL.contains("~/.clap/")
                && INSTALL.contains("%LOCALAPPDATA%\\Programs\\Common\\VST3\\")
                && INSTALL.contains("not code-signed")
                && INSTALL.contains("UNSIGNED")
                && INSTALL.contains("an audio effect")
                && INSTALL.contains("sha256sum -c SHA256SUMS")
        );
    }

    #[test]
    fn verification_fails_closed_on_any_deviation() {
        let plat = platform(Some("x86_64-unknown-linux-gnu")).unwrap();
        let dir = temp("verify");
        fake_package(&dir, &plat);
        verify(&dir, &plat).expect("an intact package verifies");
        // The wrong platform's layout does not verify.
        assert!(verify(&dir, &platform(Some("x86_64-pc-windows-msvc")).unwrap()).is_err());

        // Corrupted payload.
        std::fs::write(dir.join(CLAP_NAME), "tampered").unwrap();
        assert!(verify(&dir, &plat).unwrap_err().to_string().contains("checksum mismatch"));
        fake_package(&dir, &plat);
        // Missing payload file.
        std::fs::remove_file(dir.join("LICENSE")).unwrap();
        assert!(verify(&dir, &plat).unwrap_err().to_string().contains("missing"));
        fake_package(&dir, &plat);
        // An extra file (a debug symbol file, a test DLL) is not allowed.
        std::fs::write(dir.join("opengl32.dll"), "x").unwrap();
        assert!(verify(&dir, &plat).unwrap_err().to_string().contains("unexpected file"));
        std::fs::remove_file(dir.join("opengl32.dll")).unwrap();
        // A checksum list that omits a file, lists an extra one, or is malformed.
        let sums = std::fs::read_to_string(dir.join("SHA256SUMS")).unwrap();
        let without: String = sums.lines().filter(|l| !l.ends_with("LICENSE")).map(|l| format!("{l}\n")).collect();
        std::fs::write(dir.join("SHA256SUMS"), without).unwrap();
        assert!(verify(&dir, &plat).is_err());
        std::fs::write(dir.join("SHA256SUMS"), format!("{sums}{}  ../escape\n", "0".repeat(64))).unwrap();
        assert!(verify(&dir, &plat).is_err());
        std::fs::write(dir.join("SHA256SUMS"), "not a checksum file\n").unwrap();
        assert!(verify(&dir, &plat).is_err());
        std::fs::remove_file(dir.join("SHA256SUMS")).unwrap();
        assert!(verify(&dir, &plat).is_err(), "no checksum file at all");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn install_goes_only_where_told_verifies_first_and_never_overwrites_silently() {
        let plat = platform(None).unwrap();
        let (pkg, dest) = (temp("install-src"), temp("install-dst"));
        fake_package(&pkg, &plat);
        let run = |extra: &[&str]| {
            let mut argv = vec![
                "--from".to_owned(),
                pkg.to_string_lossy().into_owned(),
                "--clap-dir".to_owned(),
                dest.join("clap").to_string_lossy().into_owned(),
                "--vst3-dir".to_owned(),
                dest.join("vst3").to_string_lossy().into_owned(),
            ];
            argv.extend(extra.iter().map(|s| s.to_string()));
            install(&Args(argv))
        };
        run(&[]).expect("first install into empty folders");
        assert!(dest.join("clap").join(CLAP_NAME).is_file());
        assert!(dest.join("vst3").join(VST3_NAME).join("Contents").join(plat.vst3_arch).join(plat.vst3_binary).is_file());
        // A second install refuses, and leaves what is there untouched.
        std::fs::write(dest.join("clap").join(CLAP_NAME), "the user's existing plugin").unwrap();
        let err = run(&[]).unwrap_err().to_string();
        assert!(err.contains("already exists"), "{err}");
        assert_eq!(std::fs::read_to_string(dest.join("clap").join(CLAP_NAME)).unwrap(), "the user's existing plugin");
        // With the explicit opt-in it replaces.
        run(&["--force"]).expect("forced install");
        assert_eq!(std::fs::read_to_string(dest.join("clap").join(CLAP_NAME)).unwrap(), format!("contents of {CLAP_NAME}"));
        // A tampered package is never installed, forced or not.
        std::fs::write(pkg.join(CLAP_NAME), "tampered").unwrap();
        assert!(run(&["--force"]).unwrap_err().to_string().contains("checksum mismatch"));
        assert_eq!(std::fs::read_to_string(dest.join("clap").join(CLAP_NAME)).unwrap(), format!("contents of {CLAP_NAME}"));
        assert!(install(&Args(vec![])).is_err(), "--from is required");
        std::fs::remove_dir_all(&pkg).unwrap();
        std::fs::remove_dir_all(&dest).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn install_never_writes_through_a_link_that_points_nowhere() {
        let plat = platform(None).unwrap();
        let (pkg, dest, elsewhere) = (temp("link-src"), temp("link-dst"), temp("link-elsewhere"));
        fake_package(&pkg, &plat);
        for d in [dest.join("clap"), dest.join("vst3"), elsewhere.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        // A developer's link to a build product that has since been deleted.
        let target = elsewhere.join("libmutation_clap.so");
        std::os::unix::fs::symlink(&target, dest.join("clap").join(CLAP_NAME)).unwrap();
        let run = |extra: &[&str]| {
            let mut argv: Vec<String> =
                ["--from", &pkg.to_string_lossy(), "--clap-dir", &dest.join("clap").to_string_lossy(), "--vst3-dir"]
                    .iter()
                    .map(|s| s.to_string())
                    .collect();
            argv.push(dest.join("vst3").to_string_lossy().into_owned());
            argv.extend(extra.iter().map(|s| s.to_string()));
            install(&Args(argv))
        };
        let err = run(&[]).unwrap_err().to_string();
        assert!(err.contains("already exists"), "{err}");
        assert!(!target.exists(), "nothing may be written outside the folders that were given");
        assert!(!dest.join("vst3").join(VST3_NAME).exists(), "and nothing is installed partly");
        // With the opt-in the link itself is replaced by the plugin.
        run(&["--force"]).expect("forced install over the link");
        assert!(!target.exists());
        let installed = dest.join("clap").join(CLAP_NAME);
        assert!(installed.symlink_metadata().unwrap().is_file(), "a real file, not a link");
        assert_eq!(std::fs::read_to_string(&installed).unwrap(), format!("contents of {CLAP_NAME}"));
        for d in [pkg, dest, elsewhere] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }

    #[cfg(windows)]
    #[test]
    fn install_replaces_a_link_to_a_folder_without_touching_the_folder() {
        let plat = platform(None).unwrap();
        let (pkg, dest, elsewhere) = (temp("winlink-src"), temp("winlink-dst"), temp("winlink-elsewhere"));
        fake_package(&pkg, &plat);
        for d in [dest.join("clap"), dest.join("vst3"), elsewhere.clone()] {
            std::fs::create_dir_all(d).unwrap();
        }
        std::fs::write(elsewhere.join("keep.txt"), "the developer's build").unwrap();
        let link = dest.join("vst3").join(VST3_NAME);
        // A symbolic link needs Developer Mode or an elevated account; a
        // junction (the other kind of link to a folder) needs neither.
        let linked = std::os::windows::fs::symlink_dir(&elsewhere, &link).is_ok()
            || std::process::Command::new("cmd")
                .args(["/C", "mklink", "/J"])
                .arg(&link)
                .arg(&elsewhere)
                .output()
                .is_ok_and(|o| o.status.success());
        if !linked || !link.symlink_metadata().is_ok_and(|m| m.file_type().is_symlink()) {
            println!("NOT RUN: this account may create neither a symbolic link nor a junction to a folder");
            for d in [pkg, dest, elsewhere] {
                std::fs::remove_dir_all(d).unwrap();
            }
            return;
        }
        let argv = vec![
            "--from".to_owned(),
            pkg.to_string_lossy().into_owned(),
            "--clap-dir".to_owned(),
            dest.join("clap").to_string_lossy().into_owned(),
            "--vst3-dir".to_owned(),
            dest.join("vst3").to_string_lossy().into_owned(),
            "--force".to_owned(),
        ];
        install(&Args(argv)).expect("forced install over a link to a folder");
        assert!(!link.symlink_metadata().unwrap().file_type().is_symlink(), "the link was replaced by the bundle");
        assert!(link.join("Contents").is_dir());
        assert_eq!(
            std::fs::read_to_string(elsewhere.join("keep.txt")).unwrap(),
            "the developer's build",
            "the folder it pointed to is untouched"
        );
        for d in [pkg, dest, elsewhere] {
            std::fs::remove_dir_all(d).unwrap();
        }
    }
}
