#!/usr/bin/env python3
"""Drive an unmodified rawDAWg through real X11 pointer input, for host evidence.

This is a verification aid, not part of the plugin. It starts rawDAWg with its
home, configuration and data directories redirected to a scratch directory,
then sends real pointer events through the XTEST extension and saves window
contents with XGetImage. Nothing in rawDAWg is patched, and nothing is read
from or written to the user's real rawDAWg settings, catalogue or plugins.

    python3 scripts/rawdawg_drive.py --rawdawg-bin /path/to/rawdawg --scratch /scratch/dir \\
        [--home DIR] [--catalog FILE] [--log FILE] [--device alsa:null] \\
        <project> <ui-preset|-> <step>...

Every path is an argument; nothing is taken from the caller's home. `--scratch` must
exist. `--home` (default `<scratch>/home`) becomes HOME, with XDG_CONFIG_HOME,
XDG_DATA_HOME, XDG_CACHE_HOME and XDG_STATE_HOME inside it; it must exist already and
hold the plugins under `.clap` and `.vst3`. `--catalog` (default
`<scratch>/catalog.json`) is the file `rawdawg --scan-plugins --catalog` wrote.
`--log` (default `<scratch>/rawdawg-drive.log`) receives the host's output.
`RAWDAWG_BIN` and `RAWDAWG_SCRATCH` are read when the two options are absent.
The commands used for the recorded evidence are in docs/verification/rawdawg.md.

Steps (coordinates are pixels relative to the current origin window):

    wait:<seconds>               sleep
    origin:<title regex>         make that window the origin (default: rawDAWg's main window)
    movewin:<title regex>=<x>,<y> move a top-level window (root coordinates)
    click:<x>,<y>                left click          dclick:<x>,<y>   double click
    open:<x>,<y>=<title regex>   left click until a window with that title exists (up to 3 times)
    rclick:<x>,<y>               right click
    drag:<x1>,<y1>,<x2>,<y2>     left drag
    grab:<title regex>=<file>    save that window's pixels as a PNG
    windows                      print the X window tree
    kill                         terminate rawDAWg (it is terminated at the end anyway)

Before every press the driver checks that the window the coordinates are relative to is the one
under the pointer; if another window covers it, nothing is pressed (a click must not land in
someone else's window) and the run ends with status 3.

Exit status: 0 done, 1 a step could not be carried out, 2 usage, 3 the pointer was moved by
someone else during the run, or the target window was covered (it is the desktop's one pointer):
the run proves nothing, repeat it.

Keyboard input is deliberately absent: under XWayland (WSLg) synthetic key
events do not reach the host's window, and a key left down would stay down in
the X server. Needs libX11, libXtst and `xwininfo`; X11 only.
"""
import argparse
import ctypes
import os
import re
import struct
import subprocess
import sys
import time
import zlib


class XImage(ctypes.Structure):
    _fields_ = [
        ("width", ctypes.c_int),
        ("height", ctypes.c_int),
        ("xoffset", ctypes.c_int),
        ("format", ctypes.c_int),
        ("data", ctypes.POINTER(ctypes.c_ubyte)),
        ("byte_order", ctypes.c_int),
        ("bitmap_unit", ctypes.c_int),
        ("bitmap_bit_order", ctypes.c_int),
        ("bitmap_pad", ctypes.c_int),
        ("depth", ctypes.c_int),
        ("bytes_per_line", ctypes.c_int),
        ("bits_per_pixel", ctypes.c_int),
    ]


def load_x11():
    x11 = ctypes.CDLL("libX11.so.6")
    xtst = ctypes.CDLL("libXtst.so.6")
    x11.XOpenDisplay.restype = ctypes.c_void_p
    x11.XOpenDisplay.argtypes = [ctypes.c_char_p]
    x11.XSync.argtypes = [ctypes.c_void_p, ctypes.c_int]
    x11.XMoveWindow.argtypes = [ctypes.c_void_p, ctypes.c_ulong, ctypes.c_int, ctypes.c_int]
    x11.XDefaultRootWindow.restype = ctypes.c_ulong
    x11.XDefaultRootWindow.argtypes = [ctypes.c_void_p]
    x11.XQueryPointer.argtypes = [ctypes.c_void_p, ctypes.c_ulong] + [ctypes.c_void_p] * 7
    x11.XGetImage.restype = ctypes.POINTER(XImage)
    x11.XGetImage.argtypes = [
        ctypes.c_void_p,
        ctypes.c_ulong,
        ctypes.c_int,
        ctypes.c_int,
        ctypes.c_uint,
        ctypes.c_uint,
        ctypes.c_ulong,
        ctypes.c_int,
    ]
    xtst.XTestFakeButtonEvent.argtypes = [ctypes.c_void_p, ctypes.c_uint, ctypes.c_int, ctypes.c_ulong]
    xtst.XTestFakeMotionEvent.argtypes = [ctypes.c_void_p, ctypes.c_int, ctypes.c_int, ctypes.c_int, ctypes.c_ulong]
    return x11, xtst


