# ADR 0002 — Invariants, failure model, accepted limitations, verification layers

Status: accepted · 2026-12-22
Contract: [Mutation-TDD.md](../../Mutation-TDD.md) §3–§6, §11, §13

A review judges a finding against this document: a counter-example to an invariant or to the failure model is a
defect; a scenario listed under accepted limitations is not.

## Invariants

**I1. Latency.** For every patch, mix and bypass state, the output is aligned to the input delayed by exactly
N = 2048 frames, from the first sample after prepare or reset. Both formats report 2048.

**I2. Neutral reconstruction.** With every operator neutral the wet path is the full analysis, synthesis and
overlap-add of the unmodified spectrum (not a shortcut around it) and matches the delayed input to within 2e−6 for
input in [−0.5, 0.5] (measured: about 1e−16 before the conversion to `f32`).

**I3. Exact endpoints.** Mix = 0 and fully engaged Bypass return the admitted input bit for bit, 2048 frames late.
An operator whose amount is exactly zero is the identity bit for bit. A smoother ends on its exact target.

**I4. Partition independence.** For the same target, build and sample rate, and the same admitted input, events,
loads and resets at the same absolute sample positions, the output is bit-identical whatever the block sizes.

**I5. Admission.** An event set is applied completely or not at all. A state or preset document is applied
completely or not at all. Neither can leave a mixture of old and new values.

**I6. Norm bound.** For every frame, `B(Y_j) ≤ (1 − G)·B(M_j) + G·B(Y_{j−1})` and `B(M_j) ≤ B(C_j)`, where `B` is
the sum of the absolute values of the half spectrum, `C` the analysis frame, `M` the output of the operators before
feedback and `Y` the feedback output. Hence `B(Y_j) ≤ max_i B(C_i)` for a zero initial state. The transient blend is
convex and keeps the bound. (ADR 0004 has the proof; `mut03_operators` checks it on every frame of randomized
runs.)

**I7. No folding, real endpoints.** No content appears at a frequency it was not mapped to; content mapped out of
the band is dropped. The DC and Nyquist bins of every wet frame are real, and transformed content never lands on
them.

**I8. Silence.** Zero input and zero history give exactly zero output for every patch and any automation. After
the input stops, the output is exactly zero within `TAIL_FRAMES = 512·H + 3·N` frames, and `Engine::is_quiet()` is
true only when the input history, the overlap buffer, the feedback memory and the dry delay are all exactly zero.

**I9. Bounds.** The output is finite. The wet signal after its ceiling is at most 0.99 in magnitude. The mixed
output is at most `max(|delayed dry|, 0.99)` and never above 8 (the input limit).

**I10. Real time.** `process`, `flush`, `reset`, `load_patch`, `take_meter` and everything they call do not
allocate, free, lock, block, format, log or panic, and their work is bounded by
`O(samples + frames_completed·(N log N + K·c) + events)`. The engine's memory is fixed at prepare and does not
depend on the host's block size.

**I11. Editor independence.** Opening, closing, starving or never having an editor does not change one output bit.
Telemetry is read-only on the audio side, bounded and lossy.

**I12. Determinism.** No clock, no operating-system randomness, no per-process hash. The pattern is a pure
function of the seed and of the sample clock since prepare or reset.

## Failure model

| What goes wrong | What the engine does | Observable |
|---|---|---|
| NaN or infinite input sample | treated as 0 | `invalid_samples` |
| Finite input sample beyond ±8 | clamped to ±8 | `invalid_samples` |
| Event set with more than 4096 entries, an offset beyond the block, a decreasing offset or a non-finite value | the whole set is ignored; audio continues with the previous patch | `rejected_event_sets`, `ProcessStatus::events_rejected` |
| Event for a parameter ID this build does not have | that event is ignored, the rest of the set applies | `ignored_events` |
| Finite parameter value out of range; fractional value of a stepped parameter | clamped; rounded half away from zero | none (normal host behaviour) |
| Block whose channel count or slice lengths do not match | every writable output sample set to zero, no state change | `ProcessStatus::block_error` |
| A transform produces a non-finite value although the input was valid (not expected; kept as a guard) | that channel's wet frame is dropped, its feedback memory and route phases are cleared, the dry path continues | `dsp_faults` |
| Invalid, truncated, oversized, duplicate-key, unknown-key or wrong-kind state or preset document | rejected before anything is applied | error result to the host; the patch is unchanged |
| Unsupported sample rate, channel count or block size at prepare | no engine is built | `PrepareError` |
| Telemetry ring full | the frame is not published | `TelemetryRing::dropped`, a gap in `frame_index` |
| Edit queue full | the gesture is refused as a whole, or a value replaces the newest queued one (`EditBacklog`) | `rejected_edits` shown by the editor |
| No usable OpenGL, or no display | the editor refuses to open; audio, parameters and state keep working | the host shows its generic parameter view |

