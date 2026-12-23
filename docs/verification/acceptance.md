# Acceptance evidence, gate by gate (core gates)

What each core gate of [Mutation-TDD.md](../../Mutation-TDD.md) §11 requires, the test that exercises it, and what
was measured. Machine, commands and exit codes are in [README.md](README.md); the full log of the run these numbers
come from is [logs/core-tests-linux.txt](logs/core-tests-linux.txt). The adapter, editor, package and host gates are
in [hosts-and-validators.md](hosts-and-validators.md).

Every test named here runs the production engine (`mut_core::Engine`) and compares it with the independent
reference in `crates/core/tests/common/mod.rs`: a direct O(N²) DFT, the streaming overlap-add written from TDD §3.1,
and the operators in their literal form with their own hash and noise generators. Nothing is compared with itself.

## MUT-01 — STFT (`crates/core/tests/mut01_stft.rs`, 10 tests)

| Requirement | Test | Result |
|---|---|---|
| Exact window overlap sum | `the_squared_window_overlaps_to_exactly_two` | max deviation of `Σ w²` from 2: 8.9e−16 |
| The reference is itself a perfect-reconstruction system | `the_reference_model_itself_reconstructs` | error < 1e−12 |
| Production analysis equals the direct DFT | `production_analysis_frames_match_the_direct_dft` | every bin of six frames within 1e−13; DC and Nyquist real |
| Impulse latency N including start-up and drain | `impulses_come_out_exactly_n_frames_later_from_the_first_sample_on` | impulses at samples 0, 1, 100, 511, 512, 513, 1023, 2047, 2048, 3000 all appear 2048 frames later; nothing before |
| Neutral error ≤ 2e−6, mono and stereo, all named rates | `neutral_reconstruction_nulls_at_every_rate_mono_and_stereo` | see table below |
| DC, Nyquist, chirp, off-bin tone, zeros | `dc_nyquist_chirp_and_silence` | 2.1e−16, 2.0e−16, 1.5e−16, 1.4e−16; silence stays bit-exact zero and the engine reports quiet |
| The neutral transform is not a bypass | `the_neutral_wet_path_is_the_transform_not_a_dry_shortcut` | matches the independent overlap-add model within 4e−8 (the `f32` step); differs in bits from the exact dry path; follows a scaled spectrum |
| In-place, separate buffers, ring wrap, arbitrary blocks | `separate_buffers_in_place_and_any_block_size_give_the_same_bits` | blocks of 1, 7, 64, 127, 256, 511, 512, 513, 1024, 2048, 5000 and separate buffers: identical bits; mono equals stereo left |
| Drain and reset | `the_tail_drains_to_exact_zero_and_reset_restarts_the_timeline` | residue < 1e−12 for one window after the signal, then exact zero; reset replays like a fresh engine |
| Rates and layouts refused | `prepare_refuses_unsupported_rates_and_layouts` | 22.05 kHz, 384 kHz and 3 channels refused |

Neutral reconstruction, input uniform noise in [−0.5, 0.5] (rms −11.8 dBFS), `f32` in and out, bound 2e−6:

| Sample rate | max error | rms error |
|---:|---:|---:|
| 32 000 Hz | 1.30e−16 | 1.03e−17 |
| 44 100 Hz | 1.91e−16 | 9.80e−18 |
| 48 000 Hz | 1.25e−16 | 9.53e−18 |
| 88 200 Hz | 1.50e−16 | 9.58e−18 |
| 96 000 Hz | 1.49e−16 | 9.66e−18 |
| 176 400 Hz | 1.53e−16 | 1.04e−17 |
| 192 000 Hz | 1.18e−16 | 9.81e−18 |

(The errors are below the `f32` step at these levels because the `f64` reconstruction rounds back to the input's
own `f32` value almost everywhere.)

## MUT-02 — Remap and phase (`mut02_remap.rs`, 11 tests; unit tests in `phase.rs`, `warp.rs`, `replicate.rs`)

