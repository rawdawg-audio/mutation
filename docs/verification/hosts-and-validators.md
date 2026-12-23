# ABI tests, editor, embedding, packages, validators and hosts (MUT-08, MUT-09, MUT-10, MUT-13, MUT-14)

What was exercised through the real plugin binaries and the real editor, what was not, and how to repeat each. The
core gates are in [acceptance.md](acceptance.md); the commands and exit codes of the last run are in
[README.md](README.md).

Two statements hold for everything below:

* **Nothing on this page is a listening result**, and nothing was loaded in a host other than rawDAWg.
* **Two kinds of Windows result.** The local ones are MinGW (`x86_64-pc-windows-gnu`) executables cross-built on
  Linux and run on the developer's Windows 11 through WSL interop; they are not the MSVC build the contract and the
  release workflow ask for. The MSVC ones come from CI on GitHub's `windows-2022` runner
  ([run 51297380715](https://github.com/rawdawg-audio/mutation/actions/runs/51297380715), commit `aba0d9c`), on Mesa's software
  OpenGL and without an audio device. Each statement below says which it is.

## MUT-09 — CLAP (`crates/clap`)

`mut09_clap_abi` (17 tests) loads the built `libmutation_clap.so` / `mutation_clap.dll` through its real `clap_entry`
with `clack-host`; `mut09_clap_editor_path` (21 tests) drives the path from the editor's port through the adapter to
the host and the engine; `mut09_clap_gui` (1 test) embeds the editor in a real X11 or Win32 parent window.

| Requirement | Covered by | Result |
|---|---|---|
| Real entry and factory; effect classification; no note port | ABI tests | `audio-effect` features, one input and one output port, the note-ports extension absent |
| Mono and stereo layouts | ABI tests | `audio-ports-config`: stereo (default) and mono, selected while deactivated |
| Latency, tail, sleep | ABI tests | latency 2048, tail 268 288; `SLEEP` only on an engine at rest with silent input and output and nothing owed to the host; wakes on input and on events |
| Parameters and bypass | ABI tests | 19 parameters, IDs 100…118, plain ranges, stepped and enum flags, `IS_BYPASS` on Bypass, text round trip |
| State | ABI tests | the canonical core document; invalid, truncated, oversized, wrong-kind documents refused without change; live load keeps the history; restore against pending edits ordered by generation |
| Process lifecycle; in-place, separate and aliased buffers; block sizes 1 to beyond the prepared maximum | ABI tests | bit-identical to `mut_core::Engine` for the same canonical events, neutral and worst stack with dense sample-offset automation |
| Events: same-sample order, `time == frames`, zero-frame flush, over-cap and malformed lists | ABI tests | as ADR 0005; rejected as a whole |
| Two simultaneous instances; NaN and huge input | ABI tests | isolated; sanitized |
| Allocation guard on the real callbacks | ABI tests | 0 allocations and 0 frees in `process`, `flush` and `reset` with dense automation, the worst stack, feedback and telemetry on (the one exception, a block refused because the host broke the port contract, is asserted to be seen by the guard: ADR 0005) |
| Editor edits as host gestures; editor patch load; ordering against restores | editor-path tests | begin / value / end exactly once; a load is one mailbox post plus `rescan(VALUES)` and `mark_dirty` on the main thread; no port method calls the host, the wake-ups come from `frame_done` |
| X11 parent handle | unit test `an_x11_handle_wider_than_a_window_id_is_refused_not_truncated` | a handle wider than 32 bits is refused |
| GUI in a test host | `mut09_clap_gui` | attach, show, resize, clipped parent, a gesture held through `gui.destroy` reported as begin, value, end from the allowed thread, timer unregistered; bounded pump under a watchdog |

The adapter's author broke the adapter in 47 ways, one at a time; all 47 are caught by these tests (four first
survived: one equivalent, three got new tests).

## MUT-10 — VST3 (`crates/vst3`)

`mut10_vst3_abi` (23 tests) loads the built library through its real `GetPluginFactory` with `libloading`;
`mut10_vst3_gui` (1 test) embeds the `IPlugView`.

| Requirement | Covered by | Result |
|---|---|---|
| Real factory; component and controller; class IDs | ABI tests | two classes with the IDs of ADR 0001, `Fx` sub-categories, connected through `IConnectionPoint` |
| Layouts, 32-bit only | ABI tests | mono → mono and stereo → stereo accepted, others and 64-bit refused |
| Parameter queues and sample offsets | ABI tests | merged by offset then ID, later duplicate wins; bit-identical to the engine with dense queues; `sampleOffset == numSamples` equals offset 0 of the next call |
| Flush | ABI tests | `numSamples == 0`, including the host's "activate, process 0, deactivate" sequence |
| State, including live loads | ABI tests | component and controller streams round-trip; invalid streams refused without change; a load while processing keeps the history; no torn state under four threads (200 runs, 100 of them on one core) |
| Silence flags, tail, latency | ABI tests | flags only for all-zero channels of a quiet engine; 2048 and 268 288 constant |
| COM ownership | ABI tests | reference counts return to zero; no handler leaked |
| Parity and allocator | ABI tests | bit-identical to the engine (no tolerance needed: every normalized value reached the engine as the intended plain value); 0 allocations and 0 frees in `process` |
| GUI | `mut10_vst3_gui` | attach, remove, resize, clipped parent, close during a held gesture (the X11 regression), host called only from the allowed thread, run-loop timer unregistered |

42 deliberate breakages by the adapter's author: 40 caught, 2 equivalent (publishing guard after a rejected set
that publishes nothing new; re-applying an identical patch at activation).