The ceiling and the fault guard are not allowed to hide ordinary defects: the acceptance tests assert
`dsp_faults == 0` on every legal input, and the null tests run below the knee with the ceiling inactive
(`protected_samples == 0`).

## Accepted limitations

1. **Latency of 2048 frames** (46.4 ms at 44.1 kHz, 42.7 ms at 48 kHz, 10.7 ms at 192 kHz). Mutation is for mixing
   and sound design, not for monitoring through. There is no low-latency mode.
2. **Spectral controls act per analysis frame.** A change of a spectral control is heard through the frames that
   complete after it: 512 samples of granularity plus the window. Only Mix, Wet Gain, Bypass and the pattern clock
   are sample-accurate. This is stated in the user guide and in the editor's tooltips.
3. **Pre-echo.** A modified spectrum is spread over its 2048-sample window, so a transformed attack can begin before
   the aligned dry attack. Protect restores part of the original frame on detected attacks; it does not make the
   transformed part transient-exact (ADR 0004 has the measurements).
4. **The remap is not a high-fidelity frequency shifter.** Moved partials keep their frequency (measured within
   0.001 Hz on steady tones) but lose up to about 1.4 dB when their target falls between two bins, because the
   scatter interpolates linearly with non-negative weights; replicas come out at 85–100 % of their nominal weight;
   sidebands sit around −45 to −55 dB on a steady tone; dense or fast-moving material is coloured (ADR 0003).
5. **The norm bound is not a loudness or peak bound.** Summation can cancel or align; overlap-add can produce
   sample peaks above the input's. The wet ceiling handles peaks; there is no automatic gain compensation, so
   patches that drop content (Erosion, out-of-band Warp) are quieter and presets carry their own wet gain.
6. **Fractional Drift shortens trails of noisy material.** Linear interpolation between two destination bins
   averages coefficients whose phases are unrelated, so incoherent content decays faster than `G` per frame; tonal
   content and integer drifts do not (ADR 0004).
7. **State recalls parameters, not sound.** A saved state holds the patch. The delay, the overlap, the phases, the
   feedback memory and the pattern clock are not saved; a reloaded session starts from silence at clock zero.
8. **Physical speeds depend on the sample rate.** Radius and Drift are in bins; a bin is `fs / 2048` hertz. The
   editor shows both. Two sample rates do not give the same sound for the same patch.
9. **The editor needs OpenGL** (through `baseview`), X11 (including XWayland) or Win32. No native Wayland.
10. **Libraries the graphics stack loads are pinned on Linux** after the first editor window (inherited from the
    siblings' embedding code, ADR 0002 of Attractor, limitation 7).
11. **More than 32 767 state restores between two audio blocks** while an editor edit is queued could misjudge
    that edit's age (ADR 0005). Attractor's limit of 31 was raised because stepping through host presets with the
    transport stopped could plausibly reach it.

## Verification layers

1. **Unit tests** next to the code: every operator on tiny spectra, the transports, the schema, the documents.
2. **Acceptance tests** `crates/core/tests/mut01`…`mut07`, `mut12` on the production engine against the independent
   reference in `tests/common` (a direct O(N²) DFT, the overlap-add timeline written from the TDD, the operators in
   their literal form, its own hash and noise generators).
3. **Adapter ABI tests** `mut09_*`, `mut10_*`: the built libraries loaded through `clap_entry` and
   `GetPluginFactory`, compared bit for bit with the engine, under the counting allocator.
4. **Editor tests** `mut08_editor`: real pointer, wheel, keyboard and text input through `egui_kittest`; native
   embedding tests in a real X11 or Win32 parent window.
5. **Mutation checks** `scripts/mutation_check.py`: named defects injected one at a time; a surviving mutant is a
   test gap or is explained.
6. **Tools** `cargo xtask`: render and listening set (measurements), bench, soak, package, ABI smoke on the unpacked
   package.
7. **External**: format validators and hosts, as far as the environment has them; the owner's ears (MUT-15). None of
   layers 1–6 is a listening result, and a cross-build is not an MSVC result.
