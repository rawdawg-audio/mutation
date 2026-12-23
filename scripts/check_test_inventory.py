#!/usr/bin/env python3
"""Checks that a `cargo test` log ran every test target that exists and every one that must exist.

    MUT_REQUIRE_DISPLAY=1 cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log
    python3 scripts/check_test_inventory.py test.log

CI runs this on both systems so that a test target cannot be left out by a name pattern, a
package filter, a feature gate or a platform condition without the job failing.

* Every file directly under a `tests/` directory of a workspace member is a test target; each
  must appear in the log as `Running tests/<name>.rs` with a passing `test result:`, at least
  one test executed and none ignored. The same holds for the unit tests of every member whose
  sources contain a `#[test]` (`Running unittests src/lib.rs (…/deps/<crate>-<hash>)`).
* The acceptance targets of the design document are **mandatory**: the gates MUT-01 … MUT-07 and
  MUT-12 of the core (`crates/core/tests/mut01_*.rs` …), `mut08_editor`, `mut09_clap_abi`,
  `mut09_clap_gui`, `mut10_vst3_abi`, `mut10_vst3_gui`. One that is not in the repository at
  all is a failure, exactly like one that did not run.
* With `MUT_REQUIRE_DISPLAY` set (or `--require-display`), a `NOT RUN` line anywhere in the log
  is a failure: a test that needs a display said it did not run.

Exit 0 if the run covered everything, 1 with the list otherwise, 2 for a usage error.
"""
import os
import re
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent

# (crate directory, file name or prefix, exact?)
MANDATORY = (
    [("core", f"mut{n:02d}_", False) for n in (1, 2, 3, 4, 5, 6, 7, 12)]
    + [("editor", "mut08_editor", True)]
    + [("clap", "mut09_clap_abi", True), ("clap", "mut09_clap_gui", True)]
    + [("vst3", "mut10_vst3_abi", True), ("vst3", "mut10_vst3_gui", True)]
)


def expected_targets(root=None):
    root = root or ROOT
    targets = []
    for d in sorted(list((root / "crates").glob("*/tests")) + [root / "xtask" / "tests"]):
        for f in sorted(d.glob("*.rs")):
            targets.append(f"tests/{f.name}")
    return targets


def missing_mandatory(root=None):
    """The mandatory acceptance targets that have no file in the repository."""
    root = root or ROOT
    missing = []
    for crate, name, exact in MANDATORY:
        directory = root / "crates" / crate / "tests"
        files = [f.stem for f in directory.glob("*.rs")] if directory.is_dir() else []
        if not any(stem == name if exact else stem.startswith(name) for stem in files):
            missing.append(f"crates/{crate}/tests/{name}{'.rs' if exact else '*.rs'}")
    return missing


def crate_name(member):
    """The name cargo gives the member's test executable: `[lib] name`, else the package name."""
    text = (member / "Cargo.toml").read_text(encoding="utf-8")
    lib = re.search(r"^\[lib\][^\[]*?^name\s*=\s*\"([^\"]+)\"", text, re.M | re.S)
    package = re.search(r"^\[package\][^\[]*?^name\s*=\s*\"([^\"]+)\"", text, re.M | re.S)
    return (lib or package).group(1).replace("-", "_")


def expected_unit_targets(root=None):
    """`unit:<crate>` for every workspace member with a `#[test]` in its sources."""
    root = root or ROOT
    targets = []
    for member in sorted(list((root / "crates").glob("*")) + [root / "xtask"]):
        if (member / "Cargo.toml").is_file() and any("#[test]" in f.read_text(encoding="utf-8") for f in (member / "src").rglob("*.rs")):
            targets.append(f"unit:{crate_name(member)}")
    return targets


# Terminal colour and style codes. CI sets CARGO_TERM_COLOR=always, and cargo then writes
# `ESC[1mESC[92m     RunningESC[0m tests/…` even into a file.
ANSI = re.compile(r"\x1b\[[0-9;]*[A-Za-z]")


def ran_targets(log):
    """Maps each `Running tests/x.rs` (or `unit:<crate>`) to (ok, passed, failed, ignored) of the result that follows it."""
    ran = {}
    current = None
    for line in ANSI.sub("", log).splitlines():
        m = re.search(r"Running (tests[/\\][A-Za-z0-9_]+\.rs)", line)
        if m:
            current = m.group(1).replace("\\", "/")
            continue
        m = re.search(r"Running unittests src[/\\](?:lib|main)\.rs \(.*[/\\]([A-Za-z0-9_]+)-[0-9a-f]+(?:\.exe)?\)", line)
        if m:
            current = f"unit:{m.group(1)}"
            continue
        if re.search(r"Running (unittests|src)", line) or "Doc-tests" in line:
            current = None
            continue
        m = re.search(r"test result: (\w+)\. (\d+) passed; (\d+) failed; (\d+) ignored", line)
        if m and current:
            ran[current] = (m.group(1) == "ok", int(m.group(2)), int(m.group(3)), int(m.group(4)))
            current = None
    return ran


def not_run_lines(log):
    """Lines in which a test said it did not run."""
    return [line.strip() for line in ANSI.sub("", log).splitlines() if "NOT RUN" in line]


def check(log, expected, require_display=False):
    ran = ran_targets(log)
    problems = []
    for target in expected:
        if target not in ran:
            problems.append(f"{target} did not run")
        else:
            ok, passed, failed, ignored = ran[target]
            if not ok or failed:
                problems.append(f"{target} failed ({failed} failed)")
            elif passed == 0:
                problems.append(f"{target} ran no tests")
            elif ignored:
                problems.append(f"{target} ignored {ignored} test(s)")
    if require_display:
        for line in not_run_lines(log):
            problems.append(f"a test did not run although a display is required: {line[:160]}")
    return problems, ran


def main(argv):
    args = [a for a in argv[1:] if a != "--require-display"]
    require_display = "--require-display" in argv[1:] or bool(os.environ.get("MUT_REQUIRE_DISPLAY"))
    if len(args) != 1:
        print("usage: check_test_inventory.py [--require-display] <cargo test log>", file=sys.stderr)
        return 2
    log = Path(args[0]).read_text(encoding="utf-8", errors="replace")
    targets, units = expected_targets(), expected_unit_targets()
    if not targets or not units:
        print("::error::no test targets found in the repository")
        return 1
    expected = targets + units
    problems, ran = check(log, expected, require_display)
    problems = [f"mandatory acceptance target {m} is not in the repository" for m in missing_mandatory()] + problems
    if problems:
        print("::error::the test run did not cover every test target:")
        for p in problems:
            print(f"  {p}")
        return 1
    total = sum(v[1] for k, v in ran.items() if k in expected)
    skipped = len(not_run_lines(log))
    display = "a display was required and no test reported NOT RUN" if require_display else f"MUT_REQUIRE_DISPLAY is not set; {skipped} NOT RUN line(s) in the log"
    print(f"all {len(expected)} test targets ran and passed with none ignored ({total} tests in them), every mandatory acceptance target among them; {display}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
