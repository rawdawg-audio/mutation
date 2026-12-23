# Mutation — progress and evidence log

The implementation is on `main`: the owner merged pull request 1 (branch `mutation-0.1`) on 2026-12-23 as merge
commit `355cf62`. **Nothing is tagged, released or installed.** Last updated 2026-12-23.
Contract: [Mutation-TDD.md](Mutation-TDD.md). Plan: [docs/IMPLEMENTATION_PLAN.md](docs/IMPLEMENTATION_PLAN.md).
Decisions: [docs/adr/](docs/adr/). Evidence: [docs/verification/](docs/verification/README.md).

Status words: **DONE** (implemented and verified by the command shown), **PARTIAL**, **BLOCKED** (cannot run here;
reason given), **NOT RUN** (could be run with something this machine lacks). Nothing is DONE without a command that
was actually run on this machine.

**In one sentence:** the effect exists in full (engine, editor, CLAP and VST3 adapters, tools, CI and release
files), it is **build-ready on Linux and Windows** (CI is green on Ubuntu 22.04 and on Windows 2022 with MSVC),
and it is **not release-ready**: nobody has listened to it, no format validator was run, the release workflow has
never run, and the host journey is partial.

## Boundary

* Local checkout of the proposed repository `rawdawg-audio/mutation` only. No remote was created or written.
* The siblings were read, never changed: Event Horizon `f45c0a2`, Attractor `837240d`, Mandelbrot `039e02a`
  (ADR 0001 lists what was adapted from which file). rawDAWg was read at `7fd8cf3` at the start and **run** at
  `f7c2b1a` (its existing release binary, with a scratch home; nothing in it was changed, built or committed).
* No tool was downloaded, nothing was installed system-wide or into the owner's profile. `cargo xtask install` was
  run into scratch folders only. Test executables built here were run on the owner's Windows through WSL interop,
  as the siblings' scripts do; they opened test windows on that desktop and wrote nothing outside the build tree.

## Slices

| Slice | State | Evidence |
|---|---|---|
| 1. MUT-00 baseline: workspace, toolchain pin, lints, `AGENTS.md`, `CLAUDE.md`, ADRs, editor/adapter contract | DONE | `cargo build --workspace`; ADR 0001–0005 |
| 2. MUT-01 streaming STFT, latency, dry/mix/bypass | DONE | `mut01_stft` (10) |
| 3. MUT-02 phase tracking, Warp (Bend, Translate, Mirror), Replication | DONE, with one proposed TDD amendment | `mut02_remap` (11); ADR 0003 |
| 4. MUT-03/04 Diffusion, Erosion, Phase, Feedback, Protect, output stage, factory presets | DONE | `mut03_operators` (13), `mut04_gain_transients` (9); ADR 0004 |
| 5. MUT-05/06/07 events, real time, state, presets, CLI | DONE | `mut05_timeline` (10), `mut06_realtime` (5), `mut07_state` (7); ADR 0005 |
| 6. MUT-09/10 CLAP and VST3 adapters, package, ABI smoke | DONE for tests, package and smoke; validators NOT RUN | `mut09_*` (39), `mut10_*` (24 + 6 unit), `cargo xtask abi-smoke` |
| 7. MUT-08 editor; MUT-11 factory set and listening files | DONE for what is measurable | `mut08_*` (29 + 28 unit), screenshots, `cargo xtask listen` |
| 8. MUT-12 resilience, mutation check, bench, CI and release files; MUT-14 host | PARTIAL: soak, mutation, bench, release-script tests DONE; CI green on both systems; release workflow never run; host journey partial | `docs/verification/README.md` |
| 9. MUT-15 owner listening | NOT RUN | |

## Gates

| Gate | Status |
|---|---|
| MUT-01 STFT | PASS |
| MUT-02 Remap and phase | PASS (lobe placement differs from one TDD sentence: owner decision 2) |
| MUT-03 Operators and feedback | PASS |
| MUT-04 Gain and transients | PASS |
| MUT-05 Timeline | PASS |
| MUT-06 Real time | PASS for allocation and memory; timing informational, dedicated-hardware certification NOT RUN |
| MUT-07 State | PASS |
| MUT-08 Editor | PASS on Linux (software GL) and as MinGW executables on Windows |
| MUT-09 CLAP | PARTIAL: tests pass; `clap-validator` NOT RUN |
| MUT-10 VST3 | PARTIAL: tests pass; `pluginval` and the Steinberg validator NOT RUN |
| MUT-11 Presets and listening set | PASS for measurements; listening is MUT-15 |
| MUT-12 Resilience | PASS (30 minutes each: core, CLAP, VST3) |
| MUT-13 Build and release | PARTIAL: CI green on Ubuntu 22.04 and Windows 2022 (MSVC), on software OpenGL; release dry run NOT RUN |
| MUT-14 Host | PARTIAL: rawDAWg on Linux, both formats; Windows, an independent host, offline export and measured PDC NOT RUN |
| MUT-15 Musical review | NOT RUN |