| Requirement | Test | Result |
|---|---|---|
| Analytic maps, monotonic Bend, identity cases | unit tests `maps_match_their_formulas`, `bend_is_monotonic_for_every_shape`, `identity_and_band_tests` | pass |
| Peak picking, plateaus, floor, groups, ties, matching within two bins | unit tests in `phase.rs` | pass |
| Phase unwrap, seeded first phase, matched advance | unit tests `instantaneous_bin_*`, `a_matched_peak_advances_by_the_mapped_instantaneous_frequency`, `mirror_reverses_the_lobe_and_conjugates_its_relative_phase` | advance error < 1e−9 rad |
| Translate, Mirror, Bend on bin-centred and off-bin tones within `max(1 Hz, 0.2 bin)` | `steady_tones_land_where_the_maps_say` | 18 fixtures × 3 maps at 44.1, 48, 96 kHz: frequency error below 0.001 Hz everywhere; amplitudes 0.85 to 1.00 of nominal; strongest other component −49 dB or lower |
| Replication: three components | `replication_makes_three_components_at_the_interval` | main 0.200 (nominal 0.2), copies 0.340 to 0.400 (nominal 0.4), frequency error below 0.001 Hz, nothing else above −44 dB |
| Zero replication adds nothing; Shape 0 is the direct spectrum | `zero_replication_adds_no_branches_and_warp_stays_exact_at_zero_shape` | bit-identical to neutral |
| No wrapped aliases | `content_mapped_out_of_the_band_disappears_instead_of_folding` | shifted above Nyquist, below DC, mirrored below DC, bent out of band, replica above Nyquist: residue below 1e−4 of the input, nothing at the alias frequency; no gain compensation for the lost replica |
| Broad noise | `broad_noise_stays_finite_and_never_grows_the_frame_norm` | `B(out) ≤ B(in)` on every frame; largest ratio 0.456; endpoints real |
| Mono equivalence, stereo identity | `mono_equals_stereo_left_and_identical_channels_stay_identical` | bit-identical |
| Fallbacks | `below_the_peak_floor_only_the_identity_branch_plays` | −160 dBFS input: only the direct branch; silence in, exact silence out |
| Mode transition | `a_mode_change_fades_out_switches_and_fades_in`, `during_a_mode_change_the_unwarped_part_keeps_playing` | warped gains 1, 0.5, 0 (switch), 0.5, 1; the direct half untouched; the tone ends where the new map puts it |
| Rapid toggles | `rapid_toggles_follow_the_latest_request_without_faults` | a different mode every frame for 30 frames: no fault, warped part never above half, last request wins, replay identical |
| Sidebands, loss, the placement question | `lobe_placement_evidence_for_adr_0003` | table in [ADR 0003](../adr/0003-stft-and-phase.md): the TDD-literal rule loses up to 8.0 dB on an off-bin tone under Bend, the implemented rule 1.4 dB |

Limits are stated in ADR 0003; no claim of perfect tone quality is made.

## MUT-03 — Operators and feedback (`mut03_operators.rs`, 13 tests)

