# The rawDAWg journey (MUT-14)

Mutation in an unmodified rawDAWg, driven through real X11 pointer input by `scripts/rawdawg_journey.py`
(which uses `scripts/rawdawg_drive.py`). Run on 2026-12-23 on the development machine (WSL2 with WSLg, software
OpenGL, no sound card: rawDAWg's device is ALSA `null`).

**Nothing here is a listening result.** Every "plays" is a meter reading in a screenshot, a number computed from a
file, or the plugin's own editor showing the audio the host fed it.

## What was run

| | |
|---|---|
| Host | `rawdawg 0.1.0`, the existing release binary of the local checkout, built from `f7c2b1af0fd4ac53cc9a67c50ba73fc96ab1e639` (clean checkout at the time of the run; nothing in it was changed, rebuilt or committed) |
| Plugin | `dist/mutation-0.1.0-linux-x86_64` (checksums in [README.md](README.md)), copied into scratch `~/.clap` and `~/.vst3` |
| Isolation | `HOME`, `XDG_CONFIG_HOME`, `XDG_DATA_HOME`, `XDG_CACHE_HOME`, `XDG_STATE_HOME`, the plugin catalogue and every project copy inside a scratch directory; the owner's rawDAWg settings, catalogue and projects were not read or written |
| Source | rawDAWg's own synth on a mixer channel, Mutation as that channel's insert |
| Command | `python3 scripts/rawdawg_journey.py --rawdawg-bin <rawDAWg>/target/release/rawdawg --rawdawg-src <rawDAWg> --package dist/mutation-0.1.0-linux-x86_64 --scratch <scratch> --out docs/verification/screenshots --insert-page-click 284,651 --insert-editor-click 548,266 --editor-window '^Mutation$'` |
| Result | exit 0: 47 checks passed, 0 failed, 2 host findings, 2 measurements not possible. Log: [logs/rawdawg-journey.txt](logs/rawdawg-journey.txt) |

## Results, both formats

| Step | CLAP | VST3 | Evidence |
|---|---|---|---|
| Scan: listed as an **effect** with an editor, not an instrument, not quarantined; name, vendor, version as declared | pass | pass | log, step 1 |
| Insert after the host's synth, open the project with a saved non-default state | pass | pass | `rawdawg-<fmt>-1-opened.png`: the insert strip shows "Mutation", "2048 fr", and the mixer header "output latency 2048 frames (42.7 ms)" |
| Play: the insert's strip and the master show level; 8 s after Stop both are dark (the tail ended) | pass | pass | `…-2-playing.png`, `…-3-stopped.png` |
| Save from the host's File menu: the project file is rewritten and holds Mutation's state exactly as given (every parameter) | pass | pass | `…-4-saved.png` (status line "Saved …"), the saved `project.json` |
| Reopen the saved project, play, stop, save again: same state | pass | pass | `…-5-reopened-playing.png`, `…-6-reopened-stopped.png` |
| Open Mutation's own editor from the host ("Open plugin window" on the insert's page) while the pattern plays | pass | pass | `…-7-editor-playing.png`, `…-8-editor-playing-later.png`: the embedded editor shows the restored patch (Mirror, pivot 1600 Hz, seed 103), an input spectrogram with its loudest band near 323 Hz and a wet spectrogram with its loudest band near 3.05 kHz, input and output meters around −7 dB, and the picture moves between the two grabs |
| The host's own bypass of the insert: the strip still carries the source | pass | pass | `…-9-bypassed-playing.png` |
| The host's generic parameter page lists all 19 parameters with Mutation's value text | seen | seen | the page behind the editor in the same run (`Warp Mode: Mirror`, `Pivot 1600.0 Hz`, `Seed 103`, …) |

The editor screenshots taken in the host show many telemetry gaps ("gaps 142, frames dropped 12 894"). That is this
host on this device: ALSA `null` takes samples as fast as they are made, so the audio thread runs many times faster
than real time and produces frames faster than a 30 Hz editor can read a 64-frame ring. The editor shows it as what
it is. On a real-time device a frame arrives every 10.7 ms and the ring is not expected to fill; that has not been
observed, because there is no such device here.

## Not run, and why

| What | Status | Why |
|---|---|---|
| Offline export with Mutation in it; latency compensation measured in the export | **NOT RUN (host)** | this rawDAWg build renders offline without the third-party insert: see [rawdawg-host-findings.md](rawdawg-host-findings.md), finding 1 |
| Latency compensation measured on live audio (impulse or null against an unprocessed path) | **NOT RUN** | no way to capture the host's live output here (the device discards it). What was observed: the host reads and displays the reported latency of 2048 frames |
| Changing controls through Mutation's editor inside the host, and through the host's controls, with the effect on the audio measured | **NOT RUN** | the journey does not drive controls yet; the editor's controls are exercised by `mut08_editor` and through both real ABIs by `mut09_clap_editor_path` and `mut10_vst3_gui` |
| Mandelbrot or Attractor as the source, Event Horizon after Mutation | **NOT RUN** | optional in the contract; the script takes `--instrument` and `--effect-after` |
| The journey on Windows | **NOT RUN** | needs a disposable Windows account or an isolated profile and the owner's go-ahead |
| An independent format-capable host (not rawDAWg) | **NOT RUN** | none is installed on this machine |
| Anything heard | **NOT RUN** | no sound device |

## Reproducing

The script takes every path as an argument and refuses a scratch directory that is not empty. `--self-test` checks
its file handling and measurements without a host. The two click positions are those of this host build's default
1440×900 window in its "mixer" layout: the insert's name in the Inserts panel (opens the insert's page), then
"Open plugin window". On another build, grab the window with `scripts/rawdawg_drive.py … "grab:^rawDAWg=/tmp/x.png"`
and read the positions off the picture; a moved control shows up as a failed check, not as a pass.