The table with evidence, every command and its exit code, the soak numbers and the package checksums is
[docs/verification/README.md](docs/verification/README.md).

## Last full local run (2026-12-23, Linux, this machine)

| Command | Exit | Note |
|---|---:|---|
| `cargo fmt --all -- --check` | 0 | |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` (and for `x86_64-pc-windows-gnu`) | 0, 0 | |
| `cargo test --workspace --locked --no-fail-fast` | 0 | |
| `DISPLAY=:0 MUT_REQUIRE_DISPLAY=1 LIBGL_ALWAYS_SOFTWARE=1 cargo test --workspace --locked --no-fail-fast` | 0 | 300 passed in 20 targets, 0 failed, 0 ignored, no `NOT RUN`. `xvfb-run` is not installed, so the command as written in the TDD was not run; WSLg supplied the display |
| `cargo build --workspace --release --locked` | 0 | |
| `cargo xtask render --preset "Shattered Glass" --input chord --seconds 12 --out artifacts/glass.wav` | 0 | |
| `cargo xtask listen --out artifacts/listening --manifest docs/verification/listening-manifest.md` | 0 | 251 files, 0 flagged |
| `cargo xtask bench --seconds 10 --out docs/verification/bench.md` | 0 | informational (WSL2) |
| `cargo xtask soak --minutes 30 --adapter all --package dist/mutation-0.1.0-linux-x86_64` | 0 | 30 minutes each for core, CLAP, VST3, on the package rebuilt after the review fixes |
| `cargo xtask package` | 0 | `dist/mutation-0.1.0-linux-x86_64` |
| `cargo xtask abi-smoke --package dist/mutation-0.1.0-linux-x86_64 --expect-version 0.1.0` | 0 | bit-identical to the engine, both formats |
| `bash scripts/windows_gnu_tests.sh` | 0 | 298 passed in 20 targets as Windows MinGW executables |
| `python3 scripts/mutation_check.py` (isolated copy) | 0 | 68 of 68 killed |
| `python3 scripts/test_release_scripts.py --package`, `scripts/check_pins.py`, `cargo deny check licenses sources` | 0, 0, 0 | 68 release-script tests |
| embedding tests under `taskset -c 0`, three times each | 0 | also 10 of 10 (CLAP) and 6 of 6 (VST3) with three busy loops on the same core |
| `python3 scripts/scrub_evidence.py --check` | 0 | no evidence file names a local directory |
| `python3 scripts/rawdawg_journey.py …` | 0 | 47 checks passed, 2 host findings |

## Artifacts (local, unsigned, version 0.1.0)

* `dist/mutation-0.1.0-linux-x86_64/`: `Mutation.clap` (SHA-256 `14cb9874…f6478e`), `Mutation.vst3/Contents/x86_64-linux/Mutation.so`
  (`69788cdc…297942`), `LICENSE`, `THIRD-PARTY-NOTICES.md`, `INSTALL.txt`, `SHA256SUMS`.
* `dist/mutation-0.1.0-windows-x86_64/`: the same layout with `Mutation.vst3/Contents/x86_64-win/Mutation.vst3`.
  **The local one is a MinGW build, not the MSVC artifact the contract asks for.** It imports only system DLLs and
  passes the ABI smoke test on Windows 11. The MSVC package is built, checksummed and smoke-tested by CI and kept
  as the run's `mutation-windows-x86_64` artifact; it has not been downloaded or loaded in a host.
* `artifacts/glass.wav`, `artifacts/listening/` (251 WAVs, 565 MB) with
  [docs/verification/listening-manifest.md](docs/verification/listening-manifest.md).
* Screenshots: `docs/verification/screenshots/` (5 of the editor, 18 of the rawDAWg journey).

`dist/` and `artifacts/` are ignored by git. Full checksums: `docs/verification/README.md`.

## Measured results worth knowing

* Neutral reconstruction error about 1e−16 at 32 to 192 kHz; latency exactly 2048 frames.
* Remapped steady tones land within 0.001 Hz; they lose up to 1.4 dB when the target falls between bins; sidebands
  −45 to −55 dB. Dense material is coloured (ADR 0003).
* Feedback tail at G = 0.96: last non-zero output 265 288 frames after the input; reported tail 268 288.
* Protect: attack correlation with the dry signal 0.318 → 0.999 on the drum fixture; no effect on a steady tone.
* Worst stereo stack, 48 kHz / 256 frames, this machine (WSL2, informational): p99 0.35–0.45 ms, p99.9 0.50–0.56
  ms, max below 0.8 ms, 0 of 1875 blocks over the 5.33 ms deadline, for the core and both packaged adapters. With 64-,
  16- and 1-frame blocks the block that completes an analysis hop still costs about 0.3 ms, which exceeds a 1-frame
  block's own deadline by construction (TDD §13 expects this).
* Engine memory 504 926 bytes, fixed. 0 allocations and 0 frees in the core and in both real `process` callbacks.
* Factory presets on seven stimuli: A-weighted wet level between −13 and +5 dB of the dry level, most within ±6 dB;
  the ceiling never engaged; no dead preset.

## Code review before the first commit (2026-12-23)

A review of the whole working tree reported ten findings; all ten are fixed and the full local run above was
repeated on the result.

| # | Finding | Fix |
|---:|---|---|
| 1 | A bare number typed for a percent-displayed parameter was read as a fraction (`30` became 100 %) | `ParamDesc::parse_plain` reads it as a percentage; unit test `typed_values_mean_what_the_display_shows` |
| 2 | The helper thread that pins GL libraries during window creation outlived a creation that unwound | `pin::Watch` stops and joins in `Drop`; unit test in `window.rs` |
| 3 | A negative exponent (`1e-1`) was cut off | the longest numeric prefix is parsed |
| 4 | `1.6 kHz` was read as 1.6 Hz | `k`/`kHz` accepted for frequencies; any other foreign suffix is refused |
| 5 | The CLAP adapter truncated an X11 parent handle wider than 32 bits | refused, as in the VST3 view; unit test |
| 6 | The journey's "saved again" check could not fail | strictly newer file required |
| 7 | The CLAP editor port called the host from `begin`/`set`/`end`/`load_patch` | the port only queues; wake-ups moved to `HostPort::frame_done` (ADR 0005) |
| 8 | README's Ubuntu package list differed from CI's | replaced with CI's list |
| 9 | Evidence logs held local paths; a 2.9 MB duplicate soak log | `scripts/scrub_evidence.py` (with `--check` and tests); the duplicate removed |
| 10 | The mutation report named a `HEAD` it was not run at | regenerated from a plain copy of the tree: 68 of 68 killed |

Found while re-running the evidence: both embedding tests gave the editor a fixed 0.5 s to answer a drag, which
failed about once in twenty runs on one core while the machine was busy. They now wait for the first dragged value
(bounded at 5 s) with the same assertions.

## CI on the pull request (2026-12-23)

`.github/workflows/ci.yml` ran for the first time on pull request 1. [run 51297380715](https://github.com/rawdawg-audio/mutation/actions/runs/51297380715) on `aba0d9c` is green:

| Job | Result |
|---|---|
| Ubuntu x86_64 (ubuntu-22.04, Xvfb, software OpenGL) | format, Clippy, 300 tests in 20 targets with a display required, release build, package, checksums, ABI smoke on the unpacked package, 68 release-script tests, benchmark: all pass |
| Windows x64 (windows-2022, MSVC, Mesa software OpenGL) | the same steps: 298 tests in 20 targets, Win32 embedding included; the MSVC package passes the ABI smoke test, both formats bit-identical to the engine |
| Licence audit, notices and pins | pass |

Three earlier runs failed in the Windows job, each one step further than the last. None was a defect of the plugin:

| Run on | Failed step | Cause | Fix |
|---|---|---|---|
| `a980e33` | tests | `mut08_editor` compared a plotted replication copy with a ratio the compiler had folded from a literal; with the MSVC runtime the run-time `exp2` differs from it in the last bit | the test computes its expected ratio at run time (`d920040`); the assertion is still exact |
| `d920040` | ABI smoke step | the step passed `D:\a\_temp` to GNU tar, which reads backslashes in a file name as escapes | the workflow names the directory the POSIX way for tar (`3589aac`) |
| `3589aac` | release-script tests | `scripts/scrub_evidence.py` crashed on a file on another drive and missed mixed path separators | the script handles both Windows spellings; two new tests (`aba0d9c`) |

After the merge the same workflow ran on `main` at `355cf62` and passed on all three jobs
([run 51308526136](https://github.com/rawdawg-audio/mutation/actions/runs/51308526136)).

What CI does **not** show: a hardware GPU, an audio device, a real host on Windows, a validator, or the release
workflow. The benchmark on shared runners is informational.

## Known defects, findings and risks

* **No test fails.** No known defect is open in the plugin.
* **Fixed here, latent in the siblings:** a failed editor open on X11 crashed the process at the next thread exit
  (`crates/editor/src/window.rs`, `pin::Watch`; test `mut08_editor_open`). Attractor, Mandelbrot and Event Horizon
  share the creation path. Also found: Attractor's VST3 `getState` can return a mixture of two patches when two
  loads race the audio thread (ADR 0005); Mutation's adapter does not.
* **CLAP:** a block refused because the host broke the port contract makes the binding library log, which
  allocates (ADR 0005). Not reachable with a conforming host.
* **VST3:** a preset loaded from the editor is one set for the engine but is announced to the host parameter by
  parameter; four stated limits (ADR 0005). `sampleOffset == numSamples` is admitted without the SDK's wording
  having been read (no SDK headers on this machine).
* **Telemetry ring:** 64 frames. In rawDAWg on the ALSA `null` device (faster than real time) it overflows
  constantly and the editor shows gaps; on a real-time device this was not observed because there is none here. One
  capture run showed 4 frames dropped while the GL window started. A larger ring is a one-line change if the owner
  sees gaps in real use.
* **rawDAWg** does not run third-party inserts in its offline render (finding 1 in
  `docs/verification/rawdawg-host-findings.md`); nothing about export or offline latency compensation is known.
* **Sound:** every preset description is an intention. Fractional Drift shortens trails of noisy material; the
  factory presets with long trails use whole-bin drifts for that reason.

## Owner decisions

1. **Name, vendor string, CLAP ID, the two VST3 class IDs, licence (AGPL-3.0-or-later), legal publisher, signing.**
   Implemented as the TDD proposes; immutable after a release (ADR 0001).
2. **Proposed TDD amendment, §3.2 lobe placement.** The implementation centres a moved lobe on its mapped measured
   frequency instead of mapping the peak bin, because the literal rule loses up to 8 dB on an off-bin tone under
   Bend (measurements in ADR 0003). Accept, or ask for the literal rule (a one-line change of a default).
3. **Two readings of the TDD worth confirming** (ADR 0003, 0004): during a Warp mode change only the warped part
   fades and the unwarped part is untouched; a seed change glides by a decaying difference so that the steady
   pattern stays exactly the formula.
4. **Infrastructure based on Attractor rather than Event Horizon** where the two differ; the edit generation tag
   widened to 16 bits; two ordering changes in the adapters (ADR 0001, 0005).
5. **May the validators be downloaded and run** (`clap-validator`, `pluginval`; build the Steinberg validator)?
6. **May a branch be pushed so that CI runs** (native Ubuntu and Windows MSVC), and later the release dry run?
   Answered on 2026-12-23: the branch `mutation-0.1` was pushed, CI went green on its pull request and on `main`
   after the merge (section "CI on the pull request"). The release dry run is still not authorized.
7. **Windows host journey:** on which account or isolated profile, if at all.
8. **Release dry run by default:** a manual dispatch of the release workflow is a dry run unless told otherwise
   (stricter than Attractor's default). Keep or align.
9. **VST3 sub-categories** `Fx|Modulation|Filter` and the unit-stripped value text are the adapter author's
   choices.
10. **Whether to tell the siblings** about the two defects found in shared code (failed-open crash; VST3 state
    query race in Attractor).
11. **MUT-15:** listen to `artifacts/listening/` and to the plugin in a host; tick or annotate the checklist at
    the end of the listening manifest. Preset values are expected to change after that.

## Next concrete action

1. Owner: decision 5 (validators) and the release dry run unblock most of what is still open in MUT-09, MUT-10
   and MUT-13. New work goes on a branch with a pull request; nothing is pushed to `main` directly.
2. Owner: audition the listening set (decision 11); record the review in
   `docs/verification/listening-review.md`; adjust presets; rerun `cargo xtask listen` and the preset tests.
3. With the validators available: run the three commands in `docs/verification/hosts-and-validators.md`, record
   versions and results, fix findings.
4. Extend `scripts/rawdawg_journey.py` to change a control in Mutation's editor and in the host's parameter page and
   check the saved state; run it with Attractor or Mandelbrot as the source and Event Horizon after Mutation.
5. On dedicated hardware with a real audio device: `cargo xtask bench --target-minutes 10 --enforce-target`.