| Requirement | Test | Result |
|---|---|---|
| Diffusion against the literal scatter; neighbouring energy | `diffusion_matches_the_literal_scatter_and_spreads_an_isolated_tone` | time-domain error < 2e−7 for four settings; neighbouring band (+2.5 to +7.5 bins) from −284.5 dB to −20.6 dB re the tone; amount 0 bit-identical |
| Erosion: mask bounds, evolution, seed repeat | `erosion_follows_the_seeded_mask_and_evolves_with_the_clock` | error < 2e−7 against the literal mask for three settings; gains in [0, 1]; half a period moves most of the mask; same seed same bits, other seed other bits; Erosion 0 hides the mask completely; full erosion at density 0.5 leaves noise 3.4 dB quieter |
| Phase: unit magnitude, neutral | `phase_mutation_rotates_without_changing_any_magnitude` | every bin of every frame keeps its magnitude to 1e−15 and rotates by the documented angle to 1e−9; DC and Nyquist untouched; channels identical |
| Drift and recurrence, closed form | `feedback_matches_the_recurrence_and_its_closed_form` | error < 2e−7 against the literal recurrence for six (G, J) pairs including ±8 and fractional drifts; a steady bin follows `y = (1−g)M + g·i^k·y` to 1e−12 and never exceeds its input |
| G = 0 leaves nothing | `zero_feedback_leaves_nothing_behind` | bit-identical to neutral; feedback switched on over silence stays silent |
| Norm proof as a property, per operator and stack, with automation | `the_frame_norm_never_exceeds_the_bound_under_random_controls` | 24 randomized runs × 120 frames, mono and stereo, 44.1 and 48 kHz, random patches, forced G = 0.96 and J = ±8: `B(Y_j) ≤ max(B(C_j), B(Y_{j−1}))` on every frame (largest ratio 0.930); blend bound holds; endpoints real; wet ≤ 0.99; no fault |
| Each operator alone, tight | `each_operator_alone_keeps_its_own_tight_bound` | Diffusion (three settings), Erosion, Phase, Bend, Translate, Mirror and Replication each alone on noise: `B(M) ≤ B(C)` on every frame (Phase: equal); Feedback alone for five (G, J) pairs: `B(Y) ≤ (1−G)·B(C) + G·B(Y′)` on every frame, nearly met at zero drift. Added after the mutation check showed the randomized test could not see a single operator gaining norm |
| Exact, conservative tail | `the_tail_is_real_finite_and_within_the_reported_bound` | last non-zero output 265 288 frames after the last input sample (mono and stereo); reported bound 268 288; still sounding 500 hops in; decay 0.96 per frame within 1 % |
| 512-hop clear | `the_memory_is_cleared_after_exactly_512_silent_frames` | live at the 511th silent frame, exact zero at the 512th; 300-frame gaps do not clear |
| No spontaneous output | `nothing_comes_out_of_silence_for_any_patch` | 40 random patches at +12 dB with automation: every sample bit-exact zero |
| Subnormal input, reset | `subnormal_input_and_reset` | finite, ends quiet, not counted as invalid; reset clears at once and keeps the patch |
| Order of the chain, with the detector | `the_stack_composes_in_the_documented_order` | error < 2e−7 against the literal models composed in the documented order; another order differs by more than 1e−3 |
| Seed glide | `a_seed_change_glides_instead_of_jumping` | first frame is one one-pole step (to 1e−9); largest per-frame mask step 0.292 against 0.299 for one step; afterwards bit-identical to the new seed's pattern |

The proof is in [ADR 0004](../adr/0004-operators-and-bounds.md).

## MUT-04 — Gain and transients (`mut04_gain_transients.rs`, 9 tests)

| Requirement | Test | Result |
|---|---|---|
| Neutral wet, dry and mix null; no +3 dB | `neutral_dry_wet_and_any_mix_null_against_the_delayed_input` | max error 0 (Mix 0, bit-exact) to 1.2e−16 (Mix 1); level change 0.000000 dB at every mix |
| Delay-aligned bypass | `full_bypass_is_bit_exact_and_keeps_the_latency` | engaged bypass is the delayed input bit for bit under a heavy patch; latency unchanged; the engine keeps running inside |
| Ramp | `the_bypass_ramp_is_linear_five_milliseconds_and_exact_at_both_ends` | 240 samples at 48 kHz, linear to 2e−7, dry and wet samples bit-exact at the ends |
| Rapid toggles | `rapid_bypass_toggles_retarget_from_where_they_are` | toggles every 100 samples follow the position model to 2e−7; any partition identical |
| Wet gain on the wet signal only | `wet_gain_acts_on_the_wet_signal_only` | Mix 0 unaffected; Mix 1 scaled by exactly the gain; Mix 0.5 as computed |
| Wet peak ≤ 0.99; counters real | `the_wet_signal_never_exceeds_the_ceiling_and_the_counters_are_real` | full-scale noise at +12 dB: peak ≤ 0.99 and > 0.98, output equals the documented curve to 2e−6, protection count > 1000, pre and post peaks reported, nothing engaged on a normal signal |
| Above full scale and NaN | `legal_headroom_passes_dry_and_invalid_input_is_sanitized_and_counted` | ±6.0 dry passes bit for bit; mix bounded by `max(|dry|, 0.99)` and 8; NaN, ±Inf, ±1e30 become 0 or ±8 and are counted exactly; a block of NaN gives exact silence; no DSP fault |
| Attack correlation with and without Protect | `protect_restores_attacks_measurably_and_leaves_steady_tones_alone` | drums 0.318 → 0.963 → 0.999 (Protect 0, 0.5, 1); clicks −0.067 → 0.988 → 1.000; steady tone unchanged |
| Linked detector; no leak at 0 | `the_detector_is_linked_and_zero_protect_leaks_nothing` | a hit on the left protects the right by the same amount; at Protect 0 the right channel does not depend on the left |

