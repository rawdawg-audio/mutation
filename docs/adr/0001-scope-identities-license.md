# ADR 0001 — Scope, boundaries, identities, dependencies and licence

Status: accepted for implementation; name, identities and licence await owner confirmation · 2026-12-22
Contract: [Mutation-TDD.md](../../Mutation-TDD.md) §1, §2, §12

## Scope

Mutation is an independent audio effect for Windows x64 and Ubuntu x86_64, to be shipped as CLAP and VST3. It takes
an input signal apart into short-time spectra (one fixed STFT, N = 2048, H = 512), reshapes their magnitude,
frequency and phase structure with six operators in one fixed order, and reconstructs audio:

Warp (Bend, Translate, Mirror) → Replication → Diffusion → Erosion → Phase Mutation → bounded Feedback →
transient-protect blend → overlap-add → wet gain and ceiling → aligned dry/wet/bypass.

Mono → mono and stereo → stereo. One state, parameter and engine implementation serves both formats.

Not in 0.1, and not to be added behind flags (TDD §1): sidechain cross-synthesis or vocoding, user-defined frequency
grids or microtonal quantization, spectral freeze, variable FFT size, quality or latency, a multiband or
user-editable graph, convolution, scripting, synthesis without input, MIDI, MPE, tempo synchronization, external
assets, further formats or platforms, a standalone application.

## Boundaries with the reference repositories

