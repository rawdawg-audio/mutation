# Host findings (rawDAWg)

Observations about the reference host made while verifying Mutation. They are properties of the host build that was
run, recorded so that nobody mistakes them for properties of the plugin or works around them inside the plugin.
Mutation contains no host-specific code. rawDAWg was not modified.

Host: `rawdawg 0.1.0` built from `f7c2b1af0fd4ac53cc9a67c50ba73fc96ab1e639`, run on 2026-12-23 with a scratch home.

## 1. The offline render does not run a third-party insert

**Observed.** `rawdawg --headless-render <project> --output <wav> --mode pattern --tail 2` produces bit-identical
files for the same project (a) without an insert, (b) with Mutation inserted in its neutral default state and
(c) with Mutation inserted with a patch that mirrors the whole spectrum around 1.6 kHz (peak 0.4313 in all three,
residual exactly 0), for the CLAP and for the VST3 build. In live playback of the same projects the insert is
loaded, receives the audio and processes it (its editor shows the input and the mirrored wet spectrum).

**Consequence.** Whether this host compensates Mutation's 2048-frame latency in an export, and what Mutation
sounds like in an export, cannot be measured on this build. The journey reports both as NOT RUN.

**Not a plugin defect.** The plugin is never called in that path. The siblings recorded the same behaviour on
earlier rawDAWg revisions; it was rechecked here rather than assumed, and it still holds at this revision.

**Minimal reproduction** (any third-party effect, nothing specific to Mutation): a project with the host's synth on
a mixer channel and one CLAP or VST3 effect with an audible setting as that channel's insert; render it with
`--headless-render`; compare with the render of the same project without the insert. The files are identical.

## 2. Saving does not advance the project's `revision` field

**Observed.** After File → Save the status line says "Saved <path>" and `project.json` is rewritten with the
plugin's state in it, but its `revision` field stays 0 (also after a second save of the reopened project).

**Consequence.** None for the plugin. The journey originally took `revision >= 1` as proof of a save (a sibling's
journey did, on an older host); it now checks that the file was rewritten. Recorded so the next reader of a
sibling's script does not read a failed check as a plugin problem.

## 3. Telemetry gaps in the editor on the ALSA `null` device

**Observed.** With rawDAWg's device set to ALSA `null` (the only device on the development machine) the audio
thread runs far faster than real time, and Mutation's editor reports thousands of dropped telemetry frames.

**Consequence.** The editor's gap display works as designed. Whether the 64-frame ring ever fills on a real-time
device is unverified.

## Read from the host's source, not observed by running

From the VST3 adapter's author, reading rawDAWg at the same revision: the host connects component and controller
through `IConnectionPoint`, always asks for a stereo → stereo arrangement, requires `setProcessing` to return
`kResultOk`, and performs a parameter flush as "activate at 48000/64 without buses, process 0 samples, deactivate".
The VST3 ABI test covers that flush sequence. The host records `restartComponent` flags and does not act on them.
