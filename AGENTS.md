# Mutation — instructions for coding agents

This file is the single source of instructions for AI coding agents working in this repository
(Claude Code reads it through `CLAUDE.md`). Human contributors: see `CONTRIBUTING.md`.

## Product identity

- Product name and display brand: **Mutation**, an experimental spectral transformation effect:
  it takes existing audio apart into short-time spectra, reshapes their magnitude, frequency and
  phase structure, and reconstructs audio. Distributed as **CLAP** and **VST3** for
  **Windows x64** and **Ubuntu x86_64**.
- Repository `rawdawg-audio/mutation`; packages `mutation-<version>-<linux|windows>-x86_64`;
  plugin files `Mutation.clap` and `Mutation.vst3`; preset files end in `.mutationpreset`.
- Stable identities (ADR 0001; changing any of them breaks saved sessions): CLAP ID
  `com.leo-aa88.mutation`, the two VST3 class IDs in `crates/core/src/lib.rs`
  (`VST3_PROCESSOR_CID`, `VST3_CONTROLLER_CID`), vendor `leo-aa88`, the 19 parameter IDs
  (100…118) and keys in `crates/core/src/params.rs`, state document `mutation-state` version 1,
  preset document `mutation-preset` version 1.
- The name, the vendor string, the CLAP ID, the class IDs and the licence expression
  (`AGPL-3.0-or-later` against the AGPL v3 text in `LICENSE`) are implemented as the TDD
  proposes and are the owner's to confirm. Do not change them, `LICENSE`, or the legal publisher
  identity on your own.

## Boundaries

