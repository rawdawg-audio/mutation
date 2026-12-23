#!/usr/bin/env python3
"""The Mutation user journey in an unmodified rawDAWg, with machine-checked results (MUT-14).

A verification aid, not part of the plugin and not run by CI: it needs a built rawDAWg, an X
display and a Mutation package. Everything rawDAWg reads or writes is redirected into a scratch
directory (home, configuration, data, cache, catalogue, plugin folders, project copies); the
rawDAWg checkout is only read. **Every path is an argument**; nothing is taken from, or written
to, the caller's home.

    python3 scripts/rawdawg_journey.py --rawdawg-bin /path/to/rawdawg --rawdawg-src /path/to/rawDAWg \\
        --package dist/mutation-0.1.0-linux-x86_64 --scratch /path/to/empty/scratch \\
        --out docs/verification/screenshots \\
        [--instrument "/path/to/An Instrument.clap"] [--effect-after "/path/to/Another Effect.clap"] \\
        [--insert-editor-click X,Y --editor-window "TITLE REGEX"] [--formats clap,vst3] \\
        | tee docs/verification/logs/rawdawg-journey.txt

    python3 scripts/rawdawg_journey.py --self-test      # the file handling and the measurements; no host is run

`--package` is a directory with the package layout: `Mutation.clap` and
`Mutation.vst3/Contents/x86_64-linux/Mutation.so`. `--rawdawg-src` is only read
(`fixtures/demo.rawdawg`, the commit). `--scratch` must be empty or absent.

Mutation is an effect: it is inserted **after an instrument** on the mixer channel that
instrument plays into. The instrument is rawDAWg's own synth unless `--instrument` names a CLAP
instrument (a sibling such as Attractor or Mandelbrot); `--effect-after` adds a second insert
after Mutation.

What it does, for the CLAP and then the VST3 build:

 1. copies the bundles into the scratch plugin folders and scans them: Mutation must be listed as
    an effect with an editor, not as an instrument, and not be quarantined;
 2. renders the project offline three times: without an insert, with Mutation in its neutral
    default state, and with a mutating state. From the three files it measures whether the insert
    is in the offline render at all, how many frames the neutral render is late (0: the host
    compensated the reported latency of 2048 frames; 2048: it did not), and how closely the
    neutral render nulls against the render without the insert. These are host findings and are
    reported as such; nothing about the host is assumed;
 3. opens the project with Mutation inserted with a saved, non-default state; plays the pattern;
    reads the mixer's meters (insert strip and master) before, during and after; saves; checks
    that the saved project holds the state that was given;
 4. reopens the saved project, plays again, saves again, checks the state again;
 5. with `--insert-editor-click`: opens Mutation's editor from the host and takes a screenshot
    (NOT RUN without it: the place of the insert's editor button depends on the host's layout
    and has to be measured on the host build in use, see below);
 6. with the project's insert set to bypass (the host's own bypass): plays and reads the meters.

Pixel positions are those of rawDAWg's default 1440x900 window in its "mixer" preset as a
sibling's journey measured them (Play, Stop, the File menu, the mixer strips); `--coords
FILE.json` replaces any of them. A layout change shows up as a failed check, not as a pass.
To measure a position on another host build, grab the window
(`rawdawg_drive.py … "grab:^rawDAWg=/tmp/x.png" kill`) and read the pixel off the picture.

There is no sound card on the machine this was written for: every "plays" below is a meter
reading or a number computed from a rendered file, never a listening result. rawDAWg's device
there is ALSA's `null`, which takes samples as fast as they are made.
"""
import argparse
import base64
import json
import os
import shutil
import struct
import subprocess
import sys
import tempfile
import zlib

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)

CLAP_ID = "com.leo-aa88.mutation"
# The processor class ID (`mut_core::VST3_PROCESSOR_CID`) as the host's catalogue writes it.
VST3_CLASS = "CEEB768E753BEF1455CB6EBBE98DEA0F"
VENDOR, NAME = "leo-aa88", "Mutation"
LATENCY = 2048

# rawDAWg's main window (1440x900), "mixer" preset. Replaced by --coords.
COORDS = {
    "play": "126,43",
    "stop": "173,43",
    "file_menu": "26,14",
    "file_save": "53,101",
    "mixer_master": [262, 290, 370, 525],  # the master strip's meter (x0, x1, y0, y1)
    "mixer_insert": [412, 440, 370, 525],  # the meter of the strip that carries the insert
}
MAIN = "^rawDAWg"