## MUT-05 — Timeline (`mut05_timeline.rs`, 10 tests)

| Requirement | Test | Result |
|---|---|---|
| Sample-offset smoothing | `a_mix_event_starts_its_glide_at_exactly_its_sample` | bit-identical before the event's sample for four partitions; the 10 ms one-pole from that sample on to 2e−7; ends on the exact dry signal |
| Hop snapshots, log-domain glide, exact snap | `spectral_controls_are_read_when_a_frame_completes` | frames before the event unchanged; frame values equal the closed-form smoother to 1e−12; all smoothers end exactly on target |
| Canonical order | `same_sample_events_apply_in_delivered_order` | the later of two same-sample events wins |
| Boundary offset | `the_end_boundary_offset_is_the_first_sample_of_the_next_block` | `offset == frames` equals offset 0 of the next block bit for bit; visible to queries at once; one past it is rejected |
| Zero flush | `a_zero_frame_flush_moves_targets_without_moving_time` | no time passes; queries see the values; equals the same events at offset 0; a flush with a non-zero offset is rejected |
| Malformed and excess events | `malformed_and_oversized_event_sets_are_rejected_as_a_whole` | NaN, infinity, offset beyond the block, decreasing offsets, 4097 events: patch untouched (including the set's valid part), audio bit-identical to no events, counter exact; 4096 admitted; unknown IDs ignored and counted; out-of-range values clamped |
| Partition independence | `any_block_partition_of_the_same_stream_gives_the_same_bits` | three scenarios (48, 44.1, 96 kHz; up to one event every 4 samples; worst stack), stereo and mono: blocks of 1, 7, 64, 127, 256, 511, 512, 2048, mixed and 97 random sizes all bit-identical, with an engine prepared for 64 frames |
| Rapid mode and seed changes | `rapid_mode_and_seed_automation_is_deterministic_and_bounded` | a change every 64 samples: finite, no fault, identical across partitions |
| At rest | `at_rest_waits_for_the_mode_fade_the_seed_glide_and_the_smoothers` | a mode, seed or control change made over silence keeps the engine quiet but not at rest until its frames have run; once at rest, later audio equals that of an engine given the same patch from the start |
| Back to neutral | `returning_every_control_to_neutral_returns_to_the_exact_neutral_path` | after loading the default patch every smoother reads its exact target and the wet frame is the analysis frame again |

## MUT-06 — Real time, core part (`mut06_realtime.rs`, 5 tests)

| Requirement | Test | Result |
|---|---|---|
| Zero allocations and frees | `processing_never_allocates_or_frees` | 0 allocations, 0 frees over worst stack, dense automation, blocks from 0 to 16 384 frames on an engine prepared for 256, invalid input, rejected sets, layout errors, flush, load, reset, meter, telemetry with room and overflowing; 44.1, 48, 192 kHz; mono and stereo |
| The guard works | `the_guard_itself_counts` | sees one allocation and one free |
| Fixed memory | `memory_is_fixed_and_does_not_depend_on_the_block_size` | 504 926 bytes for a stereo engine (FFT plans excluded), the same for a block of 1 and of 1 048 576 |
| Transports | `the_transports_do_not_allocate_on_the_audio_side` | 0 allocations |
| Concurrency of apply, load, query | `edits_restores_queries_and_telemetry_stay_coherent_under_real_concurrency` | audio, main and editor threads: no torn restore, no out-of-range query, telemetry frames in order; ends by handshake |

The adapters' part of MUT-06 (the real process callbacks under the same allocator) is in
[hosts-and-validators.md](hosts-and-validators.md); timing is in [bench.md](bench.md).

## MUT-07 — State (`mut07_state.rs`, 7 tests; unit tests in `state.rs`, `params.rs`, `presets.rs`)

| Requirement | Test | Result |
|---|---|---|
| Golden identity and schema | `golden_identities`, unit test `the_default_state_is_the_golden_document` | names, IDs, class IDs, kinds, limits and the 19-line schema match the contract |
| Invalid documents rejected atomically | unit test `strict_validation_rejects_every_kind_of_bad_document`, `a_rejected_document_changes_nothing_in_a_running_engine` | empty, truncated, trailing data, two documents, not UTF-8, duplicate keys at both levels, wrong kind, wrong or non-integer version, unknown and missing keys, wrong types, out of range, fractional stepped values, oversize: all rejected; a running engine's patch and audio are untouched |
| Active load | `loading_on_a_running_engine_keeps_the_history_and_applies_one_coherent_set` | bit-identical to the same 19 values as events at that block boundary; no reset |
| Ordering with stale updates; save and query of pending values | `a_restore_supersedes_older_edits_and_later_automation_wins` | the older edit is dropped, the newer applied, automation wins, the saved document is the restored patch |
| Reset | `reset_clears_every_history_and_keeps_the_patch` | replays bit-identically to a fresh engine; patch kept |
| Portable documents | `documents_are_portable_and_every_factory_preset_round_trips` | LF-only ASCII, pure function of the patch; 17 presets and 500 random patches round-trip bit for bit |
| Isolation | `instances_are_isolated` | three interleaved engines at different rates give the same bits as alone |

## MUT-12 — Resilience, core part, short form (`mut12_resilience.rs`, 5 tests)

| Requirement | Test | Result |
|---|---|---|
| Randomized abuse | `randomized_abuse_stays_finite_bounded_and_fault_free` | five scenarios (32 to 192 kHz, mono and stereo, 8 s each): loud noise, +18 dBFS, DC, Nyquist, bins 1 and 1022, an impulse per hop, subnormals, NaN and infinities, random automation, events on and around frame boundaries, preset loads, unread telemetry: finite, bounded, 0 DSP faults, invalid samples counted exactly, quiet within the reported tail, exact zero afterwards |
| Deterministic replay | `the_same_scenario_replays_bit_for_bit` | same seed same bits and same meter |
| Wet-only ceiling under abuse | `wet_only_output_never_passes_the_ceiling_under_abuse` | ±8 input at +12 dB with random automation: peak ≤ 0.99 |
| Create and destroy | `engines_can_be_created_and_destroyed_repeatedly` | 200 engines at all seven rates |
| Every preset on every stimulus | `every_factory_preset_survives_every_stimulus_without_faults` | 17 × 12: finite, no fault |

The 30-minute runs are `cargo xtask soak`; their results are in [README.md](README.md).

## The same suite as Windows executables

The core test executables were also cross-built for `x86_64-pc-windows-gnu` and run on Windows 11 through WSL
interop (last on 2026-12-23, with the whole workspace: 298 tests): 79 unit tests and all 70 core acceptance tests passed. This is a MinGW build run on the
developer's Windows; it is **not** the MSVC build the contract asks for. The MSVC build of the same suite passes
in CI (298 tests, [verification README](README.md)).
