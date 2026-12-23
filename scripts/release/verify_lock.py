#!/usr/bin/env python3
"""Checks that stamping the release version changed nothing in Cargo.lock except the version of
the workspace's own crates.

    python3 scripts/release/verify_lock.py <Cargo.lock before> <Cargo.lock after> <version>

Compares the two lockfiles as dependency graphs, not as text:

* every package from a registry (anything with a `source`) must be present in both with the same
  version, source, checksum and dependency list;
* the workspace's own crates (no `source`) must be the same set, each with the same dependency
  list, and each at exactly <version> afterwards.

Any other difference is an error: a release must not pick up a dependency the tested commit did
not have.
"""
import re
import sys


def parse(text):
    """Parses the [[package]] tables of a Cargo.lock into a list of dicts."""
    packages = []
    current = None
    in_deps = False
    for raw in text.splitlines():
        line = raw.strip()
        if line == "[[package]]":
            current = {"dependencies": []}
            packages.append(current)
            in_deps = False
            continue
        if line.startswith("[") and line != "[[package]]":
            current = None  # another table ([metadata], …)
            in_deps = False
            continue
        if current is None or not line or line.startswith("#"):
            continue
        if in_deps:
            if line == "]":
                in_deps = False
            else:
                m = re.fullmatch(r'"(.*)",?', line)
                if not m:
                    raise ValueError(f"unexpected line in a dependency list: {raw!r}")
                current["dependencies"].append(m.group(1))
            continue
        if line == "dependencies = [":
            in_deps = True
            continue
        m = re.fullmatch(r'dependencies = \[(.*)\]', line)
        if m:
            current["dependencies"] = [d.strip().strip('"') for d in m.group(1).split(",") if d.strip()]
            continue
        m = re.fullmatch(r'(name|version|source|checksum) = "(.*)"', line)
        if m:
            current[m.group(1)] = m.group(2)
            continue
        raise ValueError(f"unexpected line in a package table: {raw!r}")
    for p in packages:
        if "name" not in p or "version" not in p:
            raise ValueError("a package table without name or version")
    return packages


def strip_own_versions(deps, own_names):
    """Dependency entries are `name`, `name version` or `name version (source)`. A reference to a
    workspace crate may carry its version; that part is expected to change."""
    out = []
    for d in deps:
        parts = d.split(" ")
        out.append(parts[0] if parts[0] in own_names else d)
    return sorted(out)


def compare(before_text, after_text, version):
    """Returns a list of problems (empty if the change is acceptable)."""
    before, after = parse(before_text), parse(after_text)
    problems = []

    def external(pkgs):
        return {(p["name"], p["version"], p["source"]): p for p in pkgs if "source" in p}

    def own(pkgs):
        return {p["name"]: p for p in pkgs if "source" not in p}

    own_before, own_after = own(before), own(after)
    names = set(own_before) | set(own_after)
    ext_before, ext_after = external(before), external(after)
    for key in sorted(set(ext_before) - set(ext_after)):
        problems.append(f"external package removed or changed: {key[0]} {key[1]}")
    for key in sorted(set(ext_after) - set(ext_before)):
        problems.append(f"external package added or changed: {key[0]} {key[1]}")
    for key in sorted(set(ext_before) & set(ext_after)):
        a, b = ext_before[key], ext_after[key]
        if a.get("checksum") != b.get("checksum"):
            problems.append(f"checksum of {key[0]} {key[1]} changed")
        if strip_own_versions(a["dependencies"], names) != strip_own_versions(b["dependencies"], names):
            problems.append(f"dependencies of {key[0]} {key[1]} changed")
    if set(own_before) != set(own_after):
        problems.append(f"workspace crates changed: {sorted(own_before)} -> {sorted(own_after)}")
    if not own_after:
        problems.append("no workspace crate found in the lockfile")
    for name in sorted(set(own_before) & set(own_after)):
        if own_after[name]["version"] != version:
            problems.append(f"workspace crate {name} is at {own_after[name]['version']}, not {version}")
        if strip_own_versions(own_before[name]["dependencies"], names) != strip_own_versions(own_after[name]["dependencies"], names):
            problems.append(f"dependencies of workspace crate {name} changed")
    return problems


def main(argv):
    if len(argv) != 4:
        print("usage: verify_lock.py <before> <after> <version>", file=sys.stderr)
        return 2
    try:
        with open(argv[1], encoding="utf-8") as f:
            before = f.read()
        with open(argv[2], encoding="utf-8") as f:
            after = f.read()
        problems = compare(before, after, argv[3])
    except (OSError, ValueError) as e:
        print(f"::error::cannot compare the lockfiles: {e}")
        return 1
    if problems:
        print("::error::Cargo.lock changed beyond the workspace crates' versions:")
        for p in problems:
            print(f"  {p}")
        return 1
    print(f"Cargo.lock: only the workspace crates' versions changed (now {argv[3]}).")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv))
