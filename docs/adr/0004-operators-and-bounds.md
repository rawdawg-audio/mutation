# ADR 0004 — Operators and bounds

Status: accepted · 2026-12-22
Contract: [Mutation-TDD.md](../../Mutation-TDD.md) §4, §5 · Gates MUT-03, MUT-04
Code: `crates/core/src/spectral/{diffusion,erosion,feedback,transient}.rs`, `crates/core/src/engine.rs`

## Scope

The formulas of the operators that do not move frequencies (Warp and Replication are in ADR 0003), the points where
the TDD leaves a choice and the choice made, the proof of the feedback bound, the finite tail, and the output
stage.

## Order (fixed, not editable)

```
C  (analysis frame, kept for the detector and the blend)
 → Warp + Replication   (one fused route-scatter pass)
 → Diffusion → Erosion → Phase Mutation            = M
 → Feedback:  Y = (1 − G)·M + G·T_J(Y_prev)         memory := Y
 → Transient blend:  Z = Y + t·(C − Y)
 → synthesis, overlap-add → × wet gain → ceiling → mix with the delayed dry
```

Every stage whose amount is exactly zero is skipped or is the identity bit for bit; with all of them at zero `Z` is
`C`. The order is checked against the literal models composed in this order, and shown to differ from another
order (`mut03_operators::the_stack_composes_in_the_documented_order`).

## Diffusion

For a continuous radius `B` in [1, 12] the kernel is the convex blend of the integer triangular kernels at
`floor(B)` and `ceil(B)`; the integer kernel of radius `b` gives distance `m` the weight
`D·(b + 1 − m) / (b·(b + 1))` on each side, so both sides together carry `D` and the bin keeps `1 − D`. A
coefficient moved by `o` bins in frame `j` is multiplied by `exp(2πi·o·j·H / N) = i^(o·j)`, computed exactly as one
of `1, i, −1, −i`. DC and Nyquist are neither sources nor targets of moved content; each keeps `1 − D` of itself.
Weight that would land on an endpoint or outside is dropped, not redistributed. At most 24 destinations per bin.

Measured: an isolated bin-centred tone at full Diffusion and radius 8 puts −20.6 dB (re the tone) into the band 2.5
to 7.5 bins above it, where there was −284 dB before.

## The pattern: Erosion and Phase Mutation

Groups of 8 bins; group `g` covers bins `8g … 8g + 7`; a bin interpolates linearly between the **values** of groups
`floor(k / 8)` and `floor(k / 8) + 1` (130 groups for 1025 bins).

* **Hash** (the TDD allows "e.g. SplitMix64"; this is the choice, and changing it changes every preset's sound):
  `u(seed, group, stream) = (SplitMix64((seed << 40) xor (stream << 32) xor group) >> 11) / 2^53`, with stream 0
  for the erosion mask and 1 for the phase pattern.
* **Clock:** `tau` advances by `V / fs` per input sample (with the smoothed `V`) and wraps at 1. It starts at 0 on
  prepare and reset and does not follow the host transport.
* **Mask:** `m_g = 0.5 + 0.5·sin(2π·tau + 2π·u(seed, g, 0))`; pass `= smoothstep(q − 0.08, q + 0.08, m)` with
  `q = 1 − Density`; gain `= (1 − E) + E·pass`. The same gains for both channels.
* **Phase pattern:** `q_g = sin(2π·tau + 2π·u(seed, g, 1))`; interior bins are multiplied by `exp(iπ·A·q)`; DC and
  Nyquist are not rotated. The same rotation for both channels.

**Seed changes** (TDD: "retain current values and smooth towards new target with 30 ms one-pole"). The mask moves
on its own, so a one-pole that always chased the target would low-pass the pattern itself (at Evolution 4 Hz it
would flatten the holes by a fifth) and the steady pattern would no longer be the formula. The implementation
smooths only the change: at a seed change each group stores the difference between the value it currently applies
and the new pattern's value, and that difference decays by `exp(−H / (0.03·fs))` per frame (dropped to exact zero
below 1e−9). The first frame after a change is exactly one one-pole step from the old value; with no change in
flight the pattern is exactly the formula. Measured: largest per-frame mask step 0.292 during a glide (a switch
would be up to 1.0), and bit-identical output to an engine that had the new seed from the start once the glide is
over.

