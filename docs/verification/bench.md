# Benchmark (TDD §13, MUT-06 / MUT-12)

`cargo xtask bench --seconds 10`, Mutation 0.1.0.

**Informational, not the certification run.** This machine is WSL2 (a virtual machine sharing its CPUs with Windows): its numbers cannot certify a real-time deadline. The TDD's targets (48 kHz, 256 frames: p99 ≤ 1.6 ms, p99.9 ≤ 2.7 ms,
no block over the 5.333 ms deadline in 10 minutes) are defined for a dedicated, disclosed x64 machine driving a real
audio device. This is a software measurement: blocks are processed back to back on one thread at normal priority,
faster than real time, with whatever else the machine is doing. A block that took longer than its deadline here was
usually pre-empted by the operating system; with an audio device it would be an xrun.

## Machine

* CPU: 12th Gen Intel(R) Core(TM) i7-12650H (16 logical cores)
* OS: linux 5.15.167.4-microsoft-standard-WSL2
* CPUs this run was allowed on: 0-15
* Power: CPU frequency governor and power plan not readable from here (not recorded)
* The thread is not pinned: on a CPU with performance and efficiency cores the scheduler may move it between the two
  kinds during a run, which changes the time of the same work by a large factor from one scenario to the next.
* Load average of the machine when the run started (1, 5, 15 minutes): 0.75 2.89 4.84
* Compiler: Rust 1.99.0 (b940084d7 2026-09-28), target `x86_64-unknown-linux-gnu`, profile: release (opt-level 3, thin LTO, as in the workspace manifest)
* GUI: no editor is open; nothing is drawn

## What is measured

* **Patch:** the worst legal stereo stack: Warp Bend 1 (Shape 0.5), Replication 0.8, Diffusion 1 (Radius 12), Erosion 1,
  Phase Mutation 1, Feedback 0.96 (Drift 3), Protect 0.5, Mix 1. FFT size 2048, hop 512, at every sample rate.
* **Input:** a struck harmonic chord over broadband noise, different left and right.
* **Automation:** one parameter point every 32 samples of the stream (eight per 256 frames) at its sample offset, rotating
  over Shape, Pivot, Interval, Density, Evolution, Drift, Protect, Wet Gain and Seed, inside ranges that keep every
  operator at full work. The dense scenario sends 4096 points in every block, the admission limit.