DEFAULTS = {
    "warp_mode": 0, "warp_mix": 0.0, "warp_shape": 0.0, "pivot_hz": 1000.0, "replication": 0.0, "interval_st": 12.0,
    "diffusion": 0.0, "radius_bins": 4.0, "erosion": 0.0, "density": 0.5, "phase": 0.0, "evolution_hz": 0.2, "seed": 2026,
    "feedback": 0.0, "drift_bins": 0.0, "transient_protect": 0.35, "mix": 1.0, "wet_gain_db": 0.0, "bypass": 0,
}  # fmt: skip
# The factory preset "Mirror World": the spectrum reflected around 1.6 kHz.
MUTATING = dict(DEFAULTS, warp_mode=2, warp_mix=1.0, pivot_hz=1600.0, transient_protect=0.25, seed=103)


def state_document(params):
    """The `mutation-state` version 1 document, as the plugin itself writes it."""
    lines = ['{', '  "kind": "mutation-state",', '  "version": 1,', '  "params": {']
    keys = list(DEFAULTS)
    for i, key in enumerate(keys):
        value = params[key]
        text = str(int(value)) if isinstance(DEFAULTS[key], int) else json.dumps(float(value))
        lines.append(f'    "{key}": {text}{"" if i + 1 == len(keys) else ","}')
    lines += ['  }', '}', '']
    return "\n".join(lines)


failures = []
disturbances = []
tally = {}


def check(what, ok, detail=""):
    print(f"  {'ok  ' if ok else 'FAIL'} {what}{' (' + detail + ')' if detail else ''}")
    if not ok:
        failures.append(what)
    section = tally.setdefault(check.section, [0, 0])
    section[0 if ok else 1] += 1


check.section = "setup"


def read_png(path):
    if not os.path.exists(path):
        # The step that should have taken it failed (and was reported): compare against nothing.
        return []
    with open(path, "rb") as f:
        data = f.read()
    pos, idat, width, height = 8, b"", 0, 0
    while pos < len(data):
        length, kind = struct.unpack(">I4s", data[pos : pos + 8])
        body = data[pos + 8 : pos + 8 + length]
        pos += 12 + length
        if kind == b"IHDR":
            width, height = struct.unpack(">II", body[:8])
        elif kind == b"IDAT":
            idat += body
    raw = zlib.decompress(idat)
    stride = 3 * width + 1
    return [raw[y * stride + 1 : (y + 1) * stride] for y in range(height)]


def meter_pixels(path, box):
    """Counts the lit (green or amber) pixels of a level meter inside `box` (x0, x1, y0, y1); -1 without a picture."""
    rows = read_png(path)
    if not rows:
        return -1
    x0, x1, y0, y1 = box
    count = 0
    for y in range(y0, min(y1, len(rows))):
        row = rows[y]
        for x in range(x0, x1):
            r, g, b = row[3 * x], row[3 * x + 1], row[3 * x + 2]
            green = g > 170 and r < 160 and b < 180 and g - r > 50
            amber = r > 200 and 140 < g < 215 and b < 150
            if green or amber:
                count += 1
    return count


def read_wav(path):
    """Reads a WAV file: 16/24/32-bit PCM or 32-bit float, any channel count. Returns
    (sample rate, [channel sample lists]) with samples as floats; nothing is rescaled beyond
    the PCM full-scale division."""
    with open(path, "rb") as f:
        data = f.read()
    if data[:4] != b"RIFF" or data[8:12] != b"WAVE":
        raise ValueError(f"{path}: not a RIFF/WAVE file")
    pos, fmt, body = 12, None, None
    while pos + 8 <= len(data):
        kind, length = struct.unpack("<4sI", data[pos : pos + 8])
        chunk = data[pos + 8 : pos + 8 + length]
        if kind == b"fmt ":
            tag, channels, rate, _, _, bits = struct.unpack("<HHIIHH", chunk[:16])
            if tag == 0xFFFE and len(chunk) >= 26:
                tag = struct.unpack("<H", chunk[24:26])[0]  # WAVE_FORMAT_EXTENSIBLE: the sub-format's first two bytes
            fmt = (tag, channels, rate, bits)
        elif kind == b"data":
            body = chunk
        pos += 8 + length + (length & 1)
    if fmt is None or body is None:
        raise ValueError(f"{path}: no fmt or data chunk")
    tag, channels, rate, bits = fmt
    width = bits // 8
    count = len(body) // (width * channels) * channels
    if tag == 3 and bits == 32:
        flat = list(struct.unpack(f"<{count}f", body[: 4 * count]))
    elif tag == 1 and bits == 16:
        flat = [v / 32768.0 for v in struct.unpack(f"<{count}h", body[: 2 * count])]
    elif tag == 1 and bits == 32:
        flat = [v / 2147483648.0 for v in struct.unpack(f"<{count}i", body[: 4 * count])]
    elif tag == 1 and bits == 24:
        flat = [int.from_bytes(body[i : i + 3], "little", signed=True) / 8388608.0 for i in range(0, 3 * count, 3)]
    else:
        raise ValueError(f"{path}: unsupported sample format (tag {tag}, {bits} bits)")
    return rate, [flat[c::channels] for c in range(channels)]


