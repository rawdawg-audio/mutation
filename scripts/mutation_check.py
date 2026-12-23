#!/usr/bin/env python3
"""Mutation check: remove one behaviour at a time and confirm its test fails.

Each entry breaks a single place in production code (Rust, a release script or a workflow), runs
the test that is supposed to guard it, expects that test to FAIL, and restores the file. A
mutation whose test still passes is reported as SURVIVED (a gap, or an equivalent mutant: to be
analysed, never ignored). A mutant that does not compile is INVALID: a compile error is not a
detection.

    python3 scripts/mutation_check.py [--out docs/verification/mutation.md] [--only NAME]
    python3 scripts/mutation_check.py --list                  # the list, and where each pattern stands; nothing is run
    python3 scripts/mutation_check.py --check                 # every pattern occurs exactly once (exit 1 otherwise); nothing is run
    python3 scripts/mutation_check.py --shard K/N --rows F    # run every N-th mutation, write the results to F
    python3 scripts/mutation_check.py --merge F... --out M    # one report from the results of all shards

Before anything is mutated, every guarding test is run once on the unmutated tree and must pass:
a test that fails anyway would otherwise count as a detection.

Every file is restored from the copy read before the mutation, also on interruption (SIGINT,
SIGTERM, SIGHUP), and the script ends by comparing every file it touched, byte for byte, with what
it held before the run. The original of the file being mutated is also kept under
`target/mutation-backup/` (with the mutated text) for the duration of the run, so a run that was
killed outright is repaired by the next start of this script, if the file still holds the
mutation; a file that was changed since is left alone and the run stops.

**The check rewrites source files while it runs.** Run it in a tree nobody else is editing or
building in: a clone of the commit under test, or a plain copy of the working tree with its own
`target/`. An edit someone else makes to a file while it is mutated is lost when the file is
restored. `--shard` exists so that several such trees can share the list.
"""
import json
import os
import re
import signal
import subprocess
import sys
import time
from pathlib import Path

ROOT = Path(__file__).resolve().parent.parent
BACKUP = ROOT / "target" / "mutation-backup"

CORE = ["-p", "mutation-core"]
XTASK = ["-p", "xtask"]
CLAP = ["-p", "mutation-clap", "--test", "mut09_clap_abi"]
VST3 = ["-p", "mutation-vst3", "--test", "mut10_vst3_abi"]
PY = "python"  # marker: run scripts/test_release_scripts.py with the given test names

ENGINE = "crates/core/src/engine.rs"
STFT = "crates/core/src/spectral/stft.rs"
REPLICATE = "crates/core/src/spectral/replicate.rs"
DIFFUSION = "crates/core/src/spectral/diffusion.rs"
EROSION = "crates/core/src/spectral/erosion.rs"
FEEDBACK = "crates/core/src/spectral/feedback.rs"
STATE = "crates/core/src/state.rs"


def mut(n, name):
    """`cargo test` arguments for one test of an acceptance file of the core."""
    files = {1: "mut01_stft", 2: "mut02_remap", 3: "mut03_operators", 4: "mut04_gain_transients", 5: "mut05_timeline", 6: "mut06_realtime", 7: "mut07_state", 12: "mut12_resilience"}
    return CORE + ["--test", files[n], name]


def lib(name):
    return CORE + ["--lib", name]


END_BOUNDARY = "        while next_event < events.len() {\n            let e = events[next_event];\n            self.apply_event(&e);\n"
ERODE_GATE = "        if erode {\n            self.pattern.erosion_gains(ctl.erosion, ctl.density, &mut self.gains);\n        }\n"
SNAP = "                if (target - v).abs() <= self.snap[i] {\n                    v = target;\n                }\n"
UNKNOWN_KEY = "        if ParamId::from_key(k).is_none() {\n            return Err(StateError::Unknown(k.clone()));\n        }\n"
DUPLICATE_KEY = "            if !seen.insert(key.clone()) {\n                return Err(de::Error::custom(format!(\"duplicate key `{key}`\")));\n            }\n"
ROUTE_WEIGHTS = "[g * w * (1.0 - r), (1.0 - w) * half, (1.0 - w) * half, g * w * half, g * w * half]"
FOLDED = (
    "                let inst = {\n"
    "                    let top = (bins - 1) as f64;\n"
    "                    let v = map_bin(ctl, r, source).abs();\n"
    "                    if v > top {\n"
    "                        2.0 * top - v\n"
    "                    } else {\n"
    "                        v\n"
    "                    }\n"
    "                };\n"
)