* **Time:** wall clock around the process call alone (`Engine::process`, the plugin's `process`); building the host's
  buffers and event lists is outside. The first second of audio of each run is not timed.
* **Blocks with a hop:** blocks in which the stream position crosses a multiple of 512 samples, so an analysis frame
  completes and the whole spectral chain runs (for the engine in this process this is checked against its frame
  counter). With blocks of 256 frames that is every second block; with 1-frame blocks, one in 512.
* **Paths:** `core` is `mut_core::Engine` in this process with telemetry on and a reader draining it, as with an open
  editor. CLAP and VST3: `Mutation.clap` and `Mutation.vst3` of the verified package `dist/mutation-0.1.0-linux-x86_64`, loaded from disk and driven through `clap_entry` and `GetPluginFactory`. Their editor is closed, so they publish no telemetry.
* **Allocations:** heap allocations plus frees of this process during the timed calls, counted by this tool's allocator.
  It sees the engine in this process only; a plugin binary has its own allocator, which is checked by the counting
  allocator of `mut06_realtime`, `mut09_clap_abi` and `mut10_vst3_abi`, not here (n/a).

## Results

The worst stack at the primary configuration and at the other profiled rates and block sizes.

### All blocks

| Scenario | Path | kHz | Block | Deadline µs | Blocks | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Over deadline | Real-time factor | Events per block | Allocations |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| primary | core | 48 | 256 | 5333.3 | 1875 | 83.4 | 334.4 | 445.0 | 557.7 | 717.8 | 0 of 1875 | 34.1× | 8.00 | 0 |
| small block | core | 48 | 64 | 1333.3 | 7500 | 1.5 | 295.6 | 327.1 | 411.2 | 652.9 | 0 of 7500 | 35.3× | 2.00 | 0 |
| 96 kHz | core | 96 | 128 | 1333.3 | 7500 | 3.1 | 296.6 | 340.1 | 485.0 | 607.8 | 0 of 7500 | 18.7× | 4.00 | 0 |
| 192 kHz | core | 192 | 256 | 1333.3 | 7500 | 80.0 | 299.4 | 374.1 | 529.4 | 652.9 | 0 of 7500 | 9.6× | 8.00 | 0 |
| primary | CLAP | 48 | 256 | 5333.3 | 1875 | 33.1 | 300.6 | 354.5 | 528.2 | 591.1 | 0 of 1875 | 38.8× | 8.00 | n/a |
| small block | CLAP | 48 | 64 | 1333.3 | 7500 | 1.7 | 283.6 | 321.4 | 431.2 | 639.6 | 0 of 7500 | 36.4× | 2.00 | n/a |
| 96 kHz | CLAP | 96 | 128 | 1333.3 | 7500 | 3.3 | 279.4 | 325.7 | 443.4 | 629.6 | 0 of 7500 | 19.5× | 4.00 | n/a |
| 192 kHz | CLAP | 192 | 256 | 1333.3 | 7500 | 159.2 | 277.4 | 347.0 | 474.7 | 544.8 | 0 of 7500 | 10.4× | 8.00 | n/a |
| primary | VST3 | 48 | 256 | 5333.3 | 1875 | 28.6 | 301.5 | 350.6 | 496.4 | 624.3 | 0 of 1875 | 38.6× | 8.00 | n/a |
| small block | VST3 | 48 | 64 | 1333.3 | 7500 | 1.7 | 295.5 | 320.0 | 440.2 | 589.9 | 0 of 7500 | 34.8× | 2.00 | n/a |
| 96 kHz | VST3 | 96 | 128 | 1333.3 | 7500 | 3.4 | 285.8 | 331.0 | 476.8 | 791.7 | 0 of 7500 | 19.0× | 4.00 | n/a |
| 192 kHz | VST3 | 192 | 256 | 1333.3 | 7500 | 67.1 | 291.6 | 374.5 | 531.4 | 730.0 | 0 of 7500 | 9.7× | 8.00 | n/a |

### Blocks with and without a completed analysis hop

| Scenario | Path | kHz | Block | Blocks with a hop | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Blocks without | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| primary | core | 48 | 256 | 937 | 301.3 | 372.8 | 487.4 | 557.7 | 717.8 | 938 | 6.3 | 7.5 | 12.2 | 21.0 | 83.4 |
| small block | core | 48 | 64 | 938 | 285.6 | 338.5 | 400.0 | 553.9 | 652.9 | 6562 | 1.5 | 1.8 | 2.2 | 6.2 | 30.6 |
| 96 kHz | core | 96 | 128 | 1875 | 269.0 | 327.0 | 421.9 | 537.3 | 607.8 | 5625 | 2.9 | 3.6 | 5.2 | 16.9 | 30.7 |
| 192 kHz | core | 192 | 256 | 3750 | 272.6 | 319.7 | 420.5 | 547.2 | 652.9 | 3750 | 6.1 | 7.1 | 9.3 | 32.7 | 80.0 |
| primary | CLAP | 48 | 256 | 937 | 260.4 | 322.0 | 416.5 | 545.7 | 591.1 | 938 | 6.1 | 7.7 | 10.7 | 31.6 | 33.1 |
| small block | CLAP | 48 | 64 | 938 | 278.4 | 346.6 | 396.3 | 569.2 | 639.6 | 6562 | 1.7 | 2.2 | 2.9 | 16.5 | 159.9 |
| 96 kHz | CLAP | 96 | 128 | 1875 | 263.5 | 308.0 | 404.3 | 553.3 | 629.6 | 5625 | 3.2 | 3.9 | 5.6 | 26.9 | 105.6 |
| 192 kHz | CLAP | 192 | 256 | 3750 | 241.2 | 294.6 | 391.7 | 488.2 | 544.8 | 3750 | 6.0 | 7.6 | 10.8 | 57.0 | 159.2 |
| primary | VST3 | 48 | 256 | 937 | 260.6 | 313.2 | 425.3 | 538.4 | 624.3 | 938 | 5.9 | 7.6 | 11.6 | 28.5 | 28.6 |
| small block | VST3 | 48 | 64 | 938 | 292.1 | 337.9 | 428.9 | 583.6 | 589.9 | 6562 | 1.7 | 2.2 | 3.3 | 14.4 | 63.7 |
| 96 kHz | VST3 | 96 | 128 | 1875 | 271.0 | 320.4 | 422.5 | 548.4 | 791.7 | 5625 | 3.2 | 4.1 | 7.8 | 40.5 | 157.0 |
| 192 kHz | VST3 | 192 | 256 | 3750 | 266.9 | 312.5 | 417.7 | 618.3 | 730.0 | 3750 | 6.5 | 8.0 | 12.5 | 25.8 | 67.1 |

## Stress partitions and dense events (not a real-time claim)

With blocks shorter than a hop the whole spectral work of a frame still arrives inside one block: a 16-frame block has a
deadline of 333 µs and a 1-frame block of 20.8 µs, and the block that completes a hop cannot meet either. The
primary budget does not cover such partitions (TDD §13); the rows show what they cost. 4096 events in every block
is the admission limit, not a workload a host produces.

### All blocks

| Scenario | Path | kHz | Block | Deadline µs | Blocks | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Over deadline | Real-time factor | Events per block | Allocations |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 16-frame partition | core | 48 | 16 | 333.3 | 15000 | 0.4 | 0.5 | 294.8 | 351.2 | 547.7 | 19 of 15000 | 35.7× | 0.50 | 0 |
| 1-frame partition | core | 48 | 1 | 20.8 | 240000 | 0.1 | 0.1 | 0.1 | 288.1 | 599.5 | 471 of 240000 | 33.5× | 0.03 | 0 |
| dense events (4096 per block) | core | 48 | 256 | 5333.3 | 937 | 98.9 | 357.0 | 448.5 | 564.4 | 582.7 | 0 of 937 | 28.6× | 4096.00 | 0 |
| 16-frame partition | CLAP | 48 | 16 | 333.3 | 15000 | 0.5 | 0.7 | 283.0 | 348.6 | 585.9 | 21 of 15000 | 36.9× | 0.50 | n/a |
| 1-frame partition | CLAP | 48 | 1 | 20.8 | 240000 | 0.1 | 0.1 | 0.2 | 251.1 | 422.9 | 478 of 240000 | 32.7× | 0.03 | n/a |
| dense events (4096 per block) | CLAP | 48 | 256 | 5333.3 | 937 | 103.9 | 343.8 | 412.0 | 477.5 | 481.1 | 0 of 937 | 29.8× | 4096.00 | n/a |
| 16-frame partition | VST3 | 48 | 16 | 333.3 | 15000 | 0.5 | 1.0 | 297.5 | 378.9 | 688.7 | 34 of 15000 | 34.2× | 0.50 | n/a |
| 1-frame partition | VST3 | 48 | 1 | 20.8 | 240000 | 0.1 | 0.1 | 0.2 | 249.6 | 700.0 | 473 of 240000 | 34.4× | 0.03 | n/a |
| dense events (4096 per block) | VST3 | 48 | 256 | 5333.3 | 937 | 437.9 | 565.4 | 651.5 | 967.2 | 1009.8 | 0 of 937 | 14.4× | 4096.00 | n/a |

### Blocks with and without a completed analysis hop

| Scenario | Path | kHz | Block | Blocks with a hop | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs | Blocks without | p50 µs | p95 µs | p99 µs | p99.9 µs | Max µs |
|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|---:|
| 16-frame partition | core | 48 | 16 | 469 | 286.3 | 322.0 | 409.9 | 522.1 | 547.7 | 14531 | 0.4 | 0.5 | 0.6 | 1.6 | 14.0 |
| 1-frame partition | core | 48 | 1 | 469 | 288.4 | 334.9 | 454.9 | 565.3 | 599.5 | 239531 | 0.1 | 0.1 | 0.1 | 0.2 | 131.1 |
| dense events (4096 per block) | core | 48 | 256 | 468 | 334.6 | 396.0 | 514.7 | 564.4 | 582.7 | 469 | 33.5 | 38.8 | 62.7 | 95.6 | 98.9 |
| 16-frame partition | CLAP | 48 | 16 | 469 | 273.5 | 327.0 | 399.3 | 447.0 | 585.9 | 14531 | 0.5 | 0.6 | 0.9 | 3.3 | 76.2 |
| 1-frame partition | CLAP | 48 | 1 | 469 | 251.7 | 299.7 | 389.9 | 412.7 | 422.9 | 239531 | 0.1 | 0.1 | 0.2 | 0.5 | 96.4 |
| dense events (4096 per block) | CLAP | 48 | 256 | 468 | 298.2 | 359.3 | 442.2 | 477.5 | 481.1 | 469 | 47.3 | 59.3 | 89.4 | 100.0 | 103.9 |
| 16-frame partition | VST3 | 48 | 16 | 469 | 290.8 | 351.3 | 461.0 | 680.8 | 688.7 | 14531 | 0.5 | 0.7 | 1.1 | 3.0 | 93.2 |
| 1-frame partition | VST3 | 48 | 1 | 469 | 250.0 | 306.6 | 406.9 | 553.6 | 700.0 | 239531 | 0.1 | 0.1 | 0.2 | 0.4 | 105.1 |
| dense events (4096 per block) | VST3 | 48 | 256 | 468 | 484.1 | 604.3 | 685.2 | 967.2 | 1009.8 | 469 | 228.6 | 276.5 | 349.4 | 424.8 | 479.0 |

## Memory

* `Engine::memory_bytes()` of a mono engine: 504926 bytes (493.1 KiB), allocated at preparation, the same at every sample rate and block size (FFT plans excluded).
* `Engine::memory_bytes()` of a stereo engine: 504926 bytes (493.1 KiB), allocated at preparation, the same at every sample rate and block size (FFT plans excluded).
* The benchmarked stereo engine reported 504926 bytes.

## Against the TDD §13 targets (48 kHz, 256 frames)

* core over 10 s of audio: p99 0.445 ms (within the target); p99.9 0.558 ms (within the target); 0 of 1875 blocks over the 5.333 ms deadline (within the target).
* CLAP over 10 s of audio: p99 0.354 ms (within the target); p99.9 0.528 ms (within the target); 0 of 1875 blocks over the 5.333 ms deadline (within the target).
* VST3 over 10 s of audio: p99 0.351 ms (within the target); p99.9 0.496 ms (within the target); 0 of 1875 blocks over the 5.333 ms deadline (within the target).

The target is defined over 10 minutes of audio; this run measured 10 s per scenario (`--target-minutes 10` runs the full length).

Whatever the lines above say, this run was made on WSL2 (a virtual machine sharing its CPUs with Windows) and is not the dedicated-hardware measurement the gate asks for.

Load average when the run ended: 0.81 2.80 4.78. Other work on the machine during a run shows up in the upper percentiles and in
the count of blocks over the deadline; a run with a load average well above 1 is not a measurement of the plugin alone.