- **Event Horizon** (<https://github.com/rawdawg-audio/event-horizon>) is the sibling effect
  whose effect-adapter conventions (audio in and out, `realfft`) this project follows.
  **Attractor** (<https://github.com/rawdawg-audio/attractor>) and **Mandelbrot**
  (<https://github.com/rawdawg-audio/mandelbrot>) are sibling instruments; Attractor's
  thread transport, editor embedding, test host window, tools, CI and release machinery are the
  newest of the three and are what this project adapts (same owner, same licence). **rawDAWg**
  (<https://github.com/rawdawg-audio/rawDAWg>) is a reference **host**. None of them is a
  dependency, runtime, package or distribution vehicle of Mutation.
- Never change any of those repositories. Treat local checkouts as read-only. Run rawDAWg only
  with its configuration, data and plugin folders redirected to a scratch directory, on copies
  of projects.
- Never copy rawDAWg code or reuse its IDs. Infrastructure adapted from the siblings is listed in
  ADR 0001 with the commit it was read at; keep that list current whenever another file is
  adapted.
- Never special-case a host in the plugin. A host defect gets a minimal standard-plugin
  reproduction in `docs/verification/rawdawg-host-findings.md`; development continues.
- Verify host behaviour by running the host; do not assume documented features work, and do not
  assume that what a sibling's verification found about a host is still true.

## Mission

Build Mutation as `Mutation-TDD.md` describes it: a real, finished effect, not a plan, scaffold,
demo, mockup or generic parameter panel. It transforms input audio; it never makes sound out of
silence.

- One fixed STFT (N = 2048, H = 512, periodic square-root Hann) with verified reconstruction and
  a fixed latency of 2048 frames; six operators in one fixed order: **Warp** (Bend, Translate,
  Mirror) → **Replication** → **Diffusion** → **Erosion** → **Phase Mutation** → bounded
  **Feedback** → transient-protect blend → overlap-add → wet gain and ceiling → aligned
  dry/wet/bypass.
- Out of scope for 0.1 and not to be added behind flags (TDD §1): sidechain or vocoder,
  frequency grids or microtonal quantization, spectral freeze, variable FFT size or latency, a
  user-editable graph, convolution, scripting, synthesis without input, MIDI, MPE, tempo sync,
  external assets, other formats or platforms.
- Stack: native Rust; `clack` (CLAP), `vst3` bindings, `baseview` + `egui-baseview` + `egui`
  (editor), `realfft`, `serde`/`serde_json`. Libraries are infrastructure only; the STFT
  timeline, phase handling and operators are implemented here. No plugin framework, no external
  spectral engine.
- Windows and Ubuntu are built and tested together, never one after the other.

## Where things are

| Path | What it holds |
|---|---|
| `Mutation-TDD.md` | The design and acceptance contract (MUT-01 … MUT-15). **Authoritative.** |
| `docs/IMPLEMENTATION_PLAN.md` | The slices the work is built in, each with scope, invariants, failure model, accepted limitations, verification |
| `docs/adr/0001-*.md` | Scope, boundaries, identities, dependencies, licence, reference SHAs, provenance of adapted files |
| `docs/adr/0002-*.md` | Invariants, failure model, accepted limitations, verification layers |
| `docs/adr/0003-*.md` | STFT timeline and phase handling: the exact formulas, peak grouping and matching, lobe placement (with a proposed TDD amendment), measured limits |
| `docs/adr/0004-*.md` | Operators and bounds: each operator's formula, the norm proof, the feedback tail, the ceiling |
| `docs/adr/0005-*.md` | State, thread and ABI contract: event admission, offsets, state documents, who owns what |
| `docs/USER_GUIDE.md` | User-facing help; update it with every user-visible change |
| `PROGRESS.md` | Current state, last gate run, open gates, owner decisions, next action. Read it first. |
| `docs/verification/` | Evidence: `README.md` (gate table), `acceptance.md`, `hosts-and-validators.md`, `rawdawg.md`, `rawdawg-host-findings.md`, `bench.md`, `mutation.md`, `listening-manifest.md`, `logs/`, `screenshots/` |

Code (Cargo workspace, toolchain pinned in `rust-toolchain.toml`, every dependency pinned with `=`):

| Crate | Role |
|---|---|
| `crates/core` (`mut_core`) | Everything format-independent: parameter schema (`params.rs`), the STFT (`spectral/stft.rs`), phase and peaks (`spectral/phase.rs`), the warp maps and mode fade (`spectral/warp.rs`), the fused Warp/Replication route scatter (`spectral/replicate.rs`), `spectral/diffusion.rs`, the Erosion and Phase pattern (`spectral/erosion.rs`), `spectral/feedback.rs`, `spectral/transient.rs`, display pooling (`spectral/telemetry.rs`), the streaming engine (`engine.rs`), timed events (`events.rs`), state and presets (`state.rs`, `presets.rs`), thread transport (`rt.rs`), measurement and synthetic stimuli (`analysis.rs`). `#![forbid(unsafe_code)]`. Acceptance tests `tests/mut01_*` … `mut07_*`, `mut12_*`; `tests/common/mod.rs` holds the independent reference (direct DFT, literal operator formulas). |
| `crates/editor` (`mut_editor`) | The shared egui editor (`ui.rs`), the `HostPort` trait the adapters implement (`port.rs`), preset files (`library.rs`), the spectrogram history (`spectrogram.rs`), the transfer view (`transfer.rs`), painters (`views.rs`), the embedded window (`window.rs`). `tests/mut08_editor.rs` drives it with real pointer and keyboard input through `egui_kittest`; `tests/mut08_editor_open.rs` checks that a failed open leaves the process alive; `examples/mut08_screenshots.rs` captures the embedded window. |
| `crates/clap` | The CLAP adapter (`lib.rs`; host buffers by address in `buffers.rs`). `tests/mut09_clap_abi.rs` loads the built library through `clap_entry`; `tests/mut09_clap_editor_path.rs` drives editor edits and patch loads through the adapter; `tests/mut09_clap_gui.rs` embeds the editor in a real X11/Win32 window. |
| `crates/vst3` | The VST3 adapter (processor, controller, view). `tests/mut10_vst3_abi.rs`, `tests/mut10_vst3_gui.rs`. |
| `test-support/` | A counting allocator (`alloc_guard.rs`) and a native test host window (`host_window.rs`), included by tests with `#[path]`. |
| `xtask` | `render`, `listen`, `bench`, `soak`, `package`, `install`, `abi-smoke` |
| `scripts/` | `release/` (the release workflow's logic as scripts), `check_pins.py` and `check_test_inventory.py` (CI gates), `test_release_scripts.py` (their negative cases), `mutation_check.py`, `scrub_evidence.py`, `windows_gnu_tests.sh`, `rawdawg_journey.py`, `rawdawg_drive.py` |

`PROGRESS.md` says which of these exist today. A path listed here that is not in the tree yet is
planned work, not finished work.

## How to work

1. **Orient.** Read `PROGRESS.md`, the relevant part of the TDD and the ADRs, the branch and the
   working tree. Read the actual dependency APIs (in `~/.cargo/registry`) and the actual sibling
   file you adapt before coding against them.
2. **Plan nontrivial features before implementing them.** A plan entry or an ADR defines the
   **scope**, the **invariants**, the **failure model**, the **accepted limitations** and the
   **verification criteria**. Reviews judge findings against these: a counter-example to an
   invariant or the failure model is a defect; a scenario listed as an accepted limitation is
   not.
3. **Work in small vertical slices** (TDD §14): implement the behaviour in `crates/core`, test
   it on the production engine against the independent reference, expose it through the one
   parameter and state implementation, reach it from the editor and both adapters, update the
   user guide and the evidence, then move on. Prove reconstruction and the sound before
   polishing graphics: render dry/wet WAVs with the production engine early and measure them.
4. **Keep the records.** `PROGRESS.md` holds facts only: state, exact commands with exit
   statuses, open gates, blockers and the next action. Update it and `docs/verification/` as you
   go. Record decisions as ADRs.
5. **Do not stop at a plan.** Implement, and continue while time and context allow. Before your
   context runs out, write the exact status and the next concrete action to `PROGRESS.md`.
6. **Ask the owner** only for irreversible or product-level decisions; continue independent work
   meanwhile.

Requirements are not negotiable by implementation convenience:

- Do not silently remove or weaken a requirement, a threshold or a test, hide degraded quality,
  or redefine "done".
- Preserve `Mutation-TDD.md`. To change it, propose an explicit amendment with measured evidence
  (and an ADR when it is a decision); do not rewrite requirements to fit the code. Proposed
  amendments so far are listed in `PROGRESS.md` under "Owner decisions".
- **Do not "improve" an operator formula or a TDD constant on your own**: N, H, the window, the
  latency, the warp maps, the replication weights, the diffusion kernel and its `i^(o·j)`
  rotation, the mask and phase patterns, the feedback recurrence and its 0.96 cap, the 512-frame
  clear, the detector constants, the ceiling, the smoothing times. A measured shortcoming goes
  into ADR 0003 or 0004 as a proposed amendment for the owner; the code changes only after the
  owner approves (the one exception already taken, lobe placement, is recorded there with its
  measurement and is the owner's to confirm or reverse).

Dependencies:

- crates.io only, pinned exactly in `Cargo.toml` with `Cargo.lock` committed; no Git
  dependencies. After adding or replacing a crate run `cargo deny check licenses sources` and
  regenerate the notices (`cargo about generate about.hbs -o THIRD-PARTY-NOTICES.md`).
- No copyleft or commercially restricted dependency without owner review.

## Engineering rules

Audio path (`Engine::process` and everything it calls, and the adapters' process callbacks):

- No heap allocation **or deallocation**, mutex acquisition (not even `try_lock`), spin-wait,
  blocking, file or network I/O, formatting or logging, thread creation, or panic.
  `mut06_realtime` and the adapters' ABI tests run it under a counting allocator.
- **The timeline is per sample.** Events take effect at their sample offset (an offset equal to
  the block length is the next block's first sample). Continuous parameters are smoothed per
  sample; Mix, Wet Gain, Bypass and the pattern clock act per sample; the spectral controls are
  read from their smoothers when an analysis frame completes (every 512 samples of the absolute
  stream, never of the block). Output never depends on how the host partitions blocks
  (`mut05_timeline`).
- **Latency is 2048 frames, always**, in both formats, whatever the patch, Mix or Bypass
  (`mut_core::LATENCY_FRAMES`). Dry, wet and bypass are aligned to it. Mix = 0 and full Bypass
  return the admitted input bit for bit, 2048 frames late.
- **Admission is all-or-nothing.** `Engine::process` and `Engine::flush` reject a whole event
  set that has more than 4096 entries, a decreasing offset, an offset beyond the block length
  or a non-finite value: none of it is applied, `rejected_event_sets` counts it, audio continues
  with the previous patch. An unknown parameter ID is well-formed: ignored and counted.
- **A zero-frame call is a parameter flush only:** targets move, no time passes.
- **Neutral is exact.** When an operator's amount is exactly zero its stage is the identity bit
  for bit, and with every operator neutral the wet frame is the analysis frame. Smoothers end
  on the exact target (`1e-8 · max(1, range)` snap), so a control returned to zero gets there.
- **The feedback bound is a proof, keep it true.** Every scatter, interpolation and branch
  weight is non-negative and each source's weights sum to at most one; gains are at most one;
  phases are unit rotations; `G ≤ 0.96`. Then `B(Y_j) ≤ (1−G)·B(M_j) + G·B(Y_{j−1})` for the
  absolute half-spectrum norm `B`. Anything that breaks one of those premises is out of
  contract until reviewed (ADR 0004). The bound is on the frame norm, not on loudness or sample
  peaks; the wet ceiling (0.99) handles peaks.
- **Nothing folds.** Content mapped below DC or above Nyquist is dropped. Transformed
  contributions never land on the DC and Nyquist bins, which stay real.
- **The tail is finite.** After 512 completely silent analysis frames the feedback memory is
  cleared to exact zero; the reported tail is `512·H + 3·N` frames for every patch;
  `Engine::is_quiet()` is true only when the input history, the overlap, the feedback memory and
  the dry delay are all exactly zero; `Engine::is_at_rest()` adds that nothing is still in
  motion (no smoother, no Warp mode fade, no seed glide). An adapter may flag silence only when
  quiet and may let the host stop calling (CLAP `SLEEP`) only when at rest.
- Everything is prepared off the audio thread and handed over through `crates/core/src/rt.rs`.
  Never hand a mutex to the audio thread, and never let it drop the last reference to anything.

One implementation:

- Parameters, their ranges and text, state and presets, and the DSP exist once, in
  `crates/core`. The adapters translate protocol events into `mut_core::TimedEvent`s with plain
  values; the editor talks to them only through `HostPort`. Audio through the CLAP and VST3
  entry points must match the engine bit for bit for the same canonical events (`mut09_*`,
  `mut10_*`, `cargo xtask abi-smoke`).
- State and preset documents are validated as a whole and rejected as a whole; a rejected
  document leaves the current patch untouched (`mut07_state`). Version 1 rejects unknown,
  missing and duplicate keys, out-of-range values, and fractional values of discrete
  parameters; nothing is clamped or rounded on load.
- **Loading a state on a running engine keeps the history:** the delay, the overlap, the phases
  and the feedback memory continue, controls glide to the restored values with their usual
  transitions. Reset is a separate operation and does not change the patch.
- Every `unsafe` block has a `SAFETY:` comment stating its invariants
  (`undocumented_unsafe_blocks` is denied). `crates/core` has none.

Editor:

- Dark only. The input and output spectrograms are drawn from frames the audio thread published
  (pooled real coefficient magnitudes of the production engine, the output being the wet frame
  before overlap-add, wet gain and ceiling); the transfer curve from `mut_core`'s own warp map;
  the mask from the engine's own erosion gains; the meters from real engine telemetry. Never a
  simulation presented as live, never a spectrum drawn across a gap of dropped frames.
- Controls that do nothing in the current state say why (Shape in Mirror, Pivot in Translate,
  secondary controls of an operator at zero).
- Edits reach the host as begin/set/end gestures, exactly once per gesture; host automation and
  state restores update the editor without feedback loops. Opening, closing or starving the
  editor never changes the audio.
- Embedded only (X11 including XWayland, Win32). It needs a working OpenGL driver; without one
  it must refuse to open cleanly and leave audio, parameters and state working (ADR 0002).

## Checks

Run these continuously, and all of them before every commit (CI runs the same on Ubuntu 22.04
and Windows 2022):

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings   # Windows code, checked from Linux (needs a MinGW-w64 linker)
cargo test --workspace --locked --no-fail-fast    # embedding tests need a display; headless Ubuntu: MUT_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --workspace --locked --no-fail-fast
cargo build --workspace --release --locked
cargo deny check licenses sources
cargo xtask package
cargo xtask abi-smoke --package "dist/<package>" --expect-version <workspace version>
python3 scripts/test_release_scripts.py
```

When the change touches them: `python3 scripts/mutation_check.py`, `cargo xtask bench --seconds
10 --out docs/verification/bench.md`, `cargo xtask soak --minutes 30`, `cargo xtask listen --out
artifacts/listening --manifest docs/verification/listening-manifest.md`, and the validators
(`clap-validator`, `pluginval`, the VST3 SDK validator; commands in
`docs/verification/hosts-and-validators.md`).

## Tests and evidence

- Tests exercise real behaviour: the production engine, the real exported entry points loaded
  from the built library, the real editor driven by input events. No hard-coded success, fake
  sample buffers, skipped assertions, or mocks presented as working features.
- The numerical tests use an **independent** reference (`crates/core/tests/common`): a direct
  O(N²) DFT, the streaming overlap-add written from the TDD's formulas, and the operators in
  their most literal form. Never compare a function with itself.
- Tests that need a display print `NOT RUN` and return when there is none; with
  `MUT_REQUIRE_DISPLAY` set (CI) a missing display is a failure. Never turn that into a pass.
- **Mutation-check new tests:** break the behaviour on purpose and confirm the test fails, then
  restore it. Add engine mutations to `scripts/mutation_check.py` (FFT scale, window, latency,
  phase wrap, a dropped branch, a folded frequency, a diffusion weight, a leaking mask, the
  feedback bound or tail, the transient blend, bypass alignment, an event moved to the block
  boundary, state validation, the allocation guard, the ABI gate). A test that survives its
  mutation is not evidence.
- **Never fabricate evidence.** If the environment cannot run a display, real audio devices,
  Windows, real hosts, validators or listening, run what is available, mark the rest `BLOCKED`
  or `NOT RUN` in `PROGRESS.md` with the command that would run it, and continue with
  independent work. Never present a validator as a host pass, a cross-build as an MSVC pass, a
  software-GL run as a GPU run, a rendered file or a spectrum as a listening result, or a dry
  run as a release. Statements about how Mutation sounds are measurements or hypotheses until
  the owner has listened and said so (MUT-15).

## Definition of done

- A **feature** is complete only when it is reachable from the editor and from host automation
  in both formats, behaves as the TDD specifies, handles failures, survives save and reload, and
  its tests and evidence pass.
- A **release gate** is passed only when it was exercised. Blocked gates may allow independent
  later work, but they stay open in `PROGRESS.md`.
- Report what passed, what failed, what was not run and what remains. No vague completion
  percentages, and no TODOs presented as finished functionality. While any mandatory gate is
  open, say plainly that the plugin is not release-ready.

## Git, GitHub and safety

- Preserve user work. Never reset, force-push, rewrite pushed history, or delete user files.
- **Commits:** only when the owner asks. Write the summary as what changed and the body as the
  why; add the attribution trailer your tool requires. Work on a branch, not on `main`.
- **Pushes, tags, releases, repository settings:** not authorized in this repository. Do not
  push, open pull requests, push a `v*` tag, run the Release workflow (not even its dry run) or
  change settings unless the owner asked for exactly that. An authorization given for
  Attractor, Mandelbrot, Event Horizon or rawDAWg does not apply here.
- Never access secrets, publish packages, run elevated commands, or install anything system-wide
  without permission. Do not run downloaded third-party binaries on the owner's machine without
  asking. `cargo xtask install` is run only when the owner asks, or into a scratch directory.

## Known pitfalls

- **`HostPort` implementations only queue.** A host may call straight back into the plugin from
  its own callback (`getState` from `endEdit`); host calls made from the editor's thread belong
  in `HostPort::frame_done`.
- **"Quiet" is a promise.** `Engine::is_quiet` (CLAP `SLEEP`, VST3 silence flags) lets a host
  stop calling `process`. A new buffer that can hold sound after the input stops has to be part
  of that test. Rounding residue is real sound to this test: after the input stops, the frames
  that still contain it reconstruct values around 1e-16 for one more window before the output
  is exact zero.
- **The dry ring is the analysis history.** One `N`-sample ring per channel is both the dry
  delay and the frame the STFT reads; changing its length changes the latency.
- **Frame-rate state must advance every frame**, heard or not: the Warp mode fade, the pattern
  (seed glide), the detector envelope. Skipping a frame "because nothing is active" makes the
  output depend on history in ways the partition and replay tests will catch.
- **Editor edits and state restores race.** Edits carry the restore generation they were made in
  (`EditEvent::epoch`); keep that in mind when touching the edit queue, `load`/`setState` or the
  mailbox.
- **Who writes the value the host reads back.** `SharedParams` is written by the editor's
  thread, the main thread (restores) and the audio thread. The order rules are in ADR 0005.
- **Synthetic input in tests** (XTEST, `mut10_vst3_gui`, `scripts/rawdawg_drive.py`): wait for
  the server's answer after every fake event (`check()` / `XSync`). A release that is still in
  the socket when the connection closes is lost, and the button stays down for every X client
  on the machine until something releases it.
- **Stale plugin binaries in tests.** The ABI and embedding tests load the library that sits
  next to the test executable (`target/<profile>/deps/`). `target/<profile>/` itself is only
  refreshed by `cargo build` and may be stale.
- **WSL (the development machine).** WSL2 with WSLg, no sound card, no `xvfb-run` installed. Its
  D3D12 OpenGL driver crashes intermittently when GL contexts are created and destroyed (in the
  driver, not in the plugin): run GUI tests and `pluginval` there with
  `LIBGL_ALWAYS_SOFTWARE=1`. Windows test executables cross-built for `x86_64-pc-windows-gnu`
  run natively through WSL interop; that is not an MSVC build.
- **A clipped editor on Windows.** When the host's window is smaller than the editor,
  `baseview`'s `WM_PAINT` handler leaves the clipped part invalid and Windows floods the message
  loop with paint requests that starve the frame timer. The editor validates its whole window in
  every frame (`crates/editor/src/window.rs`, `paint`); keep that call.
- **A failed editor open must still pin the GL libraries.** When window creation fails after the
  GL stack was loaded (a parent window that does not exist), the toolkit unloads it again with
  per-thread destructors still registered and the process dies at the next thread exit.
  `window.rs` pins what appears *during* creation (`pin::Watch`); pinning after the failure is
  too late. `mut08_editor_open` guards it.
- **The embedding tests share one pointer.** `mut09_clap_gui`, `mut10_vst3_gui` and the rawDAWg
  journey press real buttons through XTEST on the shared desktop: do not run two of them at once.
- **The mutation check rewrites source files.** Run `scripts/mutation_check.py` in a copy of the
  tree with its own `target/`, never in a tree someone is building in.
- **Closing the editor is not synchronous on X11 by itself.** `baseview` may return from the
  close before the editor's thread has dropped the editor. `EditorWindow::close` waits for that
  (bounded); an adapter must not change who calls the host for an editor that is closing. The
  race shows on one CPU core: `taskset -c 0` on the embedding tests, which CI runs.
- **The test host's message pump is bounded** (`test-support/host_window.rs`, `PUMP_LIMIT`) and
  the embedding tests run under a watchdog. A wait that cannot time out is a job that hangs for
  its whole timeout.
- **GPU-less Windows machines** (GitHub's runners) offer no usable OpenGL: the editor refuses to
  open there. CI places Mesa's software OpenGL next to the test executables for the embedding
  tests only.
- **GL libraries are pinned on Linux.** After the first editor window, the libraries its GL
  context loaded stay loaded (`RTLD_NODELETE`); unloading them crashes the host on the next
  thread exit.
- **Windows-only lints.** Integer types of the bindings differ per platform, so clippy can pass
  on Linux and fail on Windows: run it for the Windows target too.
- **Evidence files carry no local paths.** Logs kept under `docs/verification/` are passed
  through `python3 scripts/scrub_evidence.py` before they are committed (`--check` fails if one
  still names this machine's directories); the tools print paths relative to the repository.
- **Typed values mean what is shown.** `ParamDesc::parse_plain` reads a bare number for a
  percent-displayed parameter as a percentage (`30` is 0.30, so `0.3` is 0.3 %), accepts `k`/`kHz`
  for frequencies and refuses any other foreign suffix. Hosts and the editor both go through it.
- **Scripts name their text encoding.** Every Python script opens files and pipes with
  `encoding="utf-8"`; CI sets `PYTHONUTF8=1`. A script that leaves it to the locale fails on a
  Windows runner.
- **Exact floats.** `serde_json` needs the `float_roundtrip` feature for state to round-trip
  exactly. Parameters are stored in plain units everywhere; discrete parameters are written as
  integers.
- **`egui-baseview`** needs its `tracing` feature to compile. `rustfmt.toml` sets a width of 140.
- **rawDAWg**: what the siblings' verification found (offline export without third-party
  plugins, linear display of CLAP values) are historical findings about another revision.
  Recheck the current host before repeating any of them
  (`docs/verification/rawdawg-host-findings.md`).