Measured: full Erosion at Density 0.5 leaves noise 3.4 dB quieter; full Phase Mutation changes no magnitude
(|Z| = |C| to 1e−15 in every bin of every frame) and rotates each bin by the documented angle to 1e−9.

## Feedback

`T_J` scatters the previous output by `J` bins: source `k` goes to `floor(k + J)` with weight `1 − frac` and to the
next bin with weight `frac`, each contribution multiplied by `i^d` for destination `d` (the nominal one-frame phase
advance `2π·d·H / N`). With `J = 0` every bin, DC and Nyquist included, stays and is multiplied by `i^k`, which is
real for both endpoints (`i^0`, `i^1024`). With any other `J` only interior bins are targets; weight that would land
on an endpoint or outside is dropped. The memory is `Y`, before the transient blend, and there is no time-domain
loop: the wet gain, the ceiling and the dry path are outside the recurrence. With `G = 0` the stage copies `M` to
both `Y` and the memory, so nothing accumulates unheard and switching feedback on over silence stays silent.

### The bound

Let `B(X) = Σ_k |X[k]|` over the half spectrum.

1. **The route scatter** sends source bin `s` to at most two bins per route, with weights
   `w_route·(1 − frac)·taper` and `w_route·frac·taper`, `taper ≤ 1`, and unit-modulus rotations. The route weights
   are non-negative and sum to at most one (`(1 − W)(1 − R) + f·W(1 − R) + (1 − W)R + f·W·R ≤ 1` for the fade
   `f ≤ 1`). So the absolute weights leaving any source sum to at most one: the map is column-substochastic and
   `B(out) ≤ B(in)`.
2. **Diffusion** keeps `1 − D` and sends `D` in total (or less at the edges), with unit rotations: `B(out) ≤ B(in)`.
3. **Erosion** multiplies each bin by a gain in [0, 1]; **Phase Mutation** by a unit complex number. Neither
   increases `B`.
4. Hence `B(M) ≤ B(C)`.
5. **`T_J`** sends each source to at most two bins with weights `1 − frac` and `frac` and unit rotations:
   `B(T_J(Y)) ≤ B(Y)`.
6. So `B(Y_j) ≤ (1 − G)·B(M_j) + G·B(Y_{j−1}) ≤ max(B(C_j), B(Y_{j−1}))` for `0 ≤ G ≤ 0.96`, and by induction from a
   zero memory `B(Y_j) ≤ max_{i ≤ j} B(C_i)`. Controls may change arbitrarily between frames: each frame's
   inequality only needs that frame's weights to satisfy 1–5, which they do for every legal value (out-of-range
   values are clamped before use).
7. **The transient blend** is the convex combination `(1 − t)·Y + t·C` with `t ∈ [0, 1]`:
   `B(Z) ≤ max(B(Y), B(C))`. It does not feed back.

Checked on every frame of 24 randomized runs with random patches, extremes, bursts and gaps
(`the_frame_norm_never_exceeds_the_bound_under_random_controls`): the largest observed
`B(Y_j) / max(B(C_j), B(Y_{j−1}))` was 0.930. An algorithm that breaks one of the premises (a negative interpolation
weight, a gain above one, a renormalization after clipping) is out of contract until this section is redone.

What the bound is not: a loudness bound or a sample-peak bound. Coefficients can align in the inverse transform and
frames can align in the overlap-add. The wet ceiling handles peaks.

### Drift and incoherent material

For an integer drift each coefficient moves whole and nothing is lost. For a fractional drift two neighbouring
sources are averaged into each destination; if their phases are unrelated (noise) the average is smaller than
either, so such material decays faster than `G` per frame, by a factor of up to `1/√2` per frame at a half-bin
drift. A lobe of a steady tone has one phase across its bins and survives. Measured: with `G = 0.96` and
`J = 0.25` on a noise burst the memory's norm was 7.9e−74 after 510 silent frames; at `J = 0` it decays by exactly
0.96 per frame, which over the same span is 9e−10 of its start. This follows from the non-negative interpolation the bound needs. The factory
presets use integer drifts where a long trail is the point; the user guide says so.

### The finite tail