## MUT-08 — Editor (`crates/editor`)

`mut08_editor` (27 tests) drives the real `EditorUi` through `egui_kittest` with real pointer, wheel, keyboard and
text input against a loopback port fed by the production engine; 29 unit tests (28 on Windows) cover the spectrogram history, the window helper that pins the GL libraries, the
transfer view, the preset library and the port; `mut08_editor_open` (2 tests) covers refusal.

| Requirement | Result |
|---|---|
| Real interaction | drags, wheel, arrow keys and typed values give exact well-formed gesture streams; double-click resets; a refused begin sends nothing; a restore during a drag abandons it |
| Presets | previous, next and selection issue exactly one atomic `load_patch`, none while a drag is open; user preset save, load and import; an invalid file leaves the patch untouched |
| Transfer and mask accurate | the drawn curves equal `mut_core`'s own `warp_hz` and route weights at sampled points; out-of-band regions are marked as dropped; the mask is the engine's own gains and is drawn only when Erosion is on |
| Real telemetry and gaps | frames from the production engine appear in the history; a skipped frame index is drawn as a gap and counted; a full ring's drops are shown; a stopped publish counter shows "audio not running"; silence shows silence |
| GUI open versus closed, identical audio | telemetry is read-only on the audio side (`mut06_realtime`); both adapters' parity tests run with the ring attached and enabled |
| Native lifecycle, clipped parent, held gesture, host thread | the two embedding tests above, also on one CPU core (`taskset -c 0`) |
| Layout at minimum, default and 2× | widget rectangles asserted at 780×520, 1100×700 and 2 pixels per point; every parameter reachable |
| Refusal without graphics | an unsupported parent is refused before the window system is touched; a failed open on a nonexistent X11 parent returns an error and leaves the process alive (this crashed before the fix described in ADR 0005) |
| Generic UI without graphics | both formats expose all 19 parameters with text; seen in rawDAWg's generic parameter page |

41 deliberate breakages by the editor's author: 40 caught, 1 equivalent.

**Screenshots** (real windows, captured from the X server; software OpenGL), in [screenshots/](screenshots/):

| File | What it shows |
|---|---|
| `editor-1100x700-alien-orchestra-chord.png` | default size, all six operators on, nothing clipped; six routes with weights and dropped regions in the transfer view; the engine's erosion gains |
| `editor-780x520-hollow-signal-voice.png` | minimum size, two columns, idle controls dimmed with their reasons, the rest scrolls |
| `editor-780x520-at-200-percent-shattered-glass-guitar.png` | 2× scale, crisp; two legend lines shortened with an ellipsis |
| `editor-1100x700-at-150-percent-mirror-world-chirp.png` | a rising chirp in the input and its mirrored, falling trace in the wet frame, ending where the map drops it |
| `editor-1100x700-reference-drums-gap-then-audio-stopped.png` | a real 12-frame gap drawn as a marked column; "Audio not running" after the engine stopped |
| `rawdawg-<fmt>-7-editor-playing.png` | the editor embedded by rawDAWg while the host plays through the plugin ([rawdawg.md](rawdawg.md)) |

