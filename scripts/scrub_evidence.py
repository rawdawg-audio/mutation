#!/usr/bin/env python3
"""Remove this machine's directory layout from evidence files before they are committed.

Build and test logs name absolute paths (cargo prints the directory of every crate it compiles).
Kept as evidence under docs/verification/, they would publish the home directory and user name of
whoever ran them. This rewrites, in place, in every file given (default: everything under
docs/verification/logs/ plus docs/verification/bench.md):

    <the repository root>            ->  <repo>
    <the directory above it>/<name>  ->  <sibling:name>   (the read-only reference checkouts)
    <the home directory>             ->  ~

    python3 scripts/scrub_evidence.py [--check] [FILE...]

`--check` changes nothing and exits 1 if a file still holds one of those paths (a gate to run
before committing evidence). Files are read and written as UTF-8; bytes that are not valid UTF-8
are kept as they are.
"""
import os
import sys
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent


def replacements():
    root = str(ROOT)
    parent = str(ROOT.parent)
    home = os.path.expanduser("~")
    pairs = [(root, "<repo>")]
    if parent not in ("", "/"):
        pairs.append((parent + os.sep, "<sibling:"))
    if home and home not in ("", "/") and home != root:
        pairs.append((home, "~"))
    return pairs, parent


def scrub(text):
    pairs, parent = replacements()
    out = text.replace(pairs[0][0], pairs[0][1])
    # A sibling checkout: <parent>/<name>/... -> <sibling:name>/...
    marker = parent + os.sep
    parts = out.split(marker)
    if len(parts) > 1:
        rebuilt = [parts[0]]
        for part in parts[1:]:
            name_end = len(part)
            for i, ch in enumerate(part):
                if not (ch.isalnum() or ch in "-_."):
                    name_end = i
                    break
            rebuilt.append("<sibling:" + part[:name_end] + ">" + part[name_end:])
        out = "".join(rebuilt)
    for old, new in pairs[2:]:
        out = out.replace(old, new)
    return out


def default_files():
    files = sorted(p for p in (ROOT / "docs" / "verification" / "logs").glob("*") if p.is_file())
    bench = ROOT / "docs" / "verification" / "bench.md"
    return files + ([bench] if bench.exists() else [])


def main(argv):
    check = "--check" in argv
    names = [a for a in argv if a != "--check"]
    files = [Path(n) for n in names] if names else default_files()
    dirty = []
    for path in files:
        raw = path.read_bytes()
        text = raw.decode("utf-8", errors="surrogateescape")
        cleaned = scrub(text)
        if cleaned != text:
            dirty.append(path)
            if not check:
                path.write_bytes(cleaned.encode("utf-8", errors="surrogateescape"))
    for path in dirty:
        print(("holds local paths: " if check else "scrubbed: ") + os.path.relpath(path, ROOT))
    if check and dirty:
        return 1
    print(f"{len(files)} file(s) looked at, {len(dirty)} {'with local paths' if check else 'rewritten'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
