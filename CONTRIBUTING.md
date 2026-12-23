# Contributing to Mutation

Thanks for your interest. Mutation is an experimental spectral transformation effect, to be
distributed as CLAP and VST3 for Windows x64 and Ubuntu x86_64. Stable sessions, a calm real-time
thread and honest evidence matter more than feature count. Please read this page before opening an
issue or a pull request.

## Ground rules

- **The design document is the contract.** `Mutation-TDD.md` defines what Mutation is and the
  acceptance gates MUT-01 … MUT-15. Do not silently weaken or remove a requirement to fit the
  code: propose an amendment, or record a decision in `docs/adr/` with evidence, alternatives and
  compatibility impact. That includes the mathematics: the FFT size, the hop, the window, the
  latency, the warp maps, the replication weights, the diffusion kernel, the mask and phase
  patterns, the feedback recurrence and its 0.96 cap, the detector constants, the ceiling and the
  smoothing times are not tuned by taste in a pull request.
- **Compatibility is a promise.** Parameter IDs, keys, ranges and defaults, the CLAP ID, the VST3
  class IDs and the state and preset formats are stable (ADR 0001). A change that would alter how
  an existing session or automation lane sounds needs a version, a migration and an ADR.
- **One implementation.** CLAP and VST3 share the same parameters, state and DSP in
  `crates/core`; the adapters only translate. No behaviour that exists in one format only. Audio
  through either entry point matches the engine bit for bit for the same events.
- **An ordinary plugin.** No host-specific code and no special case for any host. rawDAWg is a
  reference host only: Mutation does not depend on it, share code or IDs with it, or change it.
  A host defect is recorded with a minimal reproduction (see
  `docs/verification/rawdawg-host-findings.md`), not worked around.
- **Stack.** Native Rust; libraries for infrastructure only (plugin ABIs, windowing, OS bindings,
  the FFT). The spectral processing is implemented in this repository; no external effect engine
  or plugin framework.
- **Real-time safety.** On the audio path: no allocation or deallocation, no locks, no blocking,
  no file or network I/O, no formatting or logging, no thread creation, no panics. Prepare
  everything off-thread. No NaN propagation, no wet sample above the ceiling, no hidden quality
  reduction: the frame size and the operators are never reduced to meet a deadline, a DSP fault
  is counted and never hidden, and output never depends on how a host cuts blocks.
- **It is an effect.** It never makes sound out of silence; its tail is finite; latency is 2048
  frames whatever the patch, Mix or Bypass; Mix 0 and full Bypass return the input bit for bit,
  2048 frames late.
- **`unsafe` is documented.** Every `unsafe` block states its invariants in a `SAFETY:` comment
  (`undocumented_unsafe_blocks` is denied). `crates/core` forbids `unsafe` altogether.
- **Tests exercise real behaviour.** Acceptance tests run the production engine and the real
  plugin entry points. No hard-coded success, fake buffers, skipped assertions or mocks presented
  as working features. A test that needs a display reports `NOT RUN` when there is none (and
  fails when `MUT_REQUIRE_DISPLAY` is set), never `PASS`.
- **Never fabricate evidence.** Report what passed, what failed and what was not run. Platform,
  hardware, listening and real-host gates stay open until they have really been checked. A
  spectrum, a rendered file or a measured level is not a listening result.
- **Numerical tests need an independent reference.** Compare the engine with the separate
  reference in `crates/core/tests/common` (a direct DFT, the overlap-add written from the
  formulas, the operators in their most literal form), with explicit tolerances. Never compare a
  function with itself.
- **Dependencies.** crates.io only, pinned exactly in `Cargo.toml` and `Cargo.lock`, checked by
  `cargo deny check licenses sources` against `deny.toml` and by `python3 scripts/check_pins.py`.
  Copyleft or commercially restricted licences need the maintainer's review first.
- Be respectful. This project follows the [Code of Conduct](CODE_OF_CONDUCT.md).

## Reporting issues

