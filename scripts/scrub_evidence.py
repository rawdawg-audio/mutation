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
import re
import sys
from pathlib import Path, PurePosixPath, PureWindowsPath

ROOT = Path(__file__).resolve().parent.parent


def scrub(text, root=None, home=None, windows=None):
    """`text` without the local directories. `root`, `home` and `windows` default to this checkout,
    this user and this system; the tests pass others to check a foreign layout."""
    root = str(ROOT) if root is None else root
    home = os.path.expanduser("~") if home is None else home
    windows = (os.sep == "\\") if windows is None else windows
    pure = PureWindowsPath if windows else PurePosixPath
    separator = r"[/\\]" if windows else "/"

    def spellings(path):
        # A Windows log writes the same directory with either separator (cargo, Git Bash, Python).
        forward = path.replace("\\", "/")
        return [path, forward] if windows and forward != path else [path]

    def is_file_system_root(path):
        return str(pure(path).parent) == path

    out = text
    for spelling in spellings(root):
        out = out.replace(spelling, "<repo>")
    # A sibling checkout: <parent>/<name>/... -> <sibling:name>/...
    parent = str(pure(root).parent)
    if not is_file_system_root(parent):
        for spelling in spellings(parent):
            out = re.sub(re.escape(spelling) + separator + r"([\w.-]*)", lambda m: "<sibling:" + m.group(1) + ">", out)
    if home and not is_file_system_root(home) and home != root:
        for spelling in spellings(home):
            out = out.replace(spelling, "~")
    return out


def shown(path):
    """`path` as it is printed: relative to the repository, or by name alone when it is elsewhere
    (possibly on another drive), so that this tool's own output names no local directory."""
    try:
        return Path(path).resolve().relative_to(ROOT).as_posix()
    except ValueError:
        return Path(path).name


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
        print(("holds local paths: " if check else "scrubbed: ") + shown(path))
    if check and dirty:
        return 1
    print(f"{len(files)} file(s) looked at, {len(dirty)} {'with local paths' if check else 'rewritten'}")
    return 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