The pinned crates cannot render offscreen (`egui_kittest`'s image output needs `wgpu`, which is not a dependency),
so the screenshots are captures of the embedded window, produced by
`LIBGL_ALWAYS_SOFTWARE=1 cargo run -p mutation-editor --example mut08_screenshots -- docs/verification/screenshots`.
No screenshot was taken on Windows or with a hardware GPU driver.

## MUT-13 — Build, package, release machinery

| Item | Linux x86_64 (this machine) | Windows x64 |
|---|---|---|
| `cargo fmt`, `cargo clippy -D warnings` | pass (locally and in CI) | MSVC: pass in CI; clippy for `x86_64-pc-windows-gnu` passes locally |
| All tests | 300 passed, display required (locally and in CI) | MSVC: 298 passed in CI, Win32 embedding included, display required; 298 passed locally as MinGW executables on Windows 11 |
| Release build | pass (locally and in CI) | MSVC: pass in CI; MinGW cross-build passes locally |
| Package, exact payload, checksums | `dist/mutation-0.1.0-linux-x86_64`, `sha256sum -c` passes | MSVC: packaged and `sha256sum -c` passes in CI (artifact `mutation-windows-x86_64`, not downloaded); locally `dist/mutation-0.1.0-windows-x86_64` built with MinGW (imports only system DLLs), **not the MSVC artifact** |
| ABI smoke on the package | pass: both formats bit-identical to the engine, mono and stereo | MSVC: pass in CI on the unpacked package, both formats bit-identical to the engine; pass locally for the MinGW package |
| Install to per-user folders | tested into scratch folders: installs, refuses to overwrite without `--force` (exit 1) | **NOT RUN** |
| Licences, sources, pins, notices | `cargo deny check licenses sources` passes; every requirement pinned, 263 packages from crates.io, actions pinned by commit; `THIRD-PARTY-NOTICES.md` equals a fresh `cargo about` run | same lock file |
| Release-script negative tests | 68 tests pass (locally and in CI): wrong version, wrong CI commit, failed or missing checks, changed external dependency graph, missing, extra or invalid payload, corrupted checksum, locale and encoding | MSVC: the same 68 pass in CI, on the real package |
| CI workflow | green on pull request 1 ([run 51297380715](https://github.com/rawdawg-audio/mutation/actions/runs/51297380715)); the three runs before it failed in the Windows job for the reasons listed in `PROGRESS.md` | green in the same run |
| Release workflow | written; a manual dispatch is a dry run by default; **never run, not even as a dry run** | same |

Packages are unsigned and say so in `INSTALL.txt`.

## Validators

| Validator | Result | How to run |
|---|---|---|
| clap-validator | **NOT RUN**: not on the machine; downloading and running a third-party binary needs the owner's approval | `clap-validator validate dist/mutation-0.1.0-linux-x86_64/Mutation.clap` |
| pluginval | **NOT RUN**: same reason | `LIBGL_ALWAYS_SOFTWARE=1 pluginval --strictness-level 10 --validate-in-process --validate dist/mutation-0.1.0-linux-x86_64/Mutation.vst3` |
| Steinberg `validator` (VST3 SDK) | **NOT RUN**: needs the SDK built from source | `git clone --recursive https://github.com/steinbergmedia/vst3sdk && cmake -B build vst3sdk && cmake --build build --target validator`, then `validator dist/…/Mutation.vst3` |

A validator is not a host and a host is not a validator. Neither replaces the other, and neither replaces the ABI
tests.

## Hosts

| Host | Result |
|---|---|
| rawDAWg `f7c2b1a`, Linux, both formats | scan, insert, play, save, reopen, state recall, editor, host bypass: pass. Offline export with the insert and latency compensation measured: not possible on this host build. Details in [rawdawg.md](rawdawg.md) and [rawdawg-host-findings.md](rawdawg-host-findings.md) |
| rawDAWg on Windows | **NOT RUN** |
| An independent CLAP or VST3 host | **NOT RUN**: none installed |

## Mutations of the review fixes (2026-12-23)

The fixes that followed the code review were broken again, one at a time, in a scratch copy of the tree; the test
named failed each time and passed on the unbroken copy.

| Defect put back | Test that failed |
|---|---|
| a bare number for a percent parameter is not divided by 100 | `params::tests::typed_values_mean_what_the_display_shows` |
| the sign of an exponent is not read (`1e-1`) | the same |
| `kHz` is not scaled | the same |
| the CLAP adapter truncates a wide X11 handle | `an_x11_handle_wider_than_a_window_id_is_refused_not_truncated` |
| the GL pinning helper is not stopped when dropped | `window::pin::tests::the_helper_ends_when_the_creation_it_brackets_unwinds` |
| the CLAP port wakes the host from inside `begin`/`end` | `mut09_clap_editor_path::an_editor_edit_wakes_a_sleeping_plugin_and_survives_a_rejected_event_set` |

## Reproducing on this kind of machine

```bash
# Linux tests with the display required (WSLg provides DISPLAY=:0; there is no xvfb-run on this machine).
DISPLAY=:0 MUT_REQUIRE_DISPLAY=1 LIBGL_ALWAYS_SOFTWARE=1 cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log
python3 scripts/check_test_inventory.py --require-display test.log
# The embedding tests on one core (the race the siblings' CI found).
taskset -c 0 cargo test -p mutation-clap --test mut09_clap_gui && taskset -c 0 cargo test -p mutation-vst3 --test mut10_vst3_gui
# The whole suite as Windows (MinGW) executables through WSL interop.
bash scripts/windows_gnu_tests.sh
# Package and smoke.
cargo xtask package && cargo xtask abi-smoke --package dist/mutation-0.1.0-linux-x86_64 --expect-version 0.1.0
```

On a headless Ubuntu with `xvfb` installed the first line is
`MUT_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --workspace --locked --no-fail-fast`, which is what CI runs.
