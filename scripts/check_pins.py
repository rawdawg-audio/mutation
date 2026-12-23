#!/usr/bin/env python3
"""Checks the pinning policy: crates.io only, every requirement an exact pin, a pinned toolchain,
every GitHub Action pinned to a commit.

    python3 scripts/check_pins.py                      # runs `cargo metadata` itself
    cargo metadata --format-version 1 --locked | python3 scripts/check_pins.py --metadata -

Four checks, all of which must hold:

1. **Dependencies.** Reads what cargo itself resolved, not the text of the manifests, so the form a
   requirement is written in (`"=1.2.3"`, `{ version = "=1.2.3", features = [...] }`, a
   `[target.…]` table, a workspace dependency) makes no difference. For every package of this
   workspace, every dependency must be either another package of the workspace (a path) or a
   crates.io crate whose requirement is one exact version (`=x.y.z`). Every package of the
   resolved graph must come from crates.io or from this workspace: no Git dependency anywhere.
2. **Lockfile.** `Cargo.lock` exists and names no source other than crates.io.
3. **Toolchain.** `rust-toolchain.toml` names one exact release (`channel = "x.y.z"`), not a
   moving channel.
4. **Workflows.** Every `uses:` in `.github/workflows/*.yml` names an action by a full commit
   SHA, every `cargo install` there is `--locked` with an exact `name@x.y.z`, and no step may
   fail without failing its job.

Exit 0 if so, 1 with the list otherwise, 2 for input that is not `cargo metadata` output.
"""
import json
import re
import subprocess
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
CRATES_IO = "registry+https://github.com/rust-lang/crates.io-index"
EXACT = re.compile(r"^=\d+\.\d+\.\d+(-[0-9A-Za-z.-]+)?$")
ACTION = re.compile(r"^[\w.-]+/[\w.-]+(/[\w./-]+)?@[0-9a-f]{40}$")


def check(metadata):
    """Returns the list of dependency violations (empty when the policy holds)."""
    packages = metadata["packages"]
    members = set(metadata["workspace_members"])
    problems = []
    seen_members = 0
    for package in packages:
        source = package.get("source")
        if package["id"] not in members:
            if source != CRATES_IO:
                problems.append(f"{package['name']} {package['version']} comes from {source or 'a local path outside the workspace'}, not crates.io")
            continue
        seen_members += 1
        if source is not None:
            problems.append(f"workspace member {package['name']} has a source ({source})")
        for dep in package["dependencies"]:
            where = f"{package['name']} -> {dep['name']}"
            if dep.get("path"):
                if dep.get("source") is not None:
                    problems.append(f"{where}: a path dependency with a source")
                continue
            if dep.get("source") != CRATES_IO:
                problems.append(f"{where}: source {dep.get('source')!r} is not crates.io")
            if not EXACT.match(dep.get("req", "")):
                problems.append(f"{where}: requirement {dep.get('req')!r} is not an exact pin (=x.y.z)")
    if seen_members == 0 or seen_members != len(members):
        problems.append("the metadata does not describe the workspace members")
    return problems


def check_lock(text):
    """Returns the violations of a Cargo.lock: any source that is not crates.io."""
    problems = []
    sources = re.findall(r'^source = "(.*)"$', text, re.M)
    if not re.search(r"^\[\[package\]\]$", text, re.M):
        problems.append("Cargo.lock holds no package")
    for source in sorted(set(sources)):
        if source != CRATES_IO:
            problems.append(f"Cargo.lock names the source {source!r}, which is not crates.io")
    return problems


def check_toolchain(text):
    """Returns the violations of a rust-toolchain.toml: the channel must be one exact release."""
    channels = re.findall(r'^\s*channel\s*=\s*"([^"]*)"\s*(?:#.*)?$', text, re.M)
    if len(channels) != 1:
        return [f"rust-toolchain.toml names {len(channels)} channels, expected exactly one"]
    if not re.fullmatch(r"\d+\.\d+\.\d+", channels[0]):
        return [f"rust-toolchain.toml pins the channel {channels[0]!r}, which is not one exact release (x.y.z)"]
    return []


def check_workflow(name, text):
    """Returns the violations of one workflow file."""
    problems = []
    uses = re.findall(r"^\s*(?:-\s*)?uses:\s*(\S+)", text, re.M)
    if not uses:
        problems.append(f"{name}: no action is used: this is not a workflow this check understands")
    for action in uses:
        if not ACTION.match(action):
            problems.append(f"{name}: `{action}` is not pinned to a full commit SHA")
    for line in text.splitlines():
        command = line.strip()
        if command.startswith("#"):
            continue
        if re.search(r"(^|\s)cargo install\b", command):
            if "--locked" not in command.split() or not re.search(r"\s[\w-]+@\d+\.\d+\.\d+(\s|$)", command):
                problems.append(f"{name}: `{command}` does not install one exact version with its own lockfile (--locked name@x.y.z)")
        if re.match(r"continue-on-error\s*:", command):
            problems.append(f"{name}: a step may fail without failing its job (`{command}`)")
    return problems


def check_repository(root):
    """The checks that read files of the repository. Returns the list of violations."""
    problems = []
    lock = root / "Cargo.lock"
    if lock.is_file():
        problems += check_lock(lock.read_text(encoding="utf-8"))
    else:
        problems.append("Cargo.lock is missing: the dependency graph is not pinned")
    toolchain = root / "rust-toolchain.toml"
    if toolchain.is_file():
        problems += check_toolchain(toolchain.read_text(encoding="utf-8"))
    else:
        problems.append("rust-toolchain.toml is missing: the toolchain is not pinned")
    workflows = sorted((root / ".github" / "workflows").glob("*.yml")) + sorted((root / ".github" / "workflows").glob("*.yaml"))
    if not workflows:
        problems.append("no workflow in .github/workflows")
    for path in workflows:
        problems += check_workflow(path.name, path.read_text(encoding="utf-8"))
    return problems, len(workflows)


def main(argv):
    source = None
    if len(argv) == 3 and argv[1] == "--metadata":
        source = argv[2]
    elif len(argv) != 1:
        print("usage: check_pins.py [--metadata <file or ->]", file=sys.stderr)
        return 2
    try:
        if source == "-":
            metadata = json.load(sys.stdin.buffer)  # bytes: JSON is UTF-8 whatever the locale says
        elif source:
            with open(source, "rb") as f:
                metadata = json.load(f)
        else:
            resolved = subprocess.run(["cargo", "metadata", "--format-version", "1", "--locked"], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace", check=False)
            if resolved.returncode != 0:
                print(f"::error::`cargo metadata --locked` failed:\n{resolved.stderr}")
                return 1
            metadata = json.loads(resolved.stdout)
        problems = check(metadata)
    except (ValueError, KeyError, TypeError, OSError) as error:
        print(f"check_pins: not `cargo metadata --format-version 1` output: {error!r}", file=sys.stderr)
        return 2
    repository, workflows = check_repository(ROOT)
    problems += repository
    for problem in problems:
        print(f"::error::{problem}")
    if problems:
        return 1
    members = set(metadata["workspace_members"])
    count = sum(len(p["dependencies"]) for p in metadata["packages"] if p["id"] in members)
    print(f"pinning policy holds: {count} requirements of {len(members)} workspace packages, {len(metadata['packages'])} packages resolved, all from crates.io; toolchain pinned to one release; {workflows} workflow(s) with every action pinned to a commit")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
