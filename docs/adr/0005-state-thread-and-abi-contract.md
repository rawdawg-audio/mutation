# ADR 0005 — State, events, threads and the ABI contract

Status: accepted · 2026-12-22
Contract: [Mutation-TDD.md](../../Mutation-TDD.md) §6, §7, §8, §10 · Gates MUT-05, MUT-06, MUT-07, MUT-09, MUT-10
Code: `crates/core/src/{events,engine,rt,state,params}.rs`, `crates/editor/src/port.rs`, `crates/clap`, `crates/vst3`

## Scope

What crosses the boundary between a host and the engine, in which order, on which thread, and what happens when it
is malformed. The adapters translate; they hold no parameter range, no state format and no DSP of their own.

## Parameters

Nineteen parameters, IDs 100…118, defined once in `crates/core/src/params.rs` with the ranges, defaults and
transitions of TDD §7. Canonical values are **plain** (physical) `f64`s everywhere: in the engine, in the
transports, in state documents. CLAP exposes the plain ranges directly. VST3 speaks normalized values and converts
at its boundary with `ParamDesc::to_plain` / `to_normalized`:

* linear: `plain = min + n·(max − min)`; logarithmic (Pivot, Evolution): `plain = min·(max / min)^n`; both rounded
  to 12 significant digits so a value that went through a normalized round trip reads back as what was set;
* stepped (Warp Mode: 3 values, Seed: 65 536 values, Bypass: 2): `plain = round(min + n·(max − min))`,
  `n = (plain − min) / (max − min)`, step count `max − min`. Every one of the 65 536 seeds survives the round trip
  (unit test `every_step_of_stepped_parameters_survives_normalization`).

Incoming values: NaN and infinities are ignored (in an event set they reject the set, see below); finite values are
clamped; stepped values are rounded half away from zero. Text: `format_plain` and `parse_plain` are the only
formatter and parser, used by both adapters, the editor and the tools.

## Events

The engine's one event type is `TimedEvent { offset, id, value }`: set parameter `id` to plain `value` before the
sample at `offset`. Adapters fill a preallocated array of 4096 of them per call.

* **Order.** Events are applied in the order given. CLAP delivers a time-ordered list and the adapter keeps its
  order for events on the same sample. VST3 delivers one queue per parameter; the adapter merges all points by
  sample offset, then by parameter ID, and within one queue the later point of the same offset wins.
* **Offsets.** An event takes effect on its own sample: the smoother's first step toward the new target is part of
  that sample. `offset == frames` is the end boundary of the block and is admitted: the target (and what a query
  returns) changes at once, the sound from the first sample of the next block, bit-identically to sending the event
  there at offset 0 (`mut05_timeline`). An offset beyond that is malformed. What each ABI itself says about an
  offset equal to the block length is recorded with the adapters' findings below.
* **Admission is all-or-nothing.** A set with more than 4096 entries, an offset beyond the block, an offset smaller
  than its predecessor's, or a non-finite value is rejected as a whole before any of it is applied:
  `rejected_event_sets` is incremented, `ProcessStatus::events_rejected` is returned, and the block is processed
  with the previous patch. The check looks at no more than 4097 entries.
* **Unknown IDs** are well-formed: ignored and counted (`ignored_events`); the rest of the set applies. Events of
  other kinds (notes, MIDI, transport) never reach the engine; the adapters skip them and count them toward the
  4096 cap. Mutation has no note port and no event bus.
* **Zero frames.** `Engine::flush` (and a `process` call with empty buffers) applies events at offset 0 and moves
  no time: targets and queries change, the timeline does not.
* **Spectral granularity.** Continuous parameters glide per sample from the event's sample on. Mix, Wet Gain,
  Bypass and the pattern clock use the glide on every sample. The spectral controls are read from their smoothers
  when an analysis frame completes, every 512 samples of the absolute stream. This is what "sample-accurate" means
  here and the user guide says so; the engine does not pretend to update a spectrum between frames.

## State and presets

One strict UTF-8 JSON document (TDD §8), at most 64 KiB, the same bytes for CLAP state, both VST3 streams and the
tools:

```json
{ "kind": "mutation-state", "version": 1, "params": { "warp_mode": 0, "warp_mix": 0.0, … "bypass": 0 } }
```