Use the issue forms: **Bug report**, **Host compatibility**, **Feature request** or **Question**.
Security problems go through private reporting, not public issues (see
[SECURITY.md](SECURITY.md)). Please do not attach copyrighted material you do not own (commercial
sample libraries, other people's projects or recordings).

## Development setup

The repository is being built slice by slice (`docs/IMPLEMENTATION_PLAN.md`); `PROGRESS.md` says
which of the commands below already exist. A command for a part that is not there yet fails; it
does not pass.

Requirements: the toolchain pinned in `rust-toolchain.toml` (installed automatically by
`rustup`). On Ubuntu 22.04 or later:

```bash
sudo apt install build-essential pkg-config libx11-dev libx11-xcb-dev libxcb1-dev libxcursor-dev \
  libgl1-mesa-dev libegl1-mesa-dev xvfb
```

On Windows: the MSVC Build Tools with a Windows SDK. Nothing else is needed.

The checks CI runs on Ubuntu and Windows, in order:

```bash
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo test --workspace --locked --no-fail-fast
cargo build --workspace --release --locked
cargo xtask package
cargo xtask abi-smoke --package "dist/mutation-<version>-linux-x86_64" --expect-version <version>
python3 scripts/test_release_scripts.py
cargo deny check licenses sources
python3 scripts/check_pins.py
```

The two editor embedding tests (`mut09_clap_gui`, `mut10_vst3_gui`) open a real window and need a
display and an OpenGL driver. On a headless Ubuntu machine:

```bash
MUT_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log
MUT_REQUIRE_DISPLAY=1 python3 scripts/check_test_inventory.py test.log   # every test target ran
```

Platform code should also be checked for the other OS. From Linux, with a MinGW-w64 linker
installed:

```bash
rustup target add x86_64-pc-windows-gnu
cargo clippy --workspace --all-targets --locked --target x86_64-pc-windows-gnu -- -D warnings
```

Under WSL the whole suite can also be run as Windows executables (a MinGW build, not the MSVC
build that CI makes):

```bash
scripts/windows_gnu_tests.sh
```

Offline audio and longer runs, when your change touches them:

```bash
cargo xtask render --preset "Shattered Glass" --input chord --seconds 12 --align --tail --out artifacts/glass.wav
cargo xtask render --preset "Inward Spiral" --input-file guitar.wav --out artifacts/spiral.wav   # the file's own sample rate; nothing is resampled or normalized
cargo xtask listen --out artifacts/listening --manifest docs/verification/listening-manifest.md
cargo xtask bench --seconds 10 --package dist/<package> --out docs/verification/bench.md
cargo xtask soak --minutes 30 --adapter all --package dist/<package>
python3 scripts/mutation_check.py --check     # do the mutations still apply?
python3 scripts/mutation_check.py             # do the tests notice a broken engine? (rewrites sources while it runs: use a private copy of the tree)
```

and the validators (`clap-validator`, `pluginval`, the VST3 SDK validator) described in
`docs/verification/hosts-and-validators.md`. `cargo xtask install --from dist/<package>` copies a
verified package into your per-user plugin folders; give `--clap-dir` and `--vst3-dir` to install
somewhere else.

## Pull requests

- Keep a pull request to one vertical slice: the behaviour, its tests, its place in the editor,
  and the user-facing documentation (`docs/USER_GUIDE.md`) together.
- Fill in the pull request template, including the commands you ran and their actual output.
- CI must be green on Ubuntu and Windows.
- Update `PROGRESS.md` and `docs/verification/` with the evidence for what you touched; add an
  ADR under `docs/adr/` for decisions.
- Commit messages say what changed and why, in the imperative or as a summary of the change.

## Releases

Nothing has been released yet. Releases are cut by the maintainer with the **Release** workflow
(Actions → Release → Run workflow, choosing a semver bump) or by pushing a `vX.Y.Z` tag. The
workflow only releases a commit whose newest CI run on a push is complete and green, stamps the
version in its own disposable checkout, checks that the locked dependency graph did not change,
builds the Ubuntu and Windows archives, unpacks and smoke-tests each one, and only then publishes
them with checksums and creates the tag. It never commits to `main`. A manual run is a **dry
run** unless that box is unticked: it builds and tests the archives and creates no tag and no
release. The first patch dispatch from the committed version 0.1.0 produces 0.1.1; to release
0.1.0 itself, push the tag `v0.1.0` on a commit whose CI is green. The logic is in
`scripts/release/` and its negative cases in `scripts/test_release_scripts.py`. Packages are
unsigned; signing is the maintainer's decision.

## License

The project is distributed under the terms in [LICENSE](LICENSE). Contributions are accepted under
the same terms.