WINDOW_LINE = re.compile(r"^\s*(0x[0-9a-f]+) \"([^\"]*)\".*?\s(\d+)x(\d+)\+(-?\d+)\+(-?\d+)\s+\+(-?\d+)\+(-?\d+)", re.M)


def window_tree():
    return subprocess.run(["xwininfo", "-root", "-tree"], capture_output=True, encoding="utf-8", errors="replace", check=False).stdout


def find_window(pattern, timeout):
    """Returns (id, title, width, height, root x, root y) of the first window whose title matches."""
    end = time.time() + timeout
    while True:
        for m in WINDOW_LINE.finditer(window_tree()):
            if re.search(pattern, m.group(2)) and int(m.group(3)) > 200:
                return int(m.group(1), 16), m.group(2), int(m.group(3)), int(m.group(4)), int(m.group(7)), int(m.group(8))
        if time.time() >= end:
            return None
        time.sleep(0.25)


def write_png(path, width, height, bgrx, stride):
    rows = bytearray()
    for y in range(height):
        line = bgrx[y * stride : y * stride + 4 * width]
        rgb = bytearray(3 * width)
        rgb[0::3] = line[2::4]
        rgb[1::3] = line[1::4]
        rgb[2::3] = line[0::4]
        rows.append(0)
        rows += rgb

    def chunk(kind, data):
        return struct.pack(">I", len(data)) + kind + data + struct.pack(">I", zlib.crc32(kind + data) & 0xFFFFFFFF)

    header = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    with open(path, "wb") as f:
        f.write(b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", header) + chunk(b"IDAT", zlib.compress(bytes(rows))) + chunk(b"IEND", b""))


def isolated_environment(home):
    """The host's environment: everything it reads or writes per user is under `home`."""
    env = dict(os.environ)
    env.pop("WAYLAND_DISPLAY", None)  # X11, so that XTEST reaches the window
    env.pop("CLAP_PATH", None)  # the only extra plugin search path rawDAWg reads from the environment
    env.update(
        HOME=home,
        XDG_CONFIG_HOME=f"{home}/.config",
        XDG_DATA_HOME=f"{home}/.local/share",
        XDG_CACHE_HOME=f"{home}/.cache",
        XDG_STATE_HOME=f"{home}/.local/state",
        LIBGL_ALWAYS_SOFTWARE="1",
    )
    return env


def parse_arguments(argv):
    """Returns the parsed arguments, or None (after printing why) when the run must not start."""
    ap = argparse.ArgumentParser(description="Drive an unmodified rawDAWg through real X11 pointer input.", epilog="Steps are described at the top of this file.")
    ap.add_argument("--rawdawg-bin", default=os.environ.get("RAWDAWG_BIN"), help="the rawdawg executable to run (never written to)")
    ap.add_argument("--scratch", default=os.environ.get("RAWDAWG_SCRATCH"), help="an existing scratch directory; the host runs with it as its working directory")
    ap.add_argument("--home", help="the host's HOME, with the XDG directories inside it (default: <scratch>/home); must exist")
    ap.add_argument("--catalog", help="the plugin catalogue the scan wrote (default: <scratch>/catalog.json)")
    ap.add_argument("--log", help="file for the host's output (default: <scratch>/rawdawg-drive.log)")
    ap.add_argument("--device", default="alsa:null", help="the audio device the host opens (default: alsa:null, which needs no sound card)")
    ap.add_argument("project", help="the project to open: a copy, never an original")
    ap.add_argument("preset", help="the host's UI preset, or - for none")
    ap.add_argument("steps", nargs="*", help="what to do, in order")
    args = ap.parse_args(argv)
    if not args.rawdawg_bin or not args.scratch:
        print("give --rawdawg-bin and --scratch: refusing to run against live settings")
        return None
    args.scratch = os.path.abspath(args.scratch)
    args.home = os.path.abspath(args.home or os.path.join(args.scratch, "home"))
    args.catalog = os.path.abspath(args.catalog or os.path.join(args.scratch, "catalog.json"))
    args.log = os.path.abspath(args.log or os.path.join(args.scratch, "rawdawg-drive.log"))
    if not os.path.isdir(args.scratch) or not os.path.isdir(args.home):
        print(f"{args.scratch} and {args.home} must exist (the home holds the plugins under .clap and .vst3): refusing to run against live settings")
        return None
    real_home = os.path.realpath(os.path.expanduser("~"))
    if os.path.realpath(args.home) == real_home or os.path.realpath(args.scratch) == real_home:
        print("the scratch directory and the host's home must not be the user's real home: refusing to run against live settings")
        return None
    return args


def main():
    args = parse_arguments(sys.argv[1:])
    if args is None:
        return 2
    binary, scratch, project, preset, steps = args.rawdawg_bin, args.scratch, args.project, args.preset, args.steps
    env = isolated_environment(args.home)
    command = [binary, "--open", project, "--device", args.device, "--catalog", args.catalog]
    if preset != "-":
        command += ["--ui-preset", preset]
    # Extra host options for an experiment, e.g. RAWDAWG_EXTRA_ARGS="--buffer 256".
    command += os.environ.get("RAWDAWG_EXTRA_ARGS", "").split()
    log = open(args.log, "w", encoding="utf-8")
    host = subprocess.Popen(command, cwd=scratch, env=env, stdout=log, stderr=subprocess.STDOUT)

    x11, xtst = load_x11()
    display = x11.XOpenDisplay(None)
    status = 0
    try:
        main_window = find_window(r"^rawDAWg", 40.0)
        if not display or not main_window:
            print("no X display or no rawDAWg window")
            return 1
        origin = [main_window[4], main_window[5]]
        target = [main_window[0]]  # the window the coordinates are relative to
        print(f"rawDAWg window {main_window[2]}x{main_window[3]} at {origin[0]},{origin[1]}")

        root = x11.XDefaultRootWindow(display)
        disturbed = []

        def pointer():
            r, c, m = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
            rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
            x11.XQueryPointer(display, root, *(ctypes.byref(v) for v in (r, c, rx, ry, wx, wy, m)))
            return rx.value, ry.value

        def under_pointer():
            """The windows under the pointer, from the top-level one down to the deepest."""
            chain, at = [], root
            while len(chain) < 32:
                r, c, m = ctypes.c_ulong(), ctypes.c_ulong(), ctypes.c_uint()
                rx, ry, wx, wy = ctypes.c_int(), ctypes.c_int(), ctypes.c_int(), ctypes.c_int()
                x11.XQueryPointer(display, at, *(ctypes.byref(v) for v in (r, c, rx, ry, wx, wy, m)))
                if not c.value:
                    break
                chain.append(c.value)
                at = c.value
            return chain

        def ours_under_pointer(when):
            """A click goes to whatever window is on top there: only press over the window aimed at."""
            chain = under_pointer()
            if target[0] in chain:
                return True
            disturbed.append(f"{when}: the window aimed at ({target[0]:#x}) is not under the pointer ({[hex(w) for w in chain]}); not clicking")
            return False

        def expect_at(x, y, when):
            """The pointer is shared with the person at the machine: notice when it was moved."""
            at = pointer()
            want = (origin[0] + x, origin[1] + y)
            if abs(at[0] - want[0]) > 2 or abs(at[1] - want[1]) > 2:
                disturbed.append(f"{when}: the pointer is at {at}, this script put it at {want}")

        def move(x, y):
            xtst.XTestFakeMotionEvent(display, -1, origin[0] + x, origin[1] + y, 0)
            x11.XSync(display, 0)

        def button(down, which=1):
            xtst.XTestFakeButtonEvent(display, which, 1 if down else 0, 0)
            x11.XSync(display, 0)

        for step in steps:
            op, _, arg = step.partition(":")
            if host.poll() is not None:
                print("rawDAWg exited early with", host.returncode)
                status = 1
                break
            if op == "wait":
                time.sleep(float(arg))
            elif op in ("click", "dclick", "rclick", "open"):
                # open:<x>,<y>=<title regex> clicks until a window with that title exists
                # (at most three times): a click the host did not register is not a result.
                where, _, wanted = arg.partition("=")
                x, y = (int(v) for v in where.split(","))
                which = 3 if op == "rclick" else 1
                for attempt in range(3 if op == "open" else 1):
                    move(x, y)
                    time.sleep(0.3)  # the host must have drawn a frame with the pointer here before the press
                    expect_at(x, y, f"before {step}")
                    if not ours_under_pointer(step):
                        break
                    for _ in range(2 if op == "dclick" else 1):
                        button(True, which)
                        time.sleep(0.08)
                        button(False, which)
                        time.sleep(0.12)
                    if op != "open":
                        expect_at(x, y, f"after {step}")
                        break
                    # Not checked after this click: when the window it opens is mapped, the
                    # compositor may move the pointer (WSLg puts it where the real mouse is).
                    # Where the press landed was checked just before it.
                    if find_window(wanted, 4.0):
                        break
                    print(f"open: {wanted!r} did not appear after click {attempt + 1}; clicking again")
                else:
                    if op == "open":
                        print(f"open: no window matches {wanted!r} after 3 clicks")
                        status = 1
            elif op == "drag":
                x1, y1, x2, y2 = (int(v) for v in arg.split(","))
                move(x1, y1)
                time.sleep(0.3)
                expect_at(x1, y1, f"before {step}")
                if not ours_under_pointer(step):
                    continue
                button(True)
                try:
                    for i in range(1, 11):
                        move(x1 + (x2 - x1) * i // 10, y1 + (y2 - y1) * i // 10)
                        time.sleep(0.05)
                    expect_at(x2, y2, f"at the end of {step}")
                finally:
                    button(False)
            elif op in ("origin", "movewin", "grab"):
                pattern, _, value = arg.partition("=")
                found = find_window(pattern, 8.0)
                if not found:
                    print(f"{op}: no window matches {pattern!r}")
                    status = 1
                    continue
                if op == "origin":
                    origin[0], origin[1] = found[4], found[5]
                    target[0] = found[0]
                elif op == "movewin":
                    x, y = (int(v) for v in value.split(","))
                    x11.XMoveWindow(display, found[0], x, y)
                    x11.XSync(display, 0)
                    # The window manager moves it when it gets round to it. Wait until the
                    # window has left its old place and rests somewhere: coordinates taken
                    # before that would point at whatever lies under the old position.
                    start, settled, previous = (found[4], found[5]), False, None
                    for _ in range(25):
                        time.sleep(0.2)
                        now = find_window(pattern, 1.0)
                        position = (now[4], now[5]) if now else None
                        if position and position != start and position == previous:
                            settled = True
                            break
                        previous = position
                    if not settled and (abs(start[0] - x) > 60 or abs(start[1] - y) > 60):
                        print(f"movewin: no window moved to {x},{y} (it is at {previous})")
                        status = 1
                    else:
                        print(f"movewin: {found[1]!r} rests at {previous or start}")
                else:
                    image = x11.XGetImage(display, found[0], 0, 0, found[2], found[3], 0xFFFFFFFF, 2)
                    if not image or image.contents.bits_per_pixel != 32:
                        print(f"grab: no 32-bit image for {found[1]!r}")
                        status = 1
                        continue
                    im = image.contents
                    write_png(value, im.width, im.height, ctypes.string_at(im.data, im.bytes_per_line * im.height), im.bytes_per_line)
                    print(f"grab: {found[1]!r} {im.width}x{im.height} -> {value}")
            elif op == "windows":
                print(window_tree())
            elif op == "kill":
                host.terminate()
            else:
                print("unknown step", step)
                status = 2
                break
        for line in disturbed:
            print("disturbed:", line)
        if disturbed and status == 0:
            status = 3
    finally:
        if display:
            for which in (1, 3):
                xtst.XTestFakeButtonEvent(display, which, 0, 0)
            x11.XSync(display, 0)
        if host.poll() is None:
            host.terminate()
        try:
            host.wait(timeout=10)
        except subprocess.TimeoutExpired:
            host.kill()
        log.close()
    return status


if __name__ == "__main__":
    sys.exit(main())