# (name, what is removed, file, exact old text, mutated text, test command)
# A test command is a list of `cargo test --locked` arguments, or [PY, <unittest names…>].
MUTATIONS = [
    # ---- MUT-01: the transform, the window, the latency ------------------------------------
    ("fft-normalization", "the analysis spectrum is scaled by 2/N instead of 1/N (MUT-01)",
     STFT, "        let scale = 1.0 / n as f64;", "        let scale = 2.0 / n as f64;",
     mut(1, "production_analysis_frames_match_the_direct_dft")),
    ("synthesis-normalization", "the synthesis frame loses its factor 1/2: the overlap-add sums to twice the input (MUT-01)",
     STFT, "let v = self.time[m] * self.window[m] * 0.5;", "let v = self.time[m] * self.window[m];",
     mut(1, "neutral_reconstruction_nulls_at_every_rate_mono_and_stereo")),
    ("window-not-periodic", "the window is the symmetric square-root Hann (period N-1), which does not overlap to a constant (MUT-01)",
     STFT, "(2.0 * std::f64::consts::PI * m as f64 / n as f64).cos()).max(0.0).sqrt()).collect()", "(2.0 * std::f64::consts::PI * m as f64 / (n - 1) as f64).cos()).max(0.0).sqrt()).collect()",
     mut(1, "production_analysis_frames_match_the_direct_dft")),
    ("window-not-periodic-unit", "the same defect, seen by the unit test of the production window (MUT-01)",
     STFT, "(2.0 * std::f64::consts::PI * m as f64 / n as f64).cos()).max(0.0).sqrt()).collect()", "(2.0 * std::f64::consts::PI * m as f64 / (n - 1) as f64).cos()).max(0.0).sqrt()).collect()",
     lib("window_is_periodic_sqrt_hann_and_its_square_sums_to_two")),
    ("window-not-square-root", "the window is a plain Hann (no square root): analysis times synthesis is no longer a Hann (MUT-01)",
     STFT, ".cos()).max(0.0).sqrt()).collect()", ".cos()).max(0.0)).collect()",
     mut(1, "neutral_reconstruction_nulls_at_every_rate_mono_and_stereo")),
    ("latency-one-hop-short", "the synthesized frame is added one hop early: the latency becomes N-H (MUT-01)",
     ENGINE, "if !self.stft.synthesize(&self.z[ch], &mut self.ola[ch], self.pos) {", "if !self.stft.synthesize(&self.z[ch], &mut self.ola[ch], (self.pos + HOP) & RING_MASK) {",
     mut(1, "impulses_come_out_exactly_n_frames_later_from_the_first_sample_on")),
    ("analysis-frame-start", "the analysis frame starts one sample late in the ring (MUT-01)",
     ENGINE, "if !self.stft.analyze(&self.ring[ch], self.pos, &mut self.c[ch]) {", "if !self.stft.analyze(&self.ring[ch], (self.pos + 1) & RING_MASK, &mut self.c[ch]) {",
     mut(1, "production_analysis_frames_match_the_direct_dft")),
    # ---- MUT-02: phase, routes, the band ----------------------------------------------------
    ("phase-wrap-removed", "the frame-to-frame phase advance is not wrapped to the principal interval (MUT-02)",
     "crates/core/src/spectral/phase.rs", "    let delta = wrap_pi(advance - expected);", "    let delta = advance - expected;",
     mut(2, "steady_tones_land_where_the_maps_say")),
    ("route-dropped", "the downward replica route has no weight: Replication makes two components, not three (MUT-02)",
     REPLICATE, ROUTE_WEIGHTS, "[g * w * (1.0 - r), (1.0 - w) * half, 0.0, g * w * half, g * w * half]",
     mut(2, "replication_makes_three_components_at_the_interval")),
    ("out-of-band-folded", "content mapped above Nyquist or below DC is folded back into the band instead of dropped (MUT-02)",
     REPLICATE, "                let inst = map_bin(ctl, r, source);\n", FOLDED,
     mut(2, "content_mapped_out_of_the_band_disappears_instead_of_folding")),
    ("replica-ratio", "the upward replica is moved by the square of the interval ratio (MUT-02)",
     REPLICATE, "route::PLAIN_UP | route::WARP_UP => g * ctl.ratio,", "route::PLAIN_UP | route::WARP_UP => g * ctl.ratio * ctl.ratio,",
     mut(2, "replication_makes_three_components_at_the_interval")),
    ("translate-direction", "Translate moves frequencies down for a positive Shape (MUT-02)",
     "crates/core/src/spectral/warp.rs", "WarpMode::Translate => f_hz + TRANSLATE_SPAN_HZ * shape,", "WarpMode::Translate => f_hz - TRANSLATE_SPAN_HZ * shape,",
     mut(2, "steady_tones_land_where_the_maps_say")),
    ("mirror-map", "Mirror reflects around half the pivot (MUT-02)",
     "crates/core/src/spectral/warp.rs", "WarpMode::Mirror => 2.0 * pivot_hz - f_hz,", "WarpMode::Mirror => pivot_hz - f_hz,",
     mut(2, "steady_tones_land_where_the_maps_say")),
    # ---- MUT-03: the operators, the feedback bound and the tail -----------------------------
    ("diffusion-weight-above-one", "Diffusion keeps the whole bin and adds the smeared share on top: weights sum to 1 + D (MUT-03)",
     DIFFUSION, "    let keep = 1.0 - amount.max(0.0).min(1.0);", "    let keep = 1.0;",
     mut(3, "diffusion_matches_the_literal_scatter_and_spreads_an_isolated_tone")),
    ("diffusion-weight-norm", "the same defect, seen by the norm bound with Diffusion acting alone (MUT-03)",
     DIFFUSION, "    let keep = 1.0 - amount.max(0.0).min(1.0);", "    let keep = 1.0;",
     mut(3, "each_operator_alone_keeps_its_own_tight_bound")),
    ("diffusion-rotation-missing", "content moved up by Diffusion is not rotated by i^(o j) (MUT-03)",
     DIFFUSION, "acc += mul_i_pow(input[d - m], m as i64 * j) * w;", "acc += input[d - m] * w;",
     mut(3, "diffusion_matches_the_literal_scatter_and_spreads_an_isolated_tone")),
    ("erosion-leaks-at-zero", "the erosion mask is applied (at depth 0.25) although Erosion is zero: the neutral path is no longer the transform (MUT-03)",
     ENGINE, ERODE_GATE, "        let erode = true;\n        self.pattern.erosion_gains(ctl.erosion.max(0.25), ctl.density, &mut self.gains);\n",
     mut(1, "neutral_reconstruction_nulls_at_every_rate_mono_and_stereo")),
    ("erosion-gain-above-one", "the erosion gain is (1 - E) + pass instead of (1 - E) + E * pass (MUT-03)",
     EROSION, "    (1.0 - erosion) + erosion * pass(density, m)", "    (1.0 - erosion) + pass(density, m)",
     mut(3, "erosion_follows_the_seeded_mask_and_evolves_with_the_clock")),
    ("phase-rotor-not-unit", "the Phase Mutation rotor keeps only its real part: magnitudes change (MUT-03)",
     EROSION, "rotors[k] = Complex64 { re: a.cos(), im: a.sin() };", "rotors[k] = Complex64 { re: a.cos(), im: 0.0 };",
     mut(3, "phase_mutation_rotates_without_changing_any_magnitude")),
    ("feedback-cap-removed", "the recurrence accepts a feedback coefficient above 0.96 (MUT-03)",
     FEEDBACK, "    let g = feedback.max(0.0).min(MAX_FEEDBACK);", "    let g = feedback.max(0.0);",
     lib("recurrence_matches_its_closed_form_and_is_capped")),
    ("feedback-range-above-cap", "the Feedback parameter reaches 1.0 (the schema's range is the cap a host sees) (MUT-03, MUT-07)",
     "crates/core/src/params.rs", 'K::Linear, 0.0, 0.96, 0.0, "", T::Smooth(30.0), G::Feedback,', 'K::Linear, 0.0, 1.0, 0.0, "", T::Smooth(30.0), G::Feedback,',
     mut(7, "golden_identities")),
    ("feedback-not-convex", "the recurrence adds the fed-back frame to the whole input: Y = M + G T(Y) (MUT-03)",
     FEEDBACK, "    let keep = 1.0 - g;", "    let keep = 1.0;",
     mut(3, "feedback_matches_the_recurrence_and_its_closed_form")),
    ("feedback-bound-broken", "the same defect, seen by the recurrence's own inequality with Feedback acting alone (MUT-03)",
     FEEDBACK, "    let keep = 1.0 - g;", "    let keep = 1.0;",
     mut(3, "each_operator_alone_keeps_its_own_tight_bound")),
    ("drift-rotation-missing", "the drifting feedback is not rotated by the destination bin's hop phase (MUT-03)",
     FEEDBACK, "out[d0 as usize] += mul_i_pow(prev[k], d0) * (1.0 - frac);", "out[d0 as usize] += prev[k] * (1.0 - frac);",
     mut(3, "feedback_matches_the_recurrence_and_its_closed_form")),
    ("silence-clear-removed", "the feedback memory is never cleared after silence: the tail is not finite (MUT-03)",
     ENGINE, "if self.silent_frames >= SILENT_FRAMES_TO_CLEAR && self.memory_live {", "if false && self.silent_frames >= SILENT_FRAMES_TO_CLEAR && self.memory_live {",
     mut(3, "the_memory_is_cleared_after_exactly_512_silent_frames")),
    ("silence-clear-early", "the feedback memory is cleared after 511 silent frames (MUT-03)",
     FEEDBACK, "pub const SILENT_FRAMES_TO_CLEAR: u32 = 512;", "pub const SILENT_FRAMES_TO_CLEAR: u32 = 511;",
     mut(3, "the_memory_is_cleared_after_exactly_512_silent_frames")),
    ("quiet-reported-early", "quiet is reported one frame after the last non-zero frame, while the overlap still holds sound (MUT-03, MUT-12)",
     ENGINE, "!self.memory_live && self.zero_frames >= 4", "!self.memory_live && self.zero_frames >= 1",
     mut(12, "randomized_abuse_stays_finite_bounded_and_fault_free")),
    # ---- MUT-04: transients, mix, bypass, safety ---------------------------------------------
    ("transient-blend-ignored", "the transient blend is never applied (MUT-04)",
     ENGINE, "                if protect > 0.0 {\n", "                if false && protect > 0.0 {\n",
     mut(4, "protect_restores_attacks_measurably_and_leaves_steady_tones_alone")),
    ("dry-delay-off-by-one", "the dry signal at Mix 0 and in Bypass is delayed by N-1 frames (MUT-04)",
     ENGINE, "            let out = if m == 0.0 {\n                dry\n", "            let out = if m == 0.0 {\n                ring[(idx + 1) & RING_MASK]\n",
     mut(4, "full_bypass_is_bit_exact_and_keeps_the_latency")),
    ("mix-not-complementary", "the mix adds the wet signal to the whole dry signal: correlated signals gain level (MUT-04)",
     ENGINE, "((1.0 - m) * dry as f64 + m * wet) as f32", "(dry as f64 + m * wet) as f32",
     mut(4, "neutral_dry_wet_and_any_mix_null_against_the_delayed_input")),
    ("bypass-ramp-instant", "Bypass switches in one sample instead of ramping over 5 ms (MUT-04)",
     ENGINE, "ramp_len: (BYPASS_RAMP_SECONDS * sample_rate).round().max(1.0) as u32,", "ramp_len: 1,",
     mut(4, "the_bypass_ramp_is_linear_five_milliseconds_and_exact_at_both_ends")),
    ("input-sanitize-removed", "NaN, infinities and samples beyond the input limit enter the engine unchanged and uncounted (MUT-04)",
     ENGINE, "            let (x, changed) = sanitize_input(buf[s]);", "            let (x, changed) = (buf[s], false);",
     mut(4, "legal_headroom_passes_dry_and_invalid_input_is_sanitized_and_counted")),
    ("ceiling-removed", "the wet signal is not limited (MUT-04)",
     ENGINE, "            let wet = wet_ceiling(pre);", "            let wet = pre;",
     mut(4, "the_wet_signal_never_exceeds_the_ceiling_and_the_counters_are_real")),
    # ---- MUT-05: the timeline ----------------------------------------------------------------
    ("event-moved-to-block-start", "every event of a block is applied at the block's first sample (MUT-05)",
     ENGINE, "while next_event < events.len() && events[next_event].offset as usize <= i {", "while next_event < events.len() && (i == 0 || events[next_event].offset as usize <= i) {",
     mut(5, "a_mix_event_starts_its_glide_at_exactly_its_sample")),
    ("end-boundary-event-dropped", "an event on the end boundary of a block is thrown away (MUT-05)",
     ENGINE, END_BOUNDARY, "        while next_event < events.len() {\n            let e = events[next_event];\n            let _ = e;\n",
     mut(5, "the_end_boundary_offset_is_the_first_sample_of_the_next_block")),
    ("malformed-events-admitted", "an event set that fails validation is applied anyway (MUT-05)",
     ENGINE, "        let events = if validate(events, frames).is_ok() {", "        let events = if true || validate(events, frames).is_ok() {",
     mut(5, "malformed_and_oversized_event_sets_are_rejected_as_a_whole")),
    ("unordered-events-accepted", "offsets that go backwards pass admission (MUT-05)",
     "crates/core/src/events.rs", "        if e.offset < last {", "        if false && e.offset < last {",
     lib("admission_rules")),
    ("snap-to-target-removed", "smoothers never snap to their target: a control returned to neutral never gets there exactly (MUT-05)",
     ENGINE, SNAP, "                if false && (target - v).abs() <= self.snap[i] {\n                    v = target;\n                }\n",
     mut(5, "returning_every_control_to_neutral_returns_to_the_exact_neutral_path")),
    # ---- MUT-06: the real-time guard ---------------------------------------------------------
    ("allocation-guard-disabled", "the counting allocator of the real-time tests counts nothing (MUT-06)",
     "test-support/alloc_guard.rs", "        if a.get() {\n", "        if false && a.get() {\n",
     mut(6, "the_guard_itself_counts")),
    # ---- MUT-07: state validation --------------------------------------------------------------
    ("state-unknown-key-accepted", "a state document with an unknown parameter key is loaded (MUT-07)",
     STATE, UNKNOWN_KEY, "        if false && ParamId::from_key(k).is_none() {\n            return Err(StateError::Unknown(k.clone()));\n        }\n",
     mut(7, "a_rejected_document_changes_nothing_in_a_running_engine")),
    ("state-range-not-checked", "out-of-range and fractional stepped values in a state document are loaded (MUT-07)",
     STATE, "        if !d.accepts_exact(v) {", "        if false && !d.accepts_exact(v) {",
     mut(7, "a_rejected_document_changes_nothing_in_a_running_engine")),
    ("state-duplicate-key-accepted", "a state document with a key twice is loaded (MUT-07)",
     STATE, DUPLICATE_KEY, "            if false && !seen.insert(key.clone()) {\n                return Err(de::Error::custom(format!(\"duplicate key `{key}`\")));\n            }\n",
     mut(7, "a_rejected_document_changes_nothing_in_a_running_engine")),
    ("state-size-not-checked", "a state document above 64 KiB is parsed (MUT-07)",
     STATE, "    if bytes.len() > MAX_STATE_BYTES {", "    if false && bytes.len() > MAX_STATE_BYTES {",
     lib("strict_validation_rejects_every_kind_of_bad_document")),
    # ---- MUT-09, MUT-10: what the adapters report ------------------------------------------------
    ("clap-latency-zero", "the CLAP plugin reports a latency of 0 frames (MUT-09)",
     "crates/clap/src/lib.rs", "        // never called.\n        mut_core::LATENCY_FRAMES\n", "        // never called.\n        0\n",
     CLAP + ["ports_configurations_latency_tail_and_parameters_match_the_schema"]),
    ("vst3-latency-zero", "the VST3 processor reports a latency of 0 samples (MUT-10)",
     "crates/vst3/src/lib.rs", "        // The FFT size: fixed, for every rate, patch, Mix and Bypass.\n        mut_core::LATENCY_FRAMES\n", "        // The FFT size: fixed, for every rate, patch, Mix and Bypass.\n        0\n",
     VST3 + ["latency_is_the_fft_size_always_and_the_tail_is_the_finite_bound"]),
    ("clap-tail-infinite", "the CLAP plugin reports an infinite tail (MUT-09)",
     "crates/clap/src/lib.rs", "        TailLength::Finite(mut_core::TAIL_FRAMES)", "        TailLength::Infinite",
     CLAP + ["ports_configurations_latency_tail_and_parameters_match_the_schema"]),
    ("vst3-silence-flags-early", "the VST3 processor flags its output silent whenever this call's samples are zero, although sound is still to come (MUT-10)",
     "crates/vst3/src/lib.rs", "                if status.quiet {\n                    for (c, channel) in l.out.iter().enumerate().take(channels) {", "                if true || status.quiet {\n                    for (c, channel) in l.out.iter().enumerate().take(channels) {",
     VST3 + ["silence_flags_follow_the_tail_and_never_cover_sound"]),
    # ---- MUT-13: the tools, the release logic and the workflows ---------------------------------
    ("abi-parity-gate", "the ABI smoke test accepts audio that differs from the engine (MUT-09, MUT-10, MUT-13)",
     "xtask/src/abi.rs", "    if different != 0 {", "    if false && different != 0 {",
     XTASK + ["the_comparison_catches_a_single_bit_and_silence"]),
    ("abi-silence-accepted", "the ABI smoke test accepts a plugin that outputs silence (MUT-13)",
     "xtask/src/abi.rs", "    if got_peak < 0.5 * want_peak {", "    if false && got_peak < 0.5 * want_peak {",
     XTASK + ["the_comparison_catches_a_single_bit_and_silence"]),
    ("package-checksum-not-compared", "package verification accepts a file whose hash differs from SHA256SUMS (MUT-13)",
     "xtask/src/package.rs", "        if &actual != hash {", "        if false && &actual != hash {",
     XTASK + ["verification_fails_closed_on_any_deviation"]),
    ("package-extra-file-accepted", "package verification accepts a file that is not part of the payload (MUT-13)",
     "xtask/src/package.rs", '        if rel != "SHA256SUMS" && !expected.contains(&rel) {', '        if false && rel != "SHA256SUMS" && !expected.contains(&rel) {',
     XTASK + ["verification_fails_closed_on_any_deviation"]),
    ("install-overwrites", "install replaces an installed plugin without --force (MUT-13)",
     "xtask/src/package.rs", "        if present(existing) && !force {", "        if false && present(existing) && !force {",
     XTASK + ["install_goes_only_where_told"]),
    ("ci-other-commit-accepted", "the release accepts a green CI run of another commit (MUT-13)",
     "scripts/release/check_ci.py", 'for_commit = [r for r in runs if isinstance(r, dict) and r.get("headSha") == sha]', "for_commit = [r for r in runs if isinstance(r, dict)]",
     [PY, "CheckCi"]),
    ("ci-pull-request-run-accepted", "the release accepts a CI run that was not started by a push (MUT-13)",
     "scripts/release/check_ci.py", 'mine = [r for r in for_commit if r.get("event") == "push"]', "mine = for_commit",
     [PY, "CheckCi"]),
    ("ci-unfinished-run-accepted", "the release accepts a CI run that has not finished (MUT-13)",
     "scripts/release/check_ci.py", '    if status != "completed":', '    if False and status != "completed":',
     [PY, "CheckCi"]),
    ("ci-failed-run-accepted", "the release accepts a CI run that did not succeed (MUT-13)",
     "scripts/release/check_ci.py", '    if conclusion != "success":', '    if False and conclusion != "success":',
     [PY, "CheckCi"]),
    ("lock-checksum-not-compared", "the release accepts a dependency whose checksum changed while the version was stamped (MUT-13)",
     "scripts/release/verify_lock.py", '        if a.get("checksum") != b.get("checksum"):', '        if False and a.get("checksum") != b.get("checksum"):',
     [PY, "VerifyLock"]),
    ("lock-added-package-accepted", "the release accepts a dependency that appeared while the version was stamped (MUT-13)",
     "scripts/release/verify_lock.py", "    for key in sorted(set(ext_after) - set(ext_before)):", "    for key in sorted(set()):",
     [PY, "VerifyLock"]),
    ("dispatch-publishes-by-default", "a manual release run that does not say is not a dry run (MUT-13)",
     "scripts/release/resolve_version.sh", '  case "${INPUT_DRY_RUN:-true}" in', '  case "${INPUT_DRY_RUN:-false}" in',
     [PY, "ResolveVersion"]),
    ("workflow-dry-run-off-by-default", "the Release workflow's dry-run box is unticked by default (MUT-13)",
     ".github/workflows/release.yml", "        type: boolean\n        default: true", "        type: boolean\n        default: false",
     [PY, "Workflows"]),
    ("workflow-publish-on-dry-run", "the publishing job also runs on a dry run (MUT-13)",
     ".github/workflows/release.yml", "    if: needs.version.outputs.dry_run != 'true'\n", "",
     [PY, "Workflows"]),
    ("workflow-test-subset", "the Ubuntu job tests one package instead of the workspace (MUT-13)",
     ".github/workflows/ci.yml", "          xvfb-run -a cargo test --workspace --locked --no-fail-fast 2>&1 | tee test.log", "          xvfb-run -a cargo test -p mutation-core --locked --no-fail-fast 2>&1 | tee test.log",
     [PY, "Workflows"]),
    ("workflow-action-by-tag", "an action is named by a tag instead of a commit (MUT-13)",
     ".github/workflows/release.yml", "uses: softprops/action-gh-release@b8fc24e13ab96efed5a0dd7ec0e96411a26065e3", "uses: softprops/action-gh-release@v3",
     [PY, "Workflows"]),
    ("inventory-ignored-tests-accepted", "the inventory check accepts a target with ignored tests (MUT-13)",
     "scripts/check_test_inventory.py", "            elif ignored:", "            elif False and ignored:",
     [PY, "Inventory"]),
    ("inventory-mandatory-not-required", "the inventory check does not require the mandatory acceptance targets (MUT-13)",
     "scripts/check_test_inventory.py", "        if not any(stem == name if exact else stem.startswith(name) for stem in files):", "        if False:",
     [PY, "Inventory"]),
    ("inventory-not-run-accepted", "the inventory check accepts a NOT RUN line although a display is required (MUT-13)",
     "scripts/check_test_inventory.py", "    if require_display:\n        for line in not_run_lines(log):", "    if False and require_display:\n        for line in not_run_lines(log):",
     [PY, "Inventory"]),
    ("pins-loose-requirement-accepted", "the pin check accepts a requirement that is not one exact version (MUT-13)",
     "scripts/check_pins.py", '            if not EXACT.match(dep.get("req", "")):', '            if False and not EXACT.match(dep.get("req", "")):',
     [PY, "Pins"]),
    ("pins-git-source-accepted", "the pin check accepts a package that does not come from crates.io (MUT-13)",
     "scripts/check_pins.py", "            if source != CRATES_IO:\n                problems.append(f\"{package['name']}", "            if False and source != CRATES_IO:\n                problems.append(f\"{package['name']}",
     [PY, "Pins"]),
]