A preset is `kind: "mutation-preset"` with a `name` (1 to 128 bytes, no control characters, no surrounding
whitespace), an optional `description` (at most 512 bytes) and the same `params`. Validation is of the whole
document before anything is applied: every key required, unknown and duplicate keys rejected at both levels,
`version` an integer token equal to 1, numbers finite and inside their range, stepped values integral (written
`2026` or `2026.0`), nothing clamped or rounded, nothing after the closing brace but whitespace. Continuous values
are written with the shortest text that reads back to the same `f64`; stepped values as integers; keys in schema
order; `−0.0` is written as `0.0` so equal patches give equal bytes. The document holds the patch and nothing else:
no delay, overlap, phase, feedback memory, pattern clock, meter, sample rate, window size or file path.

## Threads

The audio thread alone owns and mutates the `Engine`. Everything else reaches it through `crates/core/src/rt.rs`,
whose audio side is atomics only:

| Transport | Direction | Rule |
|---|---|---|
| `SharedParams` | any → any | the current plain patch as the host reads it and as a save writes it |
| `EditBacklog` → `EditQueue` | editor → audio | bounded; a gesture is accepted whole or refused whole, a value may replace the newest queued value of its parameter, the single-producer single-consumer queue is wait-free on both sides |
| `RestoreMailbox` | main → audio | a whole patch under a sequence lock: taken complete or not at all, with the restore count as its tag |
| `SharedMeter` | audio → editor | peaks accumulate until read, the rest is one block's set under a sequence lock; a reader that collides gets nothing this time |
| `TelemetryRing` | audio → editor | 64 pooled spectral frames; published only while an editor has enabled it; a full ring drops the frame and counts it |

