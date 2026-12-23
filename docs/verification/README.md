# Verification: gate table and last run

Status of every acceptance gate of [Mutation-TDD.md](../../Mutation-TDD.md) §11, with the evidence behind it.
Status words: **PASS** (exercised, with the command and log shown), **PARTIAL** (part exercised and passed, part
not exercised), **NOT RUN** (could be run with something this machine lacks, was not), **BLOCKED** (cannot be run
here at all). Nothing is PASS without a command that was actually run.

**Mutation is build-ready on Linux and Windows (CI green on both). It is not release-ready**: MUT-13, MUT-14 and
MUT-15 are open.

## Where and when

* 2026-12-22 and 2026-12-23, working tree on top of `a5fad15b07fbcc728e44a0becaccb3f35d64f07b`. Every result below
  was produced on that tree **before it was committed** (which is why the logs say "uncommitted changes"); the
  commit that first contains this file holds the same sources, with only documents edited after the last run.
* 12th Gen Intel Core i7-12650H (16 logical cores), Ubuntu 22.04.4 under WSL2 (kernel
  5.15.167.4-microsoft-standard-WSL2) with WSLg; Rust 1.99.0, target `x86_64-unknown-linux-gnu`.
* No sound card. No `xvfb-run` (the display is WSLg's `DISPLAY=:0`). Software OpenGL (`LIBGL_ALWAYS_SOFTWARE=1`)
  for everything that opens a GL window. No MSVC toolchain and no Rust on the Windows side. No format validator.
* Local Windows results are MinGW executables cross-built here and run on the same PC's Windows 11 through WSL
  interop. The MSVC results are GitHub's: [run 51297380715](https://github.com/rawdawg-audio/mutation/actions/runs/51297380715) of the CI workflow on commit `aba0d9c`
  (ubuntu-22.04 and windows-2022 runners, software OpenGL on both, no audio device).

## Gates

| Gate | Status | Evidence |
|---|---|---|
| MUT-01 STFT | **PASS** | `mut01_stft` (10): matches the independent direct-DFT overlap-add model; latency exactly 2048 from the first sample; neutral error ≤ 1.9e−16 at all seven rates, mono and stereo (bound 2e−6). [acceptance.md](acceptance.md) |
| MUT-02 Remap and phase | **PASS**, with one proposed TDD amendment awaiting the owner | `mut02_remap` (11) and unit tests: frequency error below 0.001 Hz (tolerance max(1 Hz, 0.2 bin)); no fold-back; sidebands and loss measured. Lobe placement: [ADR 0003](../adr/0003-stft-and-phase.md) |
| MUT-03 Operators and feedback | **PASS** | `mut03_operators` (13): each operator against its literal formula; norm bound on every frame, randomized and per operator; tail 265 288 ≤ reported 268 288; exact 512-frame clear; no sound from silence |
| MUT-04 Gain and transients | **PASS** | `mut04_gain_transients` (9): bit-exact dry and bypass; linear mix; wet ≤ 0.99; sanitizing; attack correlation 0.318 → 0.999 with Protect on the drum fixture |
| MUT-05 Timeline | **PASS** | `mut05_timeline` (10): sample-offset events, hop snapshots, end-boundary offset, flush, whole-set rejection, bit-identical output across partitions |
| MUT-06 Real time | **PASS** for allocation, locking and memory; timing **informational only** | `mut06_realtime` (5), `mut09_clap_abi`, `mut10_vst3_abi`: 0 allocations and 0 frees in the core and in both real `process` callbacks; [bench.md](bench.md): p99 0.34–0.37 ms, p99.9 < 0.5 ms, 0 of 1875 blocks over the deadline at 48 kHz/256 for core, CLAP and VST3. The dedicated-hardware 10-minute certification of TDD §13 is **NOT RUN** (this is WSL2) |
| MUT-07 State | **PASS** | `mut07_state` (7) and unit tests: golden identities and schema; strict atomic validation; live load; ordering; reset; portability |
| MUT-08 Editor | **PASS** on Linux (software GL) and as MinGW executables on Windows | `mut08_editor` (27), `mut08_editor_open` (2), 29 unit tests (28 on Windows), both embedding tests (also on one core), five inspected screenshots. MSVC: the same tests pass in CI on Mesa's software OpenGL. No hardware-GPU run. [hosts-and-validators.md](hosts-and-validators.md) |
| MUT-09 CLAP | **PARTIAL**: ABI, parity, allocator, GUI pass; validator **NOT RUN** | `mut09_clap_abi` (17), `mut09_clap_editor_path` (21), `mut09_clap_gui` (1); `clap-validator` is not installed |
| MUT-10 VST3 | **PARTIAL**: ABI, parity, allocator, GUI pass; validators **NOT RUN** | `mut10_vst3_abi` (23), `mut10_vst3_gui` (1); neither `pluginval` nor the Steinberg validator is installed |
| MUT-11 Presets and listening set | **PASS** for what is measurable; the listening itself is MUT-15 | 16 creative presets plus Reference, all valid and distinct; `cargo xtask listen`: 251 unnormalized WAVs, 114 cases on 12 stimuli, 0 flagged, 0 faults. [listening-manifest.md](listening-manifest.md) |
| MUT-12 Resilience | **PASS** | `mut12_resilience` (5); `cargo xtask soak --minutes 30 --adapter all`: core, CLAP and VST3, 30 minutes each, no invariant violation (numbers below) |
| MUT-13 Build and release | **PARTIAL**: CI green on Ubuntu 22.04 and Windows 2022 (MSVC): tests, release build, package, checksums, ABI smoke on both; release dry run **NOT RUN** | commands below; [hosts-and-validators.md](hosts-and-validators.md) |
| MUT-14 Host | **PARTIAL**: rawDAWg on Linux, both formats, pass for scan, insert, play, save, reopen, editor, bypass; offline export and measured latency compensation not possible on this host build; Windows and an independent host **NOT RUN** | [rawdawg.md](rawdawg.md), [rawdawg-host-findings.md](rawdawg-host-findings.md) |
| MUT-15 Musical review | **NOT RUN** | nobody has listened; the checklist at the end of the listening manifest is empty |

Mutation testing (TDD §11): `scripts/mutation_check.py`, 68 named defects, **68 killed** on the final tree, run in
an isolated copy ([mutation.md](mutation.md)). The adapters' and the editor's authors separately broke their own
code in 47, 42 and 41 ways; three equivalent mutants survived and are explained in
[hosts-and-validators.md](hosts-and-validators.md).

## Commands of the last run

| Command | Exit | Result | Log |
|---|---:|---|---|
| `cargo fmt --all -- --check` | 0 | | `logs/fmt.txt` |
| `cargo clippy --workspace --all-targets --locked -- -D warnings` | 0 | | `logs/clippy-linux.txt` |
| the same with `--target x86_64-pc-windows-gnu` | 0 | | `logs/clippy-windows-gnu.txt` |
| `cargo test --workspace --locked --no-fail-fast` | 0 | all targets pass, no `NOT RUN` (a display was present) | `logs/cargo-test-linux-plain.txt` |
| `MUT_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --workspace --locked --no-fail-fast` | not run as written | `xvfb-run` is not installed | |
| `DISPLAY=:0 MUT_REQUIRE_DISPLAY=1 LIBGL_ALWAYS_SOFTWARE=1 cargo test --workspace --locked --no-fail-fast` (the same thing on WSLg) | 0 | 300 tests in 20 targets, 0 failed, 0 ignored | `logs/cargo-test-linux.txt` |
| `python3 scripts/check_test_inventory.py --require-display logs/cargo-test-linux.txt` | 0 | every mandatory target ran; no `NOT RUN` | `logs/test-inventory.txt` |
| embedding tests under `taskset -c 0`, three times | 0 | 3 of 3 each (`mut09_clap_gui`, `mut10_vst3_gui`, `mut08_editor_open`); also 10 of 10 (CLAP) and 6 of 6 (VST3) with three busy loops pinned to the same core | `logs/embedding-one-core.txt` |
| `bash scripts/windows_gnu_tests.sh` | 0 | 298 tests in 20 targets as Windows (MinGW) executables, Win32 embedding included | `logs/windows-gnu-tests.txt` |
| `cargo build --workspace --release --locked` | 0 | | `logs/release-build.txt` |
| `cargo xtask render --preset "Shattered Glass" --input chord --seconds 12 --out artifacts/glass.wav` | 0 | 576 000 frames; in −24.25 dBFS RMS, out −26.98 dBFS RMS, peak −7.79 dBFS; 0 ceiling, 0 faults | `logs/xtask-render.txt` |
| `cargo xtask listen --out artifacts/listening --manifest docs/verification/listening-manifest.md` | 0 | 251 files, 0 flagged | `logs/xtask-listen.txt` |
| `cargo xtask bench --seconds 10 --out docs/verification/bench.md` | 0 | informational (WSL2) | `logs/xtask-bench.txt`, [bench.md](bench.md) |
| `cargo xtask soak --minutes 30 --adapter all --package dist/mutation-0.1.0-linux-x86_64` | 0 | "soak passed: no invariant violation in any case" | `logs/xtask-soak-30min.txt` |
| `cargo xtask package` | 0 | `dist/mutation-0.1.0-linux-x86_64` | `logs/xtask-package.txt` |
| `sha256sum -c SHA256SUMS` in the package | 0 | 5 files OK | |
| `cargo xtask abi-smoke --package dist/mutation-0.1.0-linux-x86_64 --expect-version 0.1.0` | 0 | both formats bit-identical to the engine, mono and stereo | `logs/xtask-abi-smoke.txt` |
| `cargo xtask package --target x86_64-pc-windows-gnu`, then `xtask.exe abi-smoke` on Windows | 0, 0 | MinGW package, smoke passed on Windows 11; **not MSVC** | `logs/xtask-package-windows-gnu.txt`, `logs/xtask-abi-smoke-windows-gnu.txt` |
| `cargo xtask install --from … --clap-dir <scratch> --vst3-dir <scratch>`, twice | 0, then 1 | installs; refuses to overwrite | |
| `python3 scripts/check_pins.py` | 0 | 32 requirements pinned, 263 packages from crates.io, actions pinned by commit | `logs/check-pins.txt` |
| `cargo deny check licenses sources` | 0 | licenses ok, sources ok | `logs/cargo-deny.txt` |
| `cargo about generate about.hbs` against `THIRD-PARTY-NOTICES.md` | 0 | identical | |
| `python3 scripts/test_release_scripts.py --package` | 0 | 68 tests | `logs/test-release-scripts.txt` |
| `python3 scripts/mutation_check.py` (in an isolated copy of the tree) | 0 | 68 of 68 killed | `logs/mutation-check.txt`, [mutation.md](mutation.md) |
| `python3 scripts/rawdawg_journey.py …` | 0 | 47 checks, 0 failed, 2 host findings | `logs/rawdawg-journey.txt`, [rawdawg.md](rawdawg.md) |
| CI workflow on pull request 1, commit `aba0d9c` | success | Ubuntu: 300 tests in 20 targets; Windows MSVC: 298 tests in 20 targets; package, checksums and ABI smoke pass on both; licence audit passes | [run 51297380715](https://github.com/rawdawg-audio/mutation/actions/runs/51297380715) |
| `python3 scripts/scrub_evidence.py --check` | 0 | 24 files under `docs/verification/`, none names a local directory | |

## Soak, 30 minutes per case (seed 2026)

Worst-stack and free-mix rounds of 20 s of audio plus the documented tail, mono and stereo, seven sample rates,
block sizes 1 to 4096, random timed automation, random valid and corrupt state loads, loud and extreme legal input,
NaN, infinities and out-of-range samples, subnormals, silence.

| | core | CLAP (packaged binary) | VST3 (packaged binary) |
|---|---:|---:|---:|
| Rounds (instances) | 1074 (2148) | 2035 (4070) | 1554 (3108) |
| Frames processed | 2 670 618 139 | 5 062 914 915 | 3 868 907 821 |
| Timed events | 13 175 207 | 24 978 766 | 19 097 577 |
| State loads / corrupt states refused | 14 021 / 13 951 | 26 740 / 26 605 | 20 438 / 20 287 |
| Invalid input samples injected | 2 394 206, counted exactly | 4 609 055 | 3 492 332 |
| DSP faults / rejected event sets | 0 / 0 | not readable through the ABI; output checked | same |
| Largest wet-only output (bound 0.99) | 0.990000 | 0.990000 | 0.990000 |
| Exact zero from the documented tail on | every round | every round | every round |
| Quiet, sleep or silence flags reported within | 268 288 frames | 272 384 frames | 272 384 frames |
| Replay of each round on a second instance | identical hash | identical hash | identical hash |
| Resident-set growth (bound 16 MiB) | 0 KiB | 0 KiB | 0 KiB |
| 64 create/destroy cycles | 0 KiB change | 0 KiB change | 0 KiB change |

(The adapters report sleep or silence one 4096-frame block after the engine's 268 288 frames, because they also
wait for the engine to be at rest. The round counts depend on what else the machine was doing: the mutation check,
the test suites and unrelated builds ran beside this soak, so it covered fewer rounds per case than an idle run.)

## Packages (local, unsigned)

| Package | File | SHA-256 |
|---|---|---|
| `dist/mutation-0.1.0-linux-x86_64` | `Mutation.clap` | `14cb9874676925b367935f78ed1c8dbc33f359ce9d31f066069d623c47f6478e` |
| | `Mutation.vst3/Contents/x86_64-linux/Mutation.so` | `69788cdcfddaa339e694323f967acd1a0e7c009363fcc72ec033c9a23a297942` |
| `dist/mutation-0.1.0-windows-x86_64` (**MinGW build, not MSVC**) | `Mutation.clap` | `5c1d3cce4f38d4ced0a1410e8389ba2ae7c558e0e1f380e1a200e990c6bd70bb` |
| | `Mutation.vst3/Contents/x86_64-win/Mutation.vst3` | `06308b1c47fe3bfcd628f68d5bf58606e31c98f8b3fd4d89b825352555b144c2` |

`dist/` and `artifacts/` are not tracked by git; the packages are rebuilt by `cargo xtask package` and their hashes
change with every build of a changed tree.

## What is open, in one place

1. **MUT-15**: the owner has not listened. Everything said about sound is a measurement or an intention.
2. **MUT-13**: the release workflow, including its dry run, has never run (not authorized). The MSVC package
   exists only as a CI artifact and was loaded only by CI's ABI smoke test.
3. **MUT-09 / MUT-10**: `clap-validator`, `pluginval`, the Steinberg validator. Not installed; running a downloaded
   binary needs the owner's approval.
4. **MUT-14**: rawDAWg on Windows; an independent host; offline export and measured latency compensation (not
   possible in this rawDAWg build); controls changed inside the host.
5. **MUT-06**: the 10-minute timing certification on dedicated hardware with a real audio device.
6. **Owner decisions**: listed in [PROGRESS.md](../../PROGRESS.md).