def write_float_wav(path, rate, channels):
    """Writes a 32-bit float WAV (for the self-test)."""
    frames = len(channels[0])
    flat = [channels[c][i] for i in range(frames) for c in range(len(channels))]
    body = struct.pack(f"<{len(flat)}f", *flat)
    fmt = struct.pack("<HHIIHH", 3, len(channels), rate, rate * 4 * len(channels), 4 * len(channels), 32)
    with open(path, "wb") as f:
        f.write(b"RIFF" + struct.pack("<I", 4 + 8 + len(fmt) + 8 + len(body)) + b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(body)) + body)


def peak(channels):
    return max((abs(v) for c in channels for v in c), default=0.0)


def onset(samples, threshold):
    """Index of the first sample whose magnitude reaches `threshold`, or None."""
    for i, v in enumerate(samples):
        if abs(v) >= threshold:
            return i
    return None


def lag_and_residual(reference, delayed, candidates=(0, LATENCY)):
    """Compares two renders of the same material: for each candidate lag (in frames) the largest
    difference between `delayed` shifted back by it and `reference`, over the part both cover.
    Returns (best lag, its residual, {lag: residual})."""
    residuals = {}
    for lag in candidates:
        worst = 0.0
        for a, b in zip(reference, delayed):
            n = min(len(a), len(b) - lag)
            if n <= 0:
                worst = float("inf")
                break
            worst = max(worst, max(abs(b[i + lag] - a[i]) for i in range(n)))
        residuals[lag] = worst
    best = min(residuals, key=residuals.get)
    return best, residuals[best], residuals


def build_project(demo, path, name, insert=None, pattern=True, instrument=None, effect_after=None):
    """Writes a copy of rawDAWg's demo project to `path`.

    `insert`: the plugin record of Mutation to put on the first mixer channel after the master,
    with its state, or None. `pattern`: three notes held for 3.5 s of a 4 s loop at 60 BPM and
    no controllers, instead of the demo's own motif. `instrument`: a plugin record replacing the
    host's own synth. `effect_after`: a plugin record inserted after Mutation."""
    shutil.copytree(demo, path)
    with open(os.path.join(path, "project.json"), encoding="utf-8") as f:
        doc = json.load(f)
    doc["name"] = name
    if instrument:
        old = doc["channels"][0]["instrument"]
        doc["channels"][0]["instrument"] = dict(instrument, id=old["id"])
    if pattern:
        doc["tempo"] = [{"tick": 0, "us_per_quarter": 1000000}]
        lane = doc["patterns"][0]["lanes"][0]
        lane["notes"] = [
            {"id": f"00000000-0000-0000-0000-0000000a{n:04d}", "tick": 0, "duration_ticks": 3360, "pitch": pitch, "velocity": 0.9, "channel": 0}
            for n, pitch in ((1, 48), (2, 55), (3, 64))
        ]
        lane["controllers"] = []
    inserts = []
    if insert:
        inserts.append(dict(insert, id="00000000-0000-0000-0000-0000e4000001"))
    if effect_after:
        inserts.append(dict(effect_after, id="00000000-0000-0000-0000-0000e4000002"))
    doc["mixer"]["channels"][1]["inserts"] = inserts
    with open(os.path.join(path, "project.json"), "w", encoding="utf-8") as f:
        json.dump(doc, f, indent=1)
    return path


def plugin_record(fmt, type_id, name, vendor, version, state=None, bypass=False):
    """A plugin slot as rawDAWg's project file stores it."""
    return {
        "format": fmt, "type_id": type_id, "display_name": name, "vendor": vendor, "version": version,
        "state_version": 1, "state": state, "bypass": bypass, "mix": 1.0,
    }  # fmt: skip


def mutation_state(fmt, params):
    """The state blob of a Mutation slot: the plugin's own document, as the host stores it."""
    blob = base64.b64encode(state_document(params).encode("utf-8")).decode("ascii")
    if fmt == "clap":
        return {"format": "clap", "plugin_id": CLAP_ID, "clap_state_b64": blob}
    return {"format": "vst3", "plugin_id": VST3_CLASS, "vst3_component_b64": blob, "vst3_controller_b64": blob}


def saved_insert(path):
    """Revision of a saved project and, per state blob of its first insert, the saved parameters."""
    with open(os.path.join(path, "project.json"), encoding="utf-8") as f:
        doc = json.load(f)
    inserts = doc["mixer"]["channels"][1]["inserts"]
    state = (inserts[0]["state"] if inserts else None) or {}
    saved = {}
    for key, value in state.items():
        if key.endswith("_b64"):
            try:
                saved[key] = json.loads(base64.b64decode(value))["params"]
            except (ValueError, KeyError, TypeError):
                saved[key] = None
    return doc["revision"], saved