**Ordering rules** (Attractor's, kept):

1. A state load is parsed and validated on the main thread; only a valid patch is published to `SharedParams` and
   posted to the mailbox with the incremented restore count. An invalid document touches neither.
2. The audio thread takes a posted patch at the start of its next block and applies it with `Engine::load_patch`:
   one coherent set, history kept, each control gliding with its usual transition. Then it applies queued editor
   edits of the current generation, then the block's host events at their offsets. So a later automation event wins
   over a restore, and a restore wins over an edit made before it.
3. Every editor edit carries the restore generation it was made in. Against the audio thread's current generation
   an edit is *current* (applied), *stale* (made before a restore that has since been taken: dropped) or *ahead*
   (made after a restore the audio thread has not taken yet: it waits). The generation tag has 16 bits; Attractor's
   6 bits were widened because a host stepping through presets while the transport is stopped could post more than
   31 restores between two audio blocks and leave an edit "ahead" for ever (limitation 11 of ADR 0002).
4. A save or a parameter query at any moment returns `SharedParams`: after a load it is the loaded patch at once,
   pending or not; after a zero-frame flush it includes the flushed values. It is never a mixture of two patches
   for longer than the store loop of one `set_all`, and a document is always serialized from one `snapshot`.
5. Deactivation settles a restore the audio thread never took (`settle_untaken_restore`), so a load followed by a
   stop is not lost; activation builds the engine from `SharedParams` and skips what the mailbox holds.
6. The audio thread never drops the last reference to anything: the engine, the telemetry ring and the shared
   state are created and released on the main thread.

**Reset** (`Engine::reset`, the formats' reset or re-activation) clears every history and puts the smoothers on
the patch. It does not change the patch. A host transport stop is not a reset.

**Editor-initiated patch load** (`HostPort::load_patch`, used for factory and user presets and "Defaults"): the
whole patch goes through the mailbox like a restore, so the engine receives one set at one block boundary, and the
host is told the values changed from the thread it allows. It is not sent as nineteen gestures. How each format
reports it to the host is in the adapters' findings below.

## What "quiet" allows

`Engine::is_quiet()` (also `ProcessStatus::quiet`) is true only when the input history, the overlap, the feedback
memory and the dry delay are exactly zero. Only then, with silent input and no smoother moving, may the CLAP
adapter return `SLEEP`; VST3 output silence flags are set only for channels whose samples in the block were all
exactly zero. Bypass is a parameter: the plugin keeps processing, aligned and with the same latency, and neither
format reports a different latency while bypassed.

## Verification

Core: `mut05_timeline` (9 tests), `mut06_realtime` (5), `mut07_state` (7), the unit tests of `events.rs`, `rt.rs`,
`state.rs`, `params.rs`. Adapters: `mut09_clap_*`, `mut10_vst3_*` and `cargo xtask abi-smoke`. The adapters'
decisions about their ABIs (offset equal to the block length, flush, sleep and silence flags, how a patch load is
reported, panic containment) are recorded below from the code and the binding sources that were read.

## Adapter findings

### Both adapters

* **At rest, not only quiet.** `Engine::is_quiet()` is about sound; `Engine::is_at_rest()` adds motion: no smoother
  moving, the Warp mode fade complete on the requested mode, the pattern on the requested seed with no glide in
  flight. A host must not be told it may stop calling while one of those still has frames to run, or they would
  play out on the first audio after the pause.
* **Two deviations from Attractor's ordering code**, made because the editor is a second whole-patch writer here
  (`HostPort::load_patch`):
  1. *Generation guard on the store.* The audio thread's writes to `SharedParams` are skipped once a newer patch
     has been posted, and posting, saving and activation step around the audio thread's write section. The audio
     side stays wait-free. Without it a save could mix two patches, or automation published late could land on a
     patch that had just been loaded.
  2. *Superseded edits are dropped.* A queued edit older than a patch that is posted but not yet taken is dropped
     instead of being applied and reported for one block; otherwise the host would be told a value the patch it
     just re-read no longer has.

### CLAP (`crates/clap`)

* **Classification and ports.** `audio-effect` features; one main input and one main output; `audio-ports-config`
  with two configurations, stereo (ID 2, default) and mono (ID 1), selected while deactivated; no note port. The
  port configuration is not part of the state.
* **`time == frames`.** Admitted as the end boundary. The pinned `clap-sys` 0.5.0 carries the header's fields but
  not its prose, and `clack` 0.2.0 never checks an event's time, so nothing in the pinned sources forbids it; the
  engine's rule (first sample of the next block) applies. A time beyond the block rejects the set. In a flush every
  time must be 0.
* **Admission.** Every host event is handed to the engine: parameter values with their ID and plain value, every
  other kind (notes, MIDI, modulation, transport) as an entry with an ID no parameter has, so the engine validates
  order and range of the whole list and counts them in `ignored_events`. A list longer than 4096 is not traversed;
  a null event, an event shorter than its header or a parameter event of the wrong size is malformed; both are
  given to the engine as a set it always rejects, so `rejected_event_sets` counts them. A non-finite value rejects
  the set (Attractor dropped the single event; the TDD asks for the transaction).
* **Buffers.** Classified by address, because `clack`'s pairing only recognises same-index in-place buffers. In
  place and fully separate buffers are processed directly; any other aliasing (swapped, half shared, shifted) is
  copied through a 4096-frame scratch in chunks with the events rebased after the whole set was validated. Refused,
  with the outputs zeroed, the constant mask set and `CLAP_PROCESS_ERROR`: overlapping outputs, an output that
  starts above an overlapping input in a block longer than the scratch, 64-bit-only buffers, null channels, a wrong
  channel count. **A refused block is the one path in `process` that allocates**: `clack` formats and logs the
  error. It is reached only when the host breaks the port contract, and a test asserts the allocation guard sees it.
* **Sleep.** `CLAP_PROCESS_SLEEP` only for a block whose input and output were all zero on an engine that was quiet
  before it and is still quiet and settled after it, with nothing queued and nothing owed to the host; the constant
  mask is set only for such a block. `CLAP_PROCESS_TAIL` is not used; the tail extension reports `TAIL_FRAMES`.
* **Editor patch load.** `HostPort::load_patch` posts through the restore mailbox, so the engine gets one set at
  one block boundary; the host is told on its main thread (`rescan(VALUES)`, `state.mark_dirty`) through a
  callback requested at the editor's next `frame_done`. It is refused for a non-canonical patch and while an editor gesture is open. It advances the
  edit generation but is not counted as a host restore.
* **The port only queues.** `begin`, `set`, `end` and `load_patch` of the editor's port never call the host: they
  queue and leave a note. The wake-ups a host may need are made from `HostPort::frame_done`, once per editor frame
  and outside every port method: `request_callback` when nobody is going to take the queued edits (the plugin is
  inactive, asleep, or no audio block ran between two editor frames with edits), and `request_process` plus
  `request_callback` after a patch load. The main-thread service timer makes the same check, so an edit is not left
  waiting when the editor stops drawing. `mut09_clap_editor_path` asserts that no port method reaches the host.
* **X11 parent.** A handle wider than 32 bits is refused, as in the VST3 view, not cut down to another window's ID.
* **Panics** are contained by `clack`'s wrappers and do not cross the ABI.

### VST3 (`crates/vst3`)

* **Two classes**, a processor (`kVstAudioEffectClass`, sub-categories `Fx|Modulation|Filter`) and a separate
  edit controller, with the class IDs of ADR 0001; `classFlags = 0`. They share memory only through a link set up
  with a plugin-owned `IMessage` over `IConnectionPoint`; without the link each half still works on its own.
* **Buses.** One audio input, one audio output, no event bus. `setBusArrangements` accepts mono → mono and
  stereo → stereo and nothing else, and not while active. 32-bit samples only.
* **`sampleOffset == numSamples`.** Admitted as the end boundary, by the engine's rule. **Open point:** the pinned
  `vst3` 0.3.0 binding carries no documentation comments and the SDK headers are not on the development machine,
  so the SDK's own wording on an offset equal to the block length was not read. The behaviour is tested
  (bit-identical to offset 0 of the next call); whether a conforming host ever sends it is unverified.
* **Merge and admission.** At most 4096 queues and 4096 points are examined, in preallocated arrays, sorted by
  offset, then parameter ID, then arrival. A null queue, a failed `getPoint`, a negative count, a non-finite value,
  a bad offset or more than 4096 points make the engine reject the whole set and count it; the call still returns
  `kResultOk` and the audio continues with the previous patch.
* **Flush.** A call with `numSamples == 0` is a parameter flush and its buffers are not looked at.
* **Buffers.** In place, separate and exactly exchanged channels are processed (the exchanged case through a
  1024-frame scratch in chunks). A missing input bus is silence in. Partially overlapping buffers, wrong channel
  counts and null outputs return `kInvalidArgument` with every writable output zeroed and flagged, before anything
  of the call is taken. 64-bit buffers are zeroed and refused.
* **Silence flags.** A channel's output flag is set only when the engine is quiet and every sample of that channel
  in the call is exactly zero. Input silence flags are ignored; the samples decide.
* **Lifecycle.** Latency 2048 and tail `TAIL_FRAMES`, constant. `setActive(1)` always builds a fresh engine on the
  calling thread; `setProcessing` has nothing to do and returns `kResultOk`.
* **Parameter text.** `units` come from the descriptor and the value string has that unit stripped
  (`"1000.0"` with unit `"Hz"`), because hosts append the unit to the number; text without a separate unit
  (`"50.0 %"`, `"Mirror"`) is unchanged. Both forms parse.
* **State queries.** A four-thread test found a torn state with Attractor's scheme: `getState` could return a
  mixture of two patches when a second load landed while the audio thread was republishing the first. Here a load
  only posts the patch and keeps it on the non-real-time side; while active the audio thread is the only
  whole-patch writer of the store and marks a post as applied after republishing it; `getState` answers with the
  posted patch until then. (Attractor's VST3 adapter has the same window. That is for its owner to know.)
* **Editor patch load is not fully atomic end to end.** With the link, the patch goes to the same mailbox as
  `setState` and the engine applies it as one set at the next call boundary. The host is then told with one whole
  begin/perform/end per changed parameter on the thread it allows. Accepted limitations:
  1. the host echoes those values back as ordinary parameter points after the mailbox was taken; they are the same
     values only as far as the host's normalized round trip is exact (stepped values always; continuous values to
     12 significant digits in a host that keeps `f64`, less in one that keeps `f32`);
  2. two loads within one host round trip can leave the engine on the first patch's values for one or two calls;
     the final state is always the last load;
  3. an edit already handed to the host lands after the loaded patch; the load's own echo for that parameter
     follows and wins;
  4. without the link only the per-parameter path exists.
  A load during an open gesture or with a full backlog is refused and changes nothing.
  `restartComponent(kParamValuesChanged)` is not used: a host that ignores the flag would keep a stale view.
* **Editor view.** X11 (`X11EmbedWindowID`, with the host's `IRunLoop` timer) and Win32 (`HWND`). Who calls the host
  is fixed per editor when it is created. Two deliberate differences from Attractor: an X11 parent handle wider than
  32 bits is refused instead of truncated to another window's ID, and `IPlugFrame::resizeView` is wired to the
  editor's resize request.
* **Panics.** None by design on the audio path. The binding's thunks are `extern "system"`, so a panic that
  escaped would abort the process rather than unwind into the host; this matches Attractor.

### The editor's window (`crates/editor/src/window.rs`)

A defect inherited from the siblings' embedding code was found and fixed here: when the creation of the editor
window failed after the GL stack had been loaded (reproduced with an X11 parent that does not exist), the toolkit
unloaded the GL libraries again with their per-thread destructors still registered, and the process died with
SIGSEGV when the next thread exited, although the call had returned an orderly error. The libraries are now pinned
by a helper for the duration of the creation (`pin::Watch`), and
`mut08_editor_open::a_failed_open_on_a_missing_x11_parent_leaves_the_process_alive` fails without it. Attractor,
Mandelbrot and Event Horizon use the same creation path and presumably have the same defect; that is for their
owner to know.