| Repository | Role here | State when read (2026-12-22, `git rev-parse HEAD` in the local checkout) |
|---|---|---|
| Event Horizon, `rawdawg-audio/event-horizon` | Sibling **effect**: what an effect adapter needs that an instrument does not (audio input, in-place and separate buffers, silence flags, tail), `realfft` use, effect tooling (WAV input, alignment) | `f45c0a21eaa9ae2613f03777c1ddf92bba8ab62f`, branch `main`, clean working tree |
| Attractor, `rawdawg-audio/attractor` | **Primary infrastructure template** (the newest of the three): thread transport, editor embedding with its two window-toolkit fixes, native test window, adapters' lifecycle and ordering rules, tools, scripts, CI and release | `837240df95eedf9ef5ba53c5c4aba1e7eb9fc9af`, branch `main`, clean working tree |
| Mandelbrot, `rawdawg-audio/mandelbrot` | Convention reference (Attractor's own template) | `039e02af8579c18e4e616513c8c4cdb680c20ad9`, branch `impl/mandelbrot-v0.1`, clean working tree |
| rawDAWg, `rawdawg-audio/rawDAWg` | Reference **host** only | `7fd8cf3b1fe6a15e7f54defe4371ec375792f76f`, branch `feat/midi-input-velocity`, with uncommitted owner edits in `docs/` (read and left alone) |

None was modified, committed to or built into Mutation. Nothing in this repository links to, vendors or depends on
any of them; no rawDAWg ID, project format or private protocol is used; the plugin has no host-specific code path.
The rawDAWg revision that is actually run for the host journey is recorded with that evidence
(`docs/verification/rawdawg.md`), because the checkout moves while this work is in progress.

The TDD names Event Horizon as the primary structural reference. Attractor was used for the shared infrastructure
instead wherever the two differ, because it is later work by the same owner on the same stack and carries fixes the
TDD itself asks to be reviewed and not repeated: the Windows paint flood of a clipped editor, the X11 close that
returned before the editor thread had ended a held gesture, the unbounded pump of the native test window, and the
scripts that left their text encoding to the locale. Event Horizon predates all four.

**No rawDAWg code was copied.** **Adapted from the siblings** at the commits above (same owner, same licence,
authorized by the task). The list is kept current as files are adapted:

| Here | From | What was kept, what changed |
|---|---|---|
| `rust-toolchain.toml`, `rustfmt.toml`, `.gitattributes`, `.cargo/config.toml`, workspace lints and profiles in `Cargo.toml` | Attractor, same files | verbatim policy |
| `deny.toml`, `about.toml`, `about.hbs` | Attractor / Event Horizon, same files | licence policy; product name |
| `Cargo.lock` | Attractor's lock file as the starting point | so the shared dependencies resolve to the versions the siblings already vetted; Mutation adds `realfft` 3.5.1 and its `rustfft` graph (as pinned by Event Horizon) |
| `test-support/alloc_guard.rs`, `test-support/host_window.rs` | Attractor, same files | the counting allocator and the native test window with its bounded pump; environment variable renamed to `MUT_REQUIRE_DISPLAY` |
| `crates/core/src/rt.rs` | Attractor `crates/core/src/rt.rs` | `SharedParams` (plain values, `replace_if`), `EditQueue`, `EditBacklog`, `EditAge`, `RestoreMailbox` (tags, `skip`, `settle_untaken_restore`) and the sequence-locked `SharedMeter` kept; the edit generation widened from 6 to 16 bits (ADR 0005); the meter's fields are Mutation's; `TelemetryRing` (spectral frames) is new |
| `crates/core/src/state.rs` | Attractor / Event Horizon `state.rs` | the duplicate-key-refusing JSON reader; the schema (`kind`, every key required, integral discrete fields) follows the TDD |
| `crates/core/src/params.rs` | Event Horizon `params.rs` | the descriptor-table shape, `round_sig`, text parsing; the table itself is Mutation's |
| `crates/editor/src/window.rs`, `library.rs` | Attractor, same files | the embedding code with both fixes, the preset-file library with its atomic save; names and extension changed |
| `crates/editor/src/port.rs` | Attractor `port.rs` | the `HostPort` contract and the loopback port; `load_patch`, `sample_rate` and the spectral telemetry ring are new, the panic button and trajectory telemetry are gone |
| `crates/editor/src/ui.rs`, `views.rs`, `tests/mut08_editor.rs` | Attractor `crates/editor/src/ui.rs`, `views.rs`, `tests/at08_editor.rs` | the control widgets, the gesture discipline, the preset browser and the test harness; the layout, the spectrogram (`spectrogram.rs`) and the transfer view (`transfer.rs`) are new |
| `crates/clap` (`src/`, `tests/`) | Attractor `crates/clap` for lifecycle, threads, ordering, editor handling and the test host; Event Horizon `crates/clap` for the effect audio path | see ADR 0005; the note, MIDI and controller code is not carried over; the XTEST input harness of the embedding test comes from Attractor's `at10_vst3_gui.rs` |
| `crates/vst3` (`src/lib.rs`, `src/util.rs`, `tests/`) | Attractor `crates/vst3` (`util.rs` nearly verbatim) and Event Horizon `crates/vst3` for buses, buffers and silence flags | see ADR 0005; no event bus, no MIDI mapping |
| `xtask`, `scripts/`, `.github/` | Attractor, same files; Event Horizon's `xtask` for WAV input and alignment | see `docs/verification/hosts-and-validators.md` |
| `AGENTS.md`, `CLAUDE.md`, `CONTRIBUTING.md`, `SECURITY.md`, `CODE_OF_CONDUCT.md` | Attractor, same files | the structure and the engineering rules; the product rules are Mutation's |

Everything under `crates/core/src/spectral/`, `engine.rs`, `events.rs`, `presets.rs`, `analysis.rs` and the
acceptance tests is original to this repository.

## Identities

Implemented as the TDD proposes (§2.1). They are the owner's to confirm before anything ships; after a release they
are immutable, because changing any of them breaks saved sessions.

| Identity | Value | Where |
|---|---|---|
| Display name | `Mutation` | `mut_core::PRODUCT_NAME` |
| Vendor | `leo-aa88` | `mut_core::VENDOR` |
| CLAP ID | `com.leo-aa88.mutation` | `mut_core::CLAP_ID` |
| VST3 processor class ID | `CEEB768E 753BEF14 55CB6EBB E98DEA0F` | `mut_core::VST3_PROCESSOR_CID` |
| VST3 controller class ID | `0C88D8EB C26B04EE 3300AAF0 F40AC3E6` | `mut_core::VST3_CONTROLLER_CID` |
| Parameter IDs and keys | 100…118, table in TDD §7 | `crates/core/src/params.rs` |
| State document | `mutation-state`, version 1 | `crates/core/src/state.rs` |
| Preset document | `mutation-preset`, version 1, extension `.mutationpreset` | same |
| Files and packages | `Mutation.clap`, `Mutation.vst3`, `mutation-<version>-<linux|windows>-x86_64` | `xtask` |

The two class IDs were generated once on 2026-12-22 from the operating system's random source (16 bytes each) and
compared with the class IDs of Event Horizon (`00414361…`, `637F70B6…`) and Attractor (`1CD9111E…` and its
controller): no collision. The vendor string and the CLAP ID keep the owner's `leo-aa88` prefix, as the siblings'
do, although the repository lives under `rawdawg-audio`; the siblings kept theirs through a repository transfer for
the same reason.

The golden values are asserted by `crates/core/tests/mut07_state.rs` (`golden_identities`).

## Dependencies

crates.io only, every version pinned with `=` in the manifests, `Cargo.lock` committed, no Git dependencies, no
plugin framework, no external spectral engine. Rust 1.99.0 (pinned in `rust-toolchain.toml`), edition 2021.

| Crate | Version | Used for | Licence |
|---|---|---|---|
| `realfft` (with `rustfft`) | 3.5.1 (6.4.1) | the real FFT primitive only; the STFT timeline, window, scaling, phase handling and every operator are Mutation's code | MIT / MIT OR Apache-2.0 |
| `serde`, `serde_json` (`float_roundtrip`) | 1.0.230, 1.0.157 | state and preset documents | MIT OR Apache-2.0 |
| `clack-plugin`, `clack-extensions`, `clack-host` (tests, tools) | 0.2.0 | CLAP bindings | MIT OR Apache-2.0 |
| `vst3` | 0.3.0 | VST3 bindings | MIT OR Apache-2.0 |
| `egui`, `egui-baseview`, `baseview`, `raw-window-handle`, `egui_kittest` (tests) | 0.37.0, 0.9.0, 0.4.2, 0.6.2, 0.37.0 | editor and its embedding | MIT OR Apache-2.0 (`raw-window-handle` also offers Zlib) |
| `hound`, `sha2`, `libloading` | 3.5.1, 0.11.3, 0.9.1 | tools: WAV files, checksums, loading the built plugins | Apache-2.0; MIT OR Apache-2.0; ISC (licence fields read from `cargo metadata` on 2026-12-22) |
| `x11rb` (Linux tests), `windows-sys` (Windows tests) | 0.14.0, 0.101.0 | the native test window | MIT OR Apache-2.0 |

`realfft::RealToComplex::process_with_scratch` and `ComplexToReal::process_with_scratch` were read in the registry
source before use: both work in caller-provided scratch and the inverse is unnormalized, which is why the `1/N` sits
in the analysis coefficients. That they do not touch the heap is measured, not assumed (`mut06_realtime`).

The complete transitive graph, its licences and the notices are checked by `cargo deny check licenses sources` and
generated into `THIRD-PARTY-NOTICES.md` by `cargo about`; the result of the last run is in
`docs/verification/hosts-and-validators.md`. No copyleft or commercially restricted dependency may be added without
owner review.

## Licence

`AGPL-3.0-or-later`, against the AGPL v3 text the owner placed in `LICENSE`, the same licence expression as the
three siblings. This is the TDD's proposal as implemented, not a legal determination: the licence, the legal
publisher and any signing identity are the owner's to confirm before distribution. Packages are unsigned and say so.

## What is not authorized

No remote repository was created or changed, nothing was pushed, tagged, released or signed, no package was
installed into the owner's profile, and no downloaded tool was run. The work exists in the local checkout only.
