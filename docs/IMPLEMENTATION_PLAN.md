# Implementation plan

The work is built in the slices of [Mutation-TDD.md](../Mutation-TDD.md) §14. Each slice states its scope, its
invariants, its failure model, its accepted limitations and how it is verified; the details are in the ADRs, which
this plan points to rather than repeats. The state of each slice is in [PROGRESS.md](../PROGRESS.md), not here.

## Slice 1 — MUT-00: orientation and baseline

* **Scope.** Read the TDD and the siblings' sources; verify toolchain, pinned crates and licences; workspace,
  `AGENTS.md`, `CLAUDE.md`, ADRs 0001 and 0002, the editor/adapter contract (`HostPort`), CI skeleton.
* **Invariants.** No sibling is modified; nothing is pushed, tagged or installed; identities follow TDD §2.1.
* **Failure model.** A missing tool, validator or host is recorded as a blocker in `PROGRESS.md` and work continues
  on what does not depend on it.
* **Accepted limitations.** Identities, licence and name are proposals until the owner confirms them.
* **Verification.** `cargo build --workspace`; `cargo metadata` for the licence fields; ADR 0001.

## Slice 2 — MUT-01: the streaming STFT

* **Scope.** `spectral/stft.rs`, the engine's timeline, the dry delay, mix and bypass, before any operator.
* **Invariants.** I1–I4 of ADR 0002: exact 2048-frame latency, neutral reconstruction, exact endpoints, partition
  independence.
* **Failure model.** A non-finite transform result drops the frame (`dsp_faults`); layout and length errors silence
  the output.
* **Accepted limitations.** Fixed latency; rounding residue for one window after the input stops.
* **Verification.** `mut01_stft` against the direct-DFT overlap-add model in `tests/common`; ADR 0003.
* **Rule.** No operator work started before this slice's null tests passed on the production engine.

## Slice 3 — MUT-02: phase tracking, Warp and Replication

* **Scope.** `spectral/phase.rs`, `warp.rs`, `replicate.rs`: peaks, groups, matching, the five transformed routes,
  the three maps, the mode fade.
* **Invariants.** I6 (the scatter is substochastic), I7 (no folding, real endpoints); steady tones land within
  `max(1 Hz, 0.2 bin)` of the analytic map; identical channels stay identical.
* **Failure model.** A peak with no legal target is omitted for that route; a peak with no usable history starts a
  new phase.
* **Accepted limitations.** Interpolation loss up to about 1.4 dB, sidebands, colouring of dense material (ADR 0003).
* **Verification.** `mut02_remap`; the lobe-placement measurement that backs the proposed amendment.

## Slice 4 — MUT-03 and MUT-04: the remaining operators, feedback, protection, output stage

* **Scope.** `diffusion.rs`, `erosion.rs`, `feedback.rs`, `transient.rs`, the wet gain and ceiling, sanitizing,
  meters; the factory presets and first measurements of them.
* **Invariants.** I6 (proof in ADR 0004), I8 (silence and the finite tail), I9 (bounds), I3 for every operator at
  zero.
* **Failure model.** As ADR 0002; the feedback memory is cleared on a fault and after 512 silent frames.
* **Accepted limitations.** The norm bound is not a loudness bound; fractional drift shortens noisy trails; Protect
  restores frames, not transients (ADR 0004).
* **Verification.** `mut03_operators`, `mut04_gain_transients`, each operator against its literal model and the
  stack against the composed models.

## Slice 5 — MUT-05, MUT-06, MUT-07: time, real time, state

* **Scope.** `events.rs`, per-sample smoothing and frame snapshots, `rt.rs`, `state.rs`, `presets.rs`, the offline
  tools (`cargo xtask render`).
* **Invariants.** I4, I5, I10, I12; the ordering rules of ADR 0005.
* **Failure model.** Whole-set rejection of events and documents.
* **Accepted limitations.** Spectral controls act per frame; state recalls parameters only.
* **Verification.** `mut05_timeline`, `mut06_realtime` (counting allocator, real concurrency), `mut07_state`.

## Slice 6 — MUT-09 and MUT-10: the two adapters

* **Scope.** `crates/clap`, `crates/vst3`: real entry points, effect classification, mono and stereo, parameters,
  flush, state, latency, tail, sleep and silence flags, editor hosting; package and ABI smoke.
* **Invariants.** Bit-identical audio to the engine for the same canonical events; no heap work in the real
  callbacks; ordering rules of ADR 0005; no host-specific code.
* **Failure model.** Panics do not cross the ABI; bad pointers, counts and layouts are refused without
  dereferencing; an editor that cannot open leaves the plugin working.
* **Accepted limitations.** Recorded per format in ADR 0005 ("Adapter findings").
* **Verification.** `mut09_clap_abi`, `mut09_clap_gui`, `mut10_vst3_abi`, `mut10_vst3_gui`, `cargo xtask abi-smoke`
  on the unpacked package; the format validators where they are installed.

## Slice 7 — MUT-08 and MUT-11: the editor and the factory set

* **Scope.** `crates/editor`: spectrograms from real telemetry, the transfer view from the real map, controls as
  host gestures, presets; `cargo xtask listen` and the listening manifest.
* **Invariants.** I11; nothing drawn that the engine did not produce; a gap is drawn as a gap.
* **Failure model.** No telemetry, stale telemetry, a full ring, a refused gesture and a failed preset file are
  each shown as what they are.
* **Accepted limitations.** OpenGL required; pooled display bands (the lowest bands repeat one FFT bin).
* **Verification.** `mut08_editor` with real input events; inspected screenshots; the embedding tests; the manifest
  with measured levels for every preset. Measurements are not listening results.

## Slice 8 — MUT-12, MUT-13, MUT-14: resilience, release machinery, hosts

* **Scope.** `cargo xtask soak` and `bench`; `scripts/mutation_check.py`; packaging and install; CI and release
  workflows with their negative tests; the rawDAWg journey and the validators.
* **Invariants.** Every hard requirement stays; a gate that was not exercised stays open.
* **Failure model.** A missing environment (MSVC, a validator, a GPU, a sound device) makes its gate `BLOCKED` or
  `NOT RUN`, never passed.
* **Accepted limitations.** Timing on a shared or virtualized machine is informational.
* **Verification.** The commands of TDD §12 with their exit codes in `PROGRESS.md`.

## Slice 9 — MUT-15: the owner listens

* **Scope.** The owner auditions the listening set and the plugin in a host; findings are fixed and the affected
  gates repeated.
* **Verification.** The owner's explicit sign-off. Until then the plugin is build-ready at most, not release-ready.
