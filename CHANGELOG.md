# Changelog

All notable changes to Mutation are recorded here. The format follows
[Keep a Changelog](https://keepachangelog.com/en/1.1.0/); versions follow
[Semantic Versioning](https://semver.org/spec/v2.0.0.html). Release versions come from Git tags; the version in
`Cargo.toml` (0.1.0) is the floor between releases.

Parameter IDs and keys, the CLAP ID, the VST3 class IDs and the state and preset formats are stable across releases
(ADR 0001). A change that alters how an existing session sounds is called out here.

## [Unreleased]

**Nothing has been released.** There is no tag, no GitHub release and no published package. This section describes
what the repository contains while version 0.1.0 is being built; the authoritative status, including every gate that
is still open, is [PROGRESS.md](PROGRESS.md). Items are added here when their code and tests exist, not before, and
an item here is not a claim that its acceptance gate has passed.

### Added

- The spectral engine (`crates/core`): one fixed short-time Fourier transform (2048-point frames, hop 512, periodic
  square-root Hann window) with a fixed latency of 2048 frames at every sample rate, and six operators in one fixed
  order: Warp (Bend, Translate, Mirror), Replication, Diffusion, Erosion, Phase Mutation and bounded spectral Feedback
  with drift, followed by a transient-protect blend, wet gain with a ceiling at 0.99, and a latency-aligned linear
  dry/wet mix and bypass.
- Sample-accurate parameter events with all-or-nothing admission, per-sample smoothing of the continuous controls and
  per-frame snapshots for the spectral ones; output that does not depend on how a host cuts blocks.
- The parameter schema (19 parameters, IDs 100–118), the strict `mutation-state` and `mutation-preset` version 1
  documents, and a factory library of a neutral reference and sixteen patches (measured, not yet auditioned).
- Lock-free transport for parameters, editor edits, state restores, meters and spectral telemetry.
- Developer tools (`cargo xtask`): `render` (offline WAV through the production engine, built-in stimuli or a WAV
  file at its own sample rate, optional latency alignment and tail), `listen` (the listening set with a measured
  manifest), `bench` (per-block timing of the worst stack, blocks with and without an analysis hop reported
  separately, through the engine and through the packaged CLAP and VST3 binaries), `soak` (seeded random input,
  automation and state loads with replay), `package`, `install` and `abi-smoke` (the packaged binaries through
  their real entry points, compared with the engine bit for bit).
- Repository baseline: agent and contributor instructions, CI and release workflows with their script logic and its
  negative tests (the workflows have not been run on GitHub), licence policy and third-party notices.

### Not yet claimed

- A release, signed packages, results of external validators and hosts, dedicated-hardware timing, and the owner's
  listening review. See the gate table in `docs/verification/README.md` and "Open gates" in `PROGRESS.md`.