def shown_command(args):
    return ("python3 scripts/test_release_scripts.py " + " ".join(args[1:])) if args[0] == PY else ("cargo test --locked " + " ".join(args))


def run_test(args):
    """Returns (exit code, a test really ran and failed, the mutant built, names of failed tests)."""
    if args[0] == PY:
        cmd = [sys.executable, "scripts/test_release_scripts.py"] + args[1:]
        p = subprocess.run(cmd, cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
        out = p.stdout + p.stderr
        failed = re.findall(r"^(?:FAIL|ERROR): (\w+)", out, re.M)
        ran = bool(re.search(r"^Ran \d+ tests?", out, re.M))
        built = "SyntaxError" not in out and "ImportError" not in out and ran
        return p.returncode, ran and bool(failed), built, failed
    cmd = ["cargo", "test", "--locked"] + args
    p = subprocess.run(cmd, cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
    out = p.stdout + p.stderr
    built = "error[E" not in out and "could not compile" not in out and "error: " not in out.split("Running")[0]
    failed = re.findall(r"^test (\S+) \.\.\. FAILED", out, re.M)
    ran = "test result: FAILED" in out and bool(failed)
    return p.returncode, ran, built, failed


def save_backup(rel, original, mutated):
    """Records, before a file is mutated, its original and its mutated text.

    Written to a temporary name and renamed, so a backup is either complete or absent."""
    saved = BACKUP / (str(rel) + ".json")
    saved.parent.mkdir(parents=True, exist_ok=True)
    partial = saved.with_name(saved.name + ".partial")
    partial.write_text(json.dumps({"file": str(rel), "original": original, "mutated": mutated}), encoding="utf-8")
    os.replace(partial, saved)
    return saved


def repair_interrupted_run():
    """Puts back a file that a killed run left mutated. Returns False if it refused to.

    Only a file that still holds exactly the mutated text is restored. A file that was changed
    since (someone repaired or edited it) is left alone and so is its backup: overwriting it with
    the old original would destroy newer work. The user decides; the run stops."""
    if not BACKUP.is_dir():
        return True
    ok = True
    for partial in BACKUP.rglob("*.partial"):
        partial.unlink()  # a backup that was never completed: its mutation was never applied
    for saved in sorted(BACKUP.rglob("*.json")):
        try:
            record = json.loads(saved.read_text(encoding="utf-8"))
            rel, original, mutated = record["file"], record["original"], record["mutated"]
        except (ValueError, KeyError, TypeError):
            print(f"{saved}: unreadable backup of an interrupted run; nothing was restored from it", flush=True)
            ok = False
            continue
        path = ROOT / rel
        current = read(path) if path.exists() else None
        if current == mutated:
            write(path, original)
            print(f"restored {rel} from an interrupted run", flush=True)
        elif current != original:
            print(f"{rel} was changed after an interrupted run left it mutated; it was NOT restored."
                  f" Compare it with the original in {saved}, then delete that file.", flush=True)
            ok = False
            continue
        saved.unlink()
    return ok


def read(path):
    """The text of a file, with its line endings as they are on disk."""
    with open(path, encoding="utf-8", newline="") as f:
        return f.read()


def write(path, text):
    """Writes text without translating line endings: a restored file is byte-identical."""
    with open(path, "w", encoding="utf-8", newline="") as f:
        f.write(text)


def baseline(args, cache):
    """Runs a guarding test on the unmutated tree, once per command. Returns '' if it passes."""
    key = tuple(args)
    if key not in cache:
        if args[0] == PY:
            p = subprocess.run([sys.executable, "scripts/test_release_scripts.py"] + args[1:], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
            out = p.stdout + p.stderr
            ran = re.search(r"^Ran (\d+) tests?", out, re.M)
            passed = p.returncode == 0 and ran is not None and int(ran.group(1)) > 0
        else:
            p = subprocess.run(["cargo", "test", "--locked"] + args, cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
            out = p.stdout + p.stderr
            counts = [int(n) for n in re.findall(r"test result: ok\. (\d+) passed", out)]
            passed = p.returncode == 0 and sum(counts) > 0
        cache[key] = "" if passed else "the guarding test does not pass (or runs nothing) without the mutation"
    return cache[key]


def pattern_counts():
    """For every mutation: how often its pattern occurs in its file (-1: the file does not exist)."""
    counts = []
    for name, _what, rel, old, _new, _args in MUTATIONS:
        path = ROOT / rel
        counts.append((name, rel, read(path).count(old) if path.exists() else -1))
    return counts


def check_patterns():
    """Every pattern occurs exactly once in its file, every name is unique, every mutation changes something."""
    ok = True
    names = [m[0] for m in MUTATIONS]
    for name in sorted({n for n in names if names.count(n) > 1}):
        print(f"{name}: the name is used {names.count(name)} times")
        ok = False
    for (name, rel, count), mutation in zip(pattern_counts(), MUTATIONS):
        if count != 1:
            print(f"{name}: pattern found {count} times in {rel}" if count >= 0 else f"{name}: {rel} does not exist")
            ok = False
        if mutation[3] == mutation[4]:
            print(f"{name}: the mutation changes nothing")
            ok = False
    print(f"{len(MUTATIONS)} mutations, {'all patterns found exactly once' if ok else 'PROBLEMS above'}")
    return ok


def list_mutations():
    """Prints the list with the state of every pattern. Informational: always succeeds."""
    for (name, rel, count), mutation in zip(pattern_counts(), MUTATIONS):
        state = "applies" if count == 1 else ("file missing" if count < 0 else f"pattern found {count} times")
        print(f"{name}\t{rel}\t{state}\t{mutation[1]}\t{shown_command(mutation[5])}")


def head_commit():
    """The commit of the tree and whether it has changes; ('not a git checkout', False) for a plain copy."""
    top = subprocess.run(["git", "rev-parse", "--show-toplevel"], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace")
    if top.returncode != 0 or Path(top.stdout.strip()).resolve() != ROOT.resolve():
        return "not a git checkout (a copy of a working tree)", False
    head = subprocess.run(["git", "rev-parse", "HEAD"], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace").stdout.strip()
    dirty = subprocess.run(["git", "status", "--porcelain"], cwd=ROOT, capture_output=True, encoding="utf-8", errors="replace").stdout.strip()
    return head or "unknown", bool(dirty)


def report(rows, restored, commit, dirty, how):
    """The report: one row per mutation, in the order of the list."""
    lines = [
        "# Mutation checks",
        "",
        f"Produced by {how} at `{commit}`{' with uncommitted or untracked changes' if dirty else ''}.",
        "Each row breaks one place in production code (the engine, a tool, a release script or a workflow), runs the",
        "guarding test, and restores the file. KILLED means that test failed, as it must; the last column names the test",
        "that failed. Every guarding test passed on the unmutated tree first. A mutant that does not build is INVALID,",
        "never KILLED. SURVIVED means the guarding test still passed: a gap or an equivalent mutant, to be analysed.",
        "",
        "| # | Mutation | File | Behaviour removed | Test | Result | Failing test |",
        "|---:|---|---|---|---|---|---|",
    ]
    for i, (name, what, rel, shown, verdict, failed) in enumerate(rows, 1):
        lines.append(f"| {i} | `{name}` | `{rel}` | {what} | `{shown}` | {verdict} | {failed} |")
    killed = sum(1 for r in rows if r[4] == "KILLED")
    survived = sum(1 for r in rows if r[4].startswith("SURVIVED"))
    other = len(rows) - killed - survived
    lines += ["", f"{killed} of {len(rows)} mutations killed, {survived} survived, {other} invalid, not applied or not run. Working tree {restored}."]
    return "\n".join(lines) + "\n", killed


def merge(files, out_path):
    """One report from the row files of several shards."""
    by_name = {}
    restored, commits, seconds = [], set(), 0.0
    for f in files:
        data = json.loads(Path(f).read_text(encoding="utf-8"))
        commits.add((data["commit"], data["dirty"]))
        restored.append(data["restored"])
        seconds = max(seconds, data.get("seconds", 0.0))
        for row in data["rows"]:
            by_name[row[0]] = tuple(row)
    rows, missing = [], []
    for m in MUTATIONS:
        if m[0] in by_name:
            rows.append(by_name[m[0]])
        else:
            missing.append(m[0])
            rows.append((m[0], m[1], m[2], shown_command(m[5]), "NOT RUN", ""))
    if len(commits) != 1:
        print(f"the shards ran on different trees: {sorted(commits)}", file=sys.stderr)
        sys.exit(2)
    commit, dirty = next(iter(commits))
    all_restored = all(r.startswith("restored:") for r in restored)
    summary = "restored: every mutated file is byte-identical to what it was before the check" if all_restored else "; ".join(sorted(set(restored)))
    how = f"`python3 scripts/mutation_check.py --shard K/{len(files)} --rows …` in {len(files)} separate trees, merged with `--merge`,"
    text, killed = report(rows, f"of every tree {summary}", commit, dirty, how)
    if out_path:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text, encoding="utf-8")
    print(f"{killed}/{len(rows)} killed; {len(missing)} not run; slowest shard {seconds:.0f} s")
    ok = killed == len(rows) and all_restored
    sys.exit(0 if ok else 1)


def main():
    only = None
    out_path = None
    rows_path = None
    shard = None
    argv = sys.argv[1:]
    known = {"--check", "--list", "--out", "--merge", "--only", "--shard", "--rows"}
    for a in argv:
        if a.startswith("--") and a not in known:
            print(f"unknown option {a}", file=sys.stderr)
            sys.exit(2)
    if "--list" in argv:
        list_mutations()
        sys.exit(0)
    if "--check" in argv:
        sys.exit(0 if check_patterns() else 1)
    if "--out" in argv:
        out_path = ROOT / argv[argv.index("--out") + 1]
    if "--merge" in argv:
        files = [a for a in argv[argv.index("--merge") + 1:] if not a.startswith("--") and (out_path is None or ROOT / a != out_path)]
        files = [f for f in files if Path(f).suffix == ".json"]
        if not files:
            print("--merge needs the row files (.json) of the shards", file=sys.stderr)
            sys.exit(2)
        merge(files, out_path)
    if "--only" in argv:
        only = argv[argv.index("--only") + 1].split(",")
        unknown = [n for n in only if n not in {m[0] for m in MUTATIONS}]
        if unknown:
            print(f"--only {','.join(unknown)}: no mutation has that name", file=sys.stderr)
            sys.exit(2)
    if "--shard" in argv:
        k, n = (int(x) for x in argv[argv.index("--shard") + 1].split("/"))
        if not 0 <= k < n:
            print("--shard K/N needs 0 <= K < N", file=sys.stderr)
            sys.exit(2)
        shard = (k, n)
    if "--rows" in argv:
        rows_path = Path(argv[argv.index("--rows") + 1])

    def interrupted(signum, _frame):
        raise KeyboardInterrupt(f"signal {signum}")

    for name in ("SIGTERM", "SIGHUP"):
        if hasattr(signal, name):
            signal.signal(getattr(signal, name), interrupted)
    if not repair_interrupted_run():
        sys.exit(2)
    started = time.time()
    rows = []
    ok = True
    originals = {}
    baselines = {}
    for index, (name, what, rel, old, new, args) in enumerate(MUTATIONS):
        if only and name not in only:
            continue
        if shard and index % shard[1] != shard[0]:
            continue
        path = ROOT / rel
        shown = shown_command(args)
        if not path.exists():
            rows.append((name, what, rel, shown, "NOT APPLIED (the file does not exist)", ""))
            ok = False
            print(f"{name}: {rel} does not exist", flush=True)
            continue
        original = read(path)
        count = original.count(old)
        if count != 1:
            rows.append((name, what, rel, shown, f"NOT APPLIED (pattern found {count} times)", ""))
            ok = False
            print(f"{name}: pattern found {count} times", flush=True)
            continue
        broken = baseline(args, baselines)
        if broken:
            rows.append((name, what, rel, shown, f"INVALID ({broken})", ""))
            ok = False
            print(f"{name}: {broken}", flush=True)
            continue
        originals.setdefault(rel, original)
        t0 = time.time()
        mutated = original.replace(old, new)
        saved = save_backup(rel, original, mutated)
        try:
            write(path, mutated)
            code, ran, built, failed = run_test(args)
        finally:
            write(path, original)
            saved.unlink()
        if read(path) != original:
            print(f"{name}: {rel} was not restored", flush=True)
            sys.exit(2)
        if not built:
            verdict = "INVALID (mutant does not build)"
            ok = False
        elif code != 0 and ran:
            verdict = "KILLED"
        elif code != 0:
            verdict = "INVALID (the run failed without a failing test)"
            ok = False
        else:
            verdict = "SURVIVED (test still passes)"
            ok = False
        rows.append((name, what, rel, shown, verdict, ", ".join(sorted(set(failed)))[:160]))
        print(f"{name}: {verdict} [{time.time() - t0:.0f} s] {', '.join(failed[:2])}", flush=True)
    # Everything is back as it was: each file was compared with its original right after its
    # mutation, and every file this run touched is compared once more with the text it held
    # before the first mutation.
    left_changed = sorted(rel for rel, text in originals.items() if read(ROOT / rel) != text)
    if left_changed:
        restored = f"NOT RESTORED: {left_changed} differ(s) from what it held before the check"
        ok = False
    else:
        restored = f"restored: all {len(originals)} mutated files are byte-identical to what they were before the check"
    commit, dirty = head_commit()
    how = "`python3 scripts/mutation_check.py" + (f" --only {','.join(only)}" if only else "") + (f" --shard {shard[0]}/{shard[1]}" if shard else "") + "`"
    if rows_path:
        rows_path.parent.mkdir(parents=True, exist_ok=True)
        rows_path.write_text(json.dumps({"commit": commit, "dirty": dirty, "restored": restored, "seconds": time.time() - started, "rows": rows}, indent=1), encoding="utf-8")
    text, killed = report(rows, restored, commit, dirty, how)
    if out_path:
        out_path.parent.mkdir(parents=True, exist_ok=True)
        out_path.write_text(text, encoding="utf-8")
    print(f"{killed}/{len(rows)} killed; {restored}")
    sys.exit(0 if ok else 1)


if __name__ == "__main__":
    main()
