# Mutation

An experimental spectral transformation effect. Mutation takes the audio you feed it apart into
short-time spectra, reshapes their magnitude, frequency and phase structure, and puts audio back
together: a guitar note bent into inharmonic metal, a voice with holes sweeping through it, drums
that dissolve into drifting fragments with their attacks kept.

Mutation is an ordinary third-party **effect** plugin, to be distributed as **CLAP** and **VST3**
for **Windows x64** and **Ubuntu x86_64**. It follows the structure of its siblings
[Event Horizon](https://github.com/rawdawg-audio/event-horizon),
[Attractor](https://github.com/rawdawg-audio/attractor) and
[Mandelbrot](https://github.com/rawdawg-audio/mandelbrot) and is developed against
[rawDAWg](https://github.com/rawdawg-audio/rawDAWg) as a reference host, but it does not depend on
any of them, is not part of them, and is meant to work in any CLAP or VST3 host. Put it after an
instrument or on a track like any effect; put a reverb after it if you want one. It has none.

> **Status: in development. Not released, and not release-ready.** What exists, what was run, with
> which result, and what is still open is in [PROGRESS.md](PROGRESS.md) and
> [docs/verification/](docs/verification/README.md). The development machine has no sound device:
> every statement about Mutation's sound in this repository is a measurement or a hypothesis, not
> a judgement, until the owner has listened (gate MUT-15). The name, the plugin identities and the
> licence are proposals awaiting the owner's confirmation.

## What it does

One fixed analysis (2048-sample frames, 512-sample hop) feeds six operators in one fixed order.
Each can be used alone or stacked, and every one is neutral at zero.

| Operator | What it does to the spectrum |
|---|---|
| **Warp** | Moves frequencies. *Bend* spreads or compresses frequency ratios around a pivot (harmonic sounds turn inharmonic). *Translate* shifts everything by the same number of hertz. *Mirror* reflects the spectrum around the pivot. |
| **Replication** | Copies the spectrum up and down by an interval of 1 to 24 semitones. |
| **Diffusion** | Smears each partial over its neighbours, up to 12 bins to each side. |
| **Erosion** | Cuts moving holes: a seeded pattern sweeps through the spectrum at the Evolution rate. |
| **Phase Mutation** | Rotates phases with a second moving pattern: timbre stays, time structure blurs. |
| **Feedback** | Feeds the previous spectral frame into the next, optionally drifting up or down: trails and glissandi that cannot run away. |

Then **Protect** blends the untouched spectrum back in on detected attacks, **Wet Gain** and a
ceiling act on the wet signal only, and **Mix** and **Bypass** blend with the dry signal, which is
delayed to line up exactly.

What it is honest about:

- **Latency is 2048 samples** (42.7 ms at 48 kHz), always, reported to the host. Fine for mixing
  and sound design, not for playing through live.
- **It is not a clean pitch shifter.** Moved partials land on the right frequency, but dense or
  fast material is coloured, and transformed attacks smear over the analysis window. That
  character is the effect. [ADR 0003](docs/adr/0003-stft-and-phase.md) has the measurements.
- **It never makes sound out of silence**, the feedback is bounded by construction
  ([ADR 0004](docs/adr/0004-operators-and-bounds.md)), and the tail always ends.
- **Same input, same patch, same seed: same output**, however the host cuts its blocks.

Not in 0.1, on purpose: sidechain or vocoder, frequency grids or microtonal quantization, spectral
freeze, variable FFT size or latency, a modular graph, MIDI, tempo sync, other formats or
platforms. The [design contract](Mutation-TDD.md) lists the scope and every acceptance gate.

## Build and try it

Requirements: Rust 1.99.0 (pinned by `rust-toolchain.toml`; `rustup` installs it on first use).
On Ubuntu the editor needs a C toolchain and the X11 and OpenGL development packages (the list
CI installs; [CONTRIBUTING.md](CONTRIBUTING.md) has the details):

```bash
sudo apt install build-essential pkg-config libx11-dev libx11-xcb-dev libxcb1-dev libxcursor-dev libgl1-mesa-dev libegl1-mesa-dev
```

No audio device is needed to build, test or render.

```bash
cargo build --workspace --release --locked
cargo test --workspace --locked --no-fail-fast          # embedding tests need a display
```

Hear it without a host (writes 32-bit float WAVs; nothing is normalized):

```bash
cargo xtask render --preset "Shattered Glass" --input chord --seconds 12 --out artifacts/glass.wav
cargo xtask render --preset "Inward Spiral" --input-file guitar.wav --out artifacts/spiral.wav
cargo xtask listen --out artifacts/listening --manifest docs/verification/listening-manifest.md
```

`--input` takes one of the built-in synthetic stimuli (`sine`, `offbin`, `stack`, `chord`,
`impulses`, `chirp`, `noise`, `drums`, `guitar`, `voice`, `attractor`, `fractal`); `--input-file`
takes your own mono or stereo WAV at 32 kHz to 192 kHz (it is processed at its own rate; nothing
is resampled).

Build an installable package and check it:

```bash
cargo xtask package
cargo xtask abi-smoke --package dist/mutation-0.1.0-linux-x86_64 --expect-version 0.1.0
cargo xtask install --from dist/mutation-0.1.0-linux-x86_64     # to ~/.clap and ~/.vst3; refuses to overwrite without --force
```

Packages are **unsigned** development builds. A package directory contains `Mutation.clap`, the
`Mutation.vst3` bundle, `LICENSE`, `THIRD-PARTY-NOTICES.md`, `INSTALL.txt` and `SHA256SUMS`.
On Windows the same commands produce `mutation-0.1.0-windows-x86_64` and install to the per-user
`%LOCALAPPDATA%\Programs\Common\CLAP` and `…\VST3` folders.

## Using it

[docs/USER_GUIDE.md](docs/USER_GUIDE.md) explains every control, the factory presets, what each
readout means and how to route it. In short: insert Mutation on a track or after an instrument,
pick a factory preset, and turn **Mix** down or **Protect** up if you want more of the original.

## Repository

| Path | |
|---|---|
| `crates/core` | The engine: STFT, operators, parameters, state, presets, thread transport. No host or UI dependency, no `unsafe`. |
| `crates/editor` | The shared editor (egui), embedded in the host's window. |
| `crates/clap`, `crates/vst3` | The two thin plugin adapters. |
| `xtask` | `render`, `listen`, `bench`, `soak`, `package`, `install`, `abi-smoke`. |
| `docs/adr` | Decisions: scope and identities, invariants, the STFT and phase handling, the operators and their bounds, the state and thread contract. |
| `docs/verification` | Evidence: the gate table, measurements, logs, screenshots. |

Contributing: [CONTRIBUTING.md](CONTRIBUTING.md); agents: [AGENTS.md](AGENTS.md); security:
[SECURITY.md](SECURITY.md).

## Licence

AGPL-3.0-or-later (proposed; see [ADR 0001](docs/adr/0001-scope-identities-license.md)). The text
is in [LICENSE](LICENSE); the licences of the libraries Mutation is built with are in
[THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