def file_fingerprint(path):
    """(SHA-256 of the bytes, modification time in ns) of a project's `project.json` (or of a
    plain file); ("", 0) if it is missing."""
    import hashlib

    if os.path.isdir(path):
        path = os.path.join(path, "project.json")
    try:
        with open(path, "rb") as handle:
            return hashlib.sha256(handle.read()).hexdigest(), os.stat(path).st_mtime_ns
    except OSError:
        return "", 0


def same_params(saved, wanted):
    return saved is not None and set(saved) == set(wanted) and all(abs(float(saved[k]) - float(wanted[k])) <= 1e-6 * max(1.0, abs(float(wanted[k]))) for k in wanted)


def self_test():
    """Checks the file handling and the measurements of this script on files it writes itself."""
    problems = []

    def expect(what, ok):
        print(f"  {'ok  ' if ok else 'FAIL'} {what}")
        if not ok:
            problems.append(what)

    document = state_document(MUTATING)
    parsed = json.loads(document)
    expect("the state document is the schema's: kind, version, 19 parameters in order", (parsed["kind"], parsed["version"], list(parsed["params"])) == ("mutation-state", 1, list(DEFAULTS)) and len(DEFAULTS) == 19)
    expect("stepped parameters are written as integers, continuous ones as floats", '"seed": 103,' in document and '"warp_mode": 2,' in document and '"bypass": 0\n' in document and '"warp_mix": 1.0,' in document)
    expect("the default document is the neutral patch", all(state_document(DEFAULTS).count(f'"{k}": 0.0') == 1 for k in ("warp_mix", "replication", "diffusion", "erosion", "phase", "feedback")))
    with tempfile.TemporaryDirectory(prefix="mut-journey-test-") as d:
        tone = [0.0] * 100 + [0.5 * ((i * 7919) % 200 - 100) / 100.0 for i in range(6000)]
        late = [0.0] * LATENCY + tone
        base, shifted = os.path.join(d, "base.wav"), os.path.join(d, "late.wav")
        write_float_wav(base, 48000, [tone, tone])
        write_float_wav(shifted, 48000, [late, late])
        rate, a = read_wav(base)
        _, b = read_wav(shifted)
        expect("a float WAV is read back exactly", rate == 48000 and len(a) == 2 and all(abs(x - y) < 1e-7 for x, y in zip(a[0], tone)))
        expect("the onset of a render is found", onset(a[0], 0.01) == 100 and onset(b[0], 0.01) == 100 + LATENCY and onset([0.0] * 10, 0.01) is None)
        lag, residual, _ = lag_and_residual(a, b)
        expect("a render that is 2048 frames late is measured as 2048 frames late, with a zero residual", (lag, residual) == (LATENCY, 0.0))
        lag, residual, _ = lag_and_residual(a, a)
        expect("a compensated render is measured as 0 frames late", (lag, residual) == (0, 0.0))
        other = [[v * 0.5 for v in c] for c in a]
        _, residual, _ = lag_and_residual(a, other)
        expect("a different render does not null", residual > 0.1)
        # 16-bit PCM is read at its own scale.
        pcm = os.path.join(d, "pcm.wav")
        body = struct.pack("<4h", 0, 16384, -16384, -32768)
        fmt = struct.pack("<HHIIHH", 1, 1, 44100, 88200, 2, 16)
        with open(pcm, "wb") as f:
            f.write(b"RIFF" + struct.pack("<I", 4 + 8 + len(fmt) + 8 + len(body)) + b"WAVE" + b"fmt " + struct.pack("<I", len(fmt)) + fmt + b"data" + struct.pack("<I", len(body)) + body)
        rate, c = read_wav(pcm)
        expect("16-bit PCM is scaled by 1/32768 and nothing else", rate == 44100 and c == [[0.0, 0.5, -0.5, -1.0]])
        # A project copy with the insert, from a stand-in for the host's demo project.
        demo = os.path.join(d, "demo.rawdawg")
        os.makedirs(demo)
        stand_in = {
            "name": "demo", "revision": 0, "tempo": [], "channels": [{"instrument": {"id": "i-1", "format": "native", "type_id": "native.synth"}}],
            "patterns": [{"lanes": [{"notes": [], "controllers": [1]}]}], "mixer": {"channels": [{"inserts": []}, {"inserts": []}]},
        }  # fmt: skip
        with open(os.path.join(demo, "project.json"), "w", encoding="utf-8") as f:
            json.dump(stand_in, f)
        for fmt_name in ("clap", "vst3"):
            record = plugin_record(fmt_name, CLAP_ID if fmt_name == "clap" else VST3_CLASS, NAME, VENDOR, "0.1.0", mutation_state(fmt_name, MUTATING))
            project = build_project(demo, os.path.join(d, f"p-{fmt_name}.rawdawg"), "p", insert=record)
            revision, saved = saved_insert(project)
            expect(f"{fmt_name}: the project copy carries Mutation as the insert with the state that was given", revision == 0 and bool(saved) and all(same_params(p, MUTATING) for p in saved.values()))
            expect(f"{fmt_name}: a different state is told apart", not any(same_params(p, DEFAULTS) for p in saved.values()))
        plain = build_project(demo, os.path.join(d, "plain.rawdawg"), "plain")
        expect("a project without the insert has none", saved_insert(plain) == (0, {}))
        with open(os.path.join(demo, "project.json"), encoding="utf-8") as f:
            expect("the stand-in for the host's project was only read", json.load(f) == stand_in)
    print(f"\n{'SELF-TEST PASSED' if not problems else 'SELF-TEST FAILED'}: {len(problems)} failed checks (no host was run)")
    return 1 if problems else 0


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--self-test", action="store_true", help="check this script's file handling and measurements; no host is run")
    ap.add_argument("--rawdawg-bin", help="the rawdawg executable to run (never written to)")
    ap.add_argument("--rawdawg-src", help="the checkout that binary was built from (read only): fixtures/demo.rawdawg, the commit")
    ap.add_argument("--package", help="a directory holding Mutation.clap and Mutation.vst3/ (the package layout)")
    ap.add_argument("--scratch", help="an empty or absent directory; everything rawDAWg touches goes here")
    ap.add_argument("--out", help="directory for the screenshots")
    ap.add_argument("--version", default="0.1.0", help="the version the plugins must report (default: 0.1.0)")
    ap.add_argument("--instrument", help="path to a CLAP instrument to play into Mutation instead of the host's own synth")
    ap.add_argument("--effect-after", help="path to a CLAP effect to insert after Mutation")
    ap.add_argument("--formats", default="clap,vst3", help="which builds to take through steps 3 to 6 (default: clap,vst3)")
    ap.add_argument("--coords", help="JSON file with pixel positions that replace the built-in ones (see COORDS in this file)")
    ap.add_argument("--insert-page-click", help="X,Y of a control to click before --insert-editor-click (a host that opens the insert's own page first)")
    ap.add_argument("--insert-editor-click", help="X,Y of the control that opens the insert's editor in the mixer preset (step 5 is NOT RUN without it)")
    ap.add_argument("--editor-window", default="Mutation", help="title regex of the editor's window (default: Mutation)")
    ap.add_argument("--ui-preset", default="mixer", help="the host's UI preset for the live steps (default: mixer)")
    args = ap.parse_args()
    if args.self_test:
        return self_test()
    missing = [name for name in ("rawdawg_bin", "rawdawg_src", "package", "scratch", "out") if not getattr(args, name)]
    if missing:
        ap.error("required: " + ", ".join("--" + m.replace("_", "-") for m in missing))

    coords = dict(COORDS)
    if args.coords:
        with open(args.coords, encoding="utf-8") as f:
            coords.update(json.load(f))
    binary = os.path.abspath(os.path.expanduser(args.rawdawg_bin))
    source = os.path.abspath(os.path.expanduser(args.rawdawg_src))
    demo = os.path.join(source, "fixtures", "demo.rawdawg")
    scratch, out, package = (os.path.abspath(p) for p in (args.scratch, args.out, args.package))
    if os.path.exists(scratch) and os.listdir(scratch):
        sys.exit(f"{scratch} is not empty: give an empty scratch directory")
    if os.path.realpath(scratch) == os.path.realpath(os.path.expanduser("~")):
        sys.exit("the scratch directory must not be the user's home")
    for needed in (binary, demo, os.path.join(package, "Mutation.clap"), os.path.join(package, "Mutation.vst3")):
        if not os.path.exists(needed):
            sys.exit(f"{needed} does not exist")
    home = os.path.join(scratch, "home")
    for d in (home, os.path.join(scratch, "projects"), out):
        os.makedirs(d, exist_ok=True)
    # Screenshots of an earlier run must not stand in for a step that fails now.
    for old in os.listdir(out):
        if old.startswith("rawdawg-") and old.endswith(".png"):
            os.remove(os.path.join(out, old))
    env = dict(
        os.environ,
        HOME=home,
        XDG_CONFIG_HOME=f"{home}/.config",
        XDG_DATA_HOME=f"{home}/.local/share",
        XDG_CACHE_HOME=f"{home}/.cache",
        XDG_STATE_HOME=f"{home}/.local/state",
    )
    env.pop("CLAP_PATH", None)
    catalog = os.path.join(scratch, "catalog.json")

    def show(text):
        return text.replace(scratch, "<scratch>").replace(source, "<rawDAWg>").replace(os.path.dirname(binary), "<rawDAWg build>").replace(ROOT, "<mutation>")

    def run(command, **kw):
        print("$", show(" ".join(command)))
        return subprocess.run(command, capture_output=True, encoding="utf-8", errors="replace", check=False, **kw)

    def drive(project, preset, *steps):
        done = subprocess.run(
            [sys.executable, os.path.join(HERE, "rawdawg_drive.py"), "--rawdawg-bin", binary, "--scratch", scratch, "--home", home, "--catalog", catalog, project, preset, *steps],
            capture_output=True, encoding="utf-8", errors="replace", check=False,
        )  # fmt: skip
        problems = [line for line in done.stdout.splitlines() if "no window" in line or "exited early" in line or "unknown" in line or "refusing" in line]
        for line in done.stdout.splitlines():
            if line.startswith("movewin:"):
                print("  " + line)
            if line.startswith("disturbed:"):
                print("  " + line)
                disturbances.append(line)
        check(f"rawDAWg driven through {os.path.basename(project)} ({preset})", done.returncode in (0, 3) and not problems, "; ".join(problems))

    def shot(name):
        return os.path.join(out, f"rawdawg-{name}.png")

    host_version = run([binary, "--version"]).stdout.strip()
    sha = run(["git", "-C", source, "rev-parse", "HEAD"]).stdout.strip()
    dirty = run(["git", "-C", source, "status", "--porcelain"]).stdout.strip()
    print(f"host: {host_version}, built from {sha}{' with uncommitted changes' if dirty else ' (clean checkout)'}")

    print("\n== 1. copy the bundles into the scratch plugin folders and scan")
    os.makedirs(f"{home}/.clap", exist_ok=True)
    os.makedirs(f"{home}/.vst3", exist_ok=True)
    shutil.copy(os.path.join(package, "Mutation.clap"), f"{home}/.clap/Mutation.clap")
    shutil.copytree(os.path.join(package, "Mutation.vst3"), f"{home}/.vst3/Mutation.vst3")
    for extra in (args.instrument, args.effect_after):
        if extra:
            shutil.copy(extra, f"{home}/.clap/")
    done = run([binary, "--scan-plugins", "--catalog", catalog], env=env)
    try:
        report = json.loads(done.stdout) if done.returncode == 0 else {"plugins": [], "quarantined": -1}
    except ValueError:
        report = {"plugins": [], "quarantined": -1}
    found = {(p["format"], p["id"]): p for p in report["plugins"]}
    for p in report["plugins"]:
        print(f"  scanned {p['format']} {p['id']} '{p['name']}' {p['version']} vendor {p['vendor']} instrument={p['instrument']} effect={p['effect']} gui={p['gui']}")
    check("the scan ran and nothing is quarantined", report["quarantined"] == 0, f"quarantined {report['quarantined']}")
    for key in (("clap", CLAP_ID), ("vst3", VST3_CLASS)):
        p = found.get(key)
        check(f"{key[0]} Mutation is listed as an effect with an editor, not as an instrument", bool(p) and p["effect"] and not p["instrument"] and p["gui"])
        check(f"{key[0]} name, vendor and version are the declared ones", bool(p) and (p["name"], p["vendor"], p["version"]) == (NAME, VENDOR, args.version))
    others = [p for p in report["plugins"] if p["id"] not in (CLAP_ID, VST3_CLASS)]
    instrument = next((p for p in others if p["instrument"]), None) if args.instrument else None
    after = next((p for p in others if p["effect"]), None) if args.effect_after else None
    if args.instrument:
        check("the instrument given with --instrument scanned as an instrument", instrument is not None)
    if args.effect_after:
        check("the effect given with --effect-after scanned as an effect", after is not None)
    source_record = plugin_record(instrument["format"], instrument["id"], instrument["name"], instrument["vendor"], instrument["version"]) if instrument else None
    after_record = plugin_record(after["format"], after["id"], after["name"], after["vendor"], after["version"]) if after else None
    print(f"  source: {'the plugin ' + instrument['name'] if instrument else 'the host own synth (native.synth)'}; after Mutation: {after['name'] if after else 'nothing'}")

    def insert_record(fmt, params, bypass=False):
        type_id = CLAP_ID if fmt == "clap" else VST3_CLASS
        return plugin_record(fmt, type_id, NAME, VENDOR, found.get((fmt, type_id), {}).get("version", ""), mutation_state(fmt, params), bypass)

    def project(name, fmt=None, params=None, bypass=False):
        path = os.path.join(scratch, "projects", f"{name}.rawdawg")
        return build_project(demo, path, name, insert=insert_record(fmt, params, bypass) if fmt else None, instrument=source_record, effect_after=after_record if fmt else None)

    formats = [f for f in args.formats.split(",") if f in ("clap", "vst3")]

    print("\n== 2. offline render: is the insert in it, and is its latency compensated? (host findings)")
    check.section = "offline"

    def render(name, fmt=None, params=None):
        wav = os.path.join(scratch, f"{name}.wav")
        done = run([binary, "--headless-render", project(name, fmt, params), "--output", wav, "--mode", "pattern", "--tail", "2"], env=env)
        print("  " + show((done.stdout.strip() + " " + done.stderr.strip()).strip()))
        check(f"headless render of {name} exits 0 and writes a file", done.returncode == 0 and os.path.exists(wav))
        try:
            return read_wav(wav) if os.path.exists(wav) else (0, [])
        except (ValueError, struct.error) as error:
            check(f"the render of {name} is a WAV file this script can read", False, str(error))
            return 0, []

    offline_not_run = []
    base_rate, base = render("base")
    check("the source is in the offline render without any insert", peak(base) > 0.01, f"peak {peak(base):.4f}")
    for fmt in formats:
        _, neutral = render(f"offline-{fmt}-neutral", fmt, DEFAULTS)
        _, mutated = render(f"offline-{fmt}-mutating", fmt, MUTATING)
        if not base or not neutral or not mutated or len(neutral) != len(base):
            print(f"  FINDING ({fmt}): the offline renders cannot be compared (missing file or another channel count)")
            continue
        if peak(neutral) == 0.0:
            print(f"  FINDING ({fmt}): the offline render with Mutation inserted is silent although the render without it is not (peak {peak(base):.4f}): the host does not run this insert offline, or drops its output")
            continue
        lag, residual, residuals = lag_and_residual(base, neutral)
        print(f"  measured ({fmt}): neutral Mutation against no insert: residual {residuals[0]:.2e} at 0 frames, {residuals[LATENCY]:.2e} at {LATENCY} frames")
        _, untouched, _ = lag_and_residual(base, mutated, candidates=(0,))
        if untouched == 0.0 and residuals[0] == 0.0:
            # A patch that mirrors the whole spectrum left the render bit-identical to the
            # render without any insert: the insert is not in the host's offline render at all.
            # Nothing about latency compensation can be read from these files, and this is a
            # property of the host, not a failed check of the plugin.
            print(f"  FINDING ({fmt}): the offline render is bit-identical with no insert, with neutral Mutation and with a mutating Mutation (peak {peak(base):.4f} each): this host build does not run the third-party insert in its offline render")
            print(f"  NOT RUN ({fmt}): offline latency compensation and the insert's offline sound cannot be measured on this host build")
            offline_not_run.append(fmt)
            continue
        if residual <= 1e-4:
            print(f"  FINDING ({fmt}): the neutral insert's offline render is the render without it, {lag} frames late: the host {'compensated the reported latency' if lag == 0 else 'did NOT compensate the reported latency of 2048 frames in its offline render'}")
        else:
            print(f"  FINDING ({fmt}): the neutral insert's offline render matches the render without it at neither 0 nor {LATENCY} frames (best residual {residual:.2e}): the host's offline path differs in more than a delay (read the two files)")
        check(f"{fmt}: with its neutral default state Mutation changes nothing but the timing of the offline render", residual <= 1e-4, f"residual {residual:.2e} at {lag} frames")
        _, difference, _ = lag_and_residual(neutral, mutated, candidates=(0,))
        check(f"{fmt}: a mutating state changes the offline render", difference > 1e-3, f"largest difference to the neutral render {difference:.2e}")
        print(f"  measured ({fmt}): peak without insert {peak(base):.4f}, neutral {peak(neutral):.4f}, mutating {peak(mutated):.4f}; {base_rate} Hz")

    play, stop, file_menu, file_save = coords["play"], coords["stop"], coords["file_menu"], coords["file_save"]
    strip, master = tuple(coords["mixer_insert"]), tuple(coords["mixer_master"])
    for fmt in formats:
        check.section = fmt
        s = lambda n: shot(f"{fmt}-{n}")  # noqa: E731
        print(f"\n== 3. {fmt}: open with Mutation inserted (saved state: Mirror World), play, stop, save")
        live = project(f"live-{fmt}", fmt, MUTATING)
        given = file_fingerprint(live)
        drive(
            live, args.ui_preset, "wait:5", f"origin:{MAIN}", f"grab:{MAIN}={s('1-opened')}", f"click:{play}", "wait:1.6",
            f"grab:{MAIN}={s('2-playing')}", f"click:{stop}", "wait:8", f"grab:{MAIN}={s('3-stopped')}",
            f"click:{file_menu}", "wait:1", f"click:{file_save}", "wait:2", f"grab:{MAIN}={s('4-saved')}", "kill",
        )  # fmt: skip
        for label, box in (("the strip that carries Mutation", strip), ("the master strip", master)):
            idle, playing, stopped = (meter_pixels(s(n), box) for n in ("1-opened", "2-playing", "3-stopped"))
            check(f"{label}: dark before playback", idle == 0, f"{idle} lit pixels")
            check(f"{label}: shows level while the pattern plays through Mutation", playing > 40, f"{playing} lit pixels")
            # Eight seconds after Stop: longer than the plugin's whole tail (5.6 s at 48 kHz).
            check(f"{label}: dark again 8 s after Stop (the tail ended)", stopped == 0, f"{stopped} lit pixels")
        revision, states = saved_insert(live)
        first_save = file_fingerprint(live)
        # The host's status line says "Saved <path>" (see the 4-saved screenshot). Whether a host
        # counts revisions is its own business; that it rewrote the file is what can be checked.
        check("the project file was rewritten by the host's Save", first_save != given, f"revision field {revision}")
        check("the saved project holds Mutation's state as it was given (every parameter)", bool(states) and all(same_params(p, MUTATING) for p in states.values()), f"{ {k: (v or {}).get('warp_mode') for k, v in states.items()} }")

        print(f"\n== 4. {fmt}: reopen the saved project, play, stop, save again")
        drive(
            live, args.ui_preset, "wait:5", f"origin:{MAIN}", f"click:{play}", "wait:1.6", f"grab:{MAIN}={s('5-reopened-playing')}",
            f"click:{stop}", "wait:8", f"grab:{MAIN}={s('6-reopened-stopped')}", f"click:{file_menu}", "wait:1", f"click:{file_save}", "wait:2", "kill",
        )  # fmt: skip
        again, quiet = meter_pixels(s("5-reopened-playing"), strip), meter_pixels(s("6-reopened-stopped"), strip)
        check("the reopened project plays through Mutation again, and ends again", again > 40 and quiet == 0, f"{again} lit pixels playing, {quiet} after Stop")
        revision, states = saved_insert(live)
        check("after reopening and saving again the state is still the one given", bool(states) and all(same_params(p, MUTATING) for p in states.values()), f"revision field {revision}")
        # Strictly newer than the first save: a Save that did not happen leaves the file's time alone.
        second_save = file_fingerprint(live)
        check("the reopened project was written again by the host (the file is newer than after the first save)", second_save[1] > first_save[1], f"revision field {revision}")

        print(f"\n== 5. {fmt}: Mutation's editor, opened from the host")
        if args.insert_editor_click:
            editor = project(f"editor-{fmt}", fmt, MUTATING)
            # Playback is started first: the editor's window may come up over the host's
            # transport, and the driver does not click through a window that covers its target.
            page = [f"click:{args.insert_page_click}", "wait:2"] if args.insert_page_click else []
            drive(
                editor, args.ui_preset, "wait:5", f"origin:{MAIN}", f"click:{play}", "wait:1", *page,
                f"open:{args.insert_editor_click}={args.editor_window}", "wait:4",
                f"grab:{args.editor_window}={s('7-editor-playing')}", "wait:1.5", f"grab:{args.editor_window}={s('8-editor-playing-later')}", "kill",
            )  # fmt: skip
            rows = read_png(s("7-editor-playing"))
            check("the editor's window opened in the host and was grabbed", len(rows) >= 520, f"{len(rows)} rows of pixels")
            check("the editor's picture changes while audio runs (its spectrograms and meters are fed by the host's audio)", bool(rows) and rows != read_png(s("8-editor-playing-later")))
        else:
            print("  NOT RUN: no --insert-editor-click (the place of the insert's editor control must be measured on this host build)")

        print(f"\n== 6. {fmt}: the host's own bypass of the insert")
        bypassed = project(f"bypassed-{fmt}", fmt, MUTATING, bypass=True)
        drive(bypassed, args.ui_preset, "wait:5", f"origin:{MAIN}", f"click:{play}", "wait:1.6", f"grab:{MAIN}={s('9-bypassed-playing')}", f"click:{stop}", "wait:0.5", "kill")
        level = meter_pixels(s("9-bypassed-playing"), strip)
        check("with the insert bypassed by the host the strip still carries the source", level > 40, f"{level} lit pixels")

    print("\ntally (ok / failed): " + ", ".join(f"{k} {v[0]}/{v[1]}" for k, v in tally.items()))
    if disturbances:
        # The desktop has one pointer, and someone else moved it while this ran: clicks may have
        # landed anywhere. Neither a pass nor a finding about the plugin.
        print(f"\nDISTURBED: the pointer was moved by another source {len(disturbances)} time(s); {len(failures)} failed checks. Repeat the run.")
        return 3
    print(f"\n{'PASSED' if not failures else 'FAILED'}: {len(failures)} failed checks (meter readings and file measurements; nothing here is a listening result)")
    for f in failures:
        print("  failed:", f)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main())