The engine counts the non-zero samples in each channel's N-sample history. A frame whose history is all exact zero
is "completely silent"; at the 512th consecutive one the memory is cleared to exact zero. `0.96^512 = 8.4e−10`, so
what is cut is about −181 dB below what the memory held, and it is cut deliberately so that the tail is finite and
the plugin can go quiet. Low-level input is not gated: only exact zeros count.

After the last non-zero input sample the output is exactly zero no later than `512·H + 3·N = 268 288` frames
(`TAIL_FRAMES`, the value both formats report for every patch). Measured at `G = 0.96`, `J = 0`: the last non-zero
output sample comes 265 288 frames after the last input sample, mono and stereo; the tail is audible in the
measurement 500 hops in (it is not cut early) and decays by 0.96 per frame to within 1 %. The clear happens at
exactly the 512th silent frame, not one earlier. Repeated excitation restarts the count.

## Transient detector and blend

On the unmodified input magnitudes, per channel: `flux = Σ max(0, A_j − A_{j−1}) / max(Σ A_j, 1e−8)`, clamped to
[0, 1] (zero if the sum is not finite). The stereo detector uses the larger of the two fluxes and one envelope:
`e = max(smoothstep(0.12, 0.55, flux), e_prev·exp(−H / (0.045·fs)))`, dropped to exact zero below 1e−9. The blend
is `t = Protect·e`, the same for both channels. The detector runs at Protect 0 too, but with `t = 0` nothing of
`C` enters: a transient on one channel then leaves the other untouched (measured bit for bit).

Measured (patch: Phase 1, Diffusion 0.8 at 10 bins; correlation between the dry signal and the aligned wet signal
over the first 8 ms after each onset, `mut04_gain_transients`):

| Fixture | Protect 0 | Protect 0.5 | Protect 1 |
|---|---:|---:|---:|
| Synthetic drum pattern, 11 hits | 0.318 | 0.963 | 0.999 |
| Isolated 1 ms clicks, 10 | −0.067 | 0.988 | 1.000 |
| Steady 880 Hz tone, after 1 s | no difference between Protect 0 and 1 (below −300 dB), blend 0 | | |

So Protect restores attacks measurably and leaves steady material alone. Its limits: it restores the whole frame,
not only the transient within it, so for about 45 ms after an attack the effect is reduced on everything in that
frame; a quiet attack over a loud steady background has little flux and is not protected; and what the blend
restores is the original spectrum, which is not the same as preserving the time-domain transient of the
*transformed* sound.

## Output stage

* **Input:** NaN and infinities become 0; finite samples are clamped to ±8 (about +18 dBFS); both are counted.
  Subnormals are legal input and pass unchanged.
* **Wet gain:** −36 to +12 dB on the reconstructed signal only, smoothed in the linear-gain domain.
* **Ceiling** on the wet signal only: linear up to 0.85, then
  `sign·(0.85 + 0.14·(1 − exp(−(|a| − 0.85) / 0.14)))`, never above 0.99. Samples it changed are counted.
* **Mix:** `(1 − m)·dry + m·wet` with `m = Mix·(1 − Bypass)`, both smoothed per sample; exact branches at `m = 0`
  (the dry `f32` sample) and `m = 1` (the wet sample). Linear, so the neutral path does not gain 3 dB at 50 %
  (measured level change 0.000000 dB at every mix).
* **Bypass:** a linear ramp of `round(0.005·fs)` samples (240 at 48 kHz) held as an integer position, so both ends
  are exact and a retarget continues from the current position. Processing and all histories continue while
  bypassed; the latency does not change.
* **Bounds:** the dry signal is never limited, so the mixed output is bounded by `max(|delayed dry|, 0.99)` and by
  8, not by 0.99.

## Smoothing

One-pole per sample, `v += (target − v)·(1 − exp(−1 / (τ·fs)))`, in the plain domain, in the natural-log domain
(Pivot, Evolution) or in the linear-gain domain (Wet Gain); the smoother snaps to its target when within
`1e−8·max(1, range)` of it (range measured in the smoothing domain), which takes about 18.4 time constants, and a
settled parameter reads as its exact plain target (not as `exp(ln(x))`). Warp Mode and Seed are taken at the next
frame. The spectral controls are read from their smoothers when a frame completes.

## Verification

`mut03_operators` (12 tests), `mut04_gain_transients` (9 tests), the unit tests of each operator module and of the
engine, and the mutations listed in `docs/verification/mutation.md`.
