# ADR 0003 — The STFT timeline and phase handling

Status: accepted; one proposed TDD amendment awaits the owner (lobe placement) · 2026-12-22
Contract: [Mutation-TDD.md](../../Mutation-TDD.md) §3 · Gates MUT-01, MUT-02
Code: `crates/core/src/spectral/{stft,phase,warp,replicate}.rs`, `crates/core/src/engine.rs`

## Scope

How audio becomes frames and frames become audio, what "phase" means in a frame, and how a spectral lobe is moved to
another frequency without tearing its phase. The operators that do not move frequencies are in ADR 0004.

## The timeline (implemented exactly as TDD §3.1)

N = 2048, H = 512, K = 1025 bins. With `x[n < 0] = 0`, frame `j ≥ 0` covers input samples `s_j … s_j + N − 1`,
`s_j = (j + 1)·H − N`, and is computed right after sample `(j + 1)·H − 1` arrives.

```
w[m]   = sqrt(0.5 − 0.5·cos(2π·m / N))                    periodic square-root Hann
X_j[k] = Σ_m x[s_j + m]·w[m]·exp(−2πi·k·m / N) / N        realfft forward, then the 1/N
C_j[k] = (−1)^k · X_j[k]                                   phase referred to the window centre
```

Synthesis undoes the `(−1)^k`, forces the DC and Nyquist bins real, runs the inverse real FFT (unnormalized:
`realfft`'s inverse does not divide, and the `1/N` is already in the coefficients), multiplies by `w[m] / 2` and adds
the frame into the output at `s_j + N + m`. Four squared windows overlap to exactly 2 (measured deviation 8.9e−16),
which the `1/2` removes. Output sample `n` is read before input sample `n` is stored, so in-place processing is
safe; a frame's first output sample is the one emitted right after the frame is computed, so no frame is ever late.

One ring of N samples per channel is both the analysis history and the dry delay, so dry and wet cannot drift
apart. Internal arithmetic is `f64` (the TDD's preference; at the measured cost there was no reason to trade it:
bench in `docs/verification/bench.md`). The frame counter, ring position and pattern clock advance per sample of
the absolute stream and never look at block boundaries.

**Latency** is N = 2048 frames by construction and by measurement: an impulse at sample `a` comes out at `a + 2048`
for `a` from 0 to 3000, nothing audible before it (`mut01_stft`).

**Measured reconstruction** (production engine, `f32` in and out, noise in [−0.5, 0.5], 32 kHz to 192 kHz, mono and
stereo): maximum error 1.2e−16 to 1.9e−16, far inside the contract's 2e−6. The engine's analysis frames match the
independent direct DFT to 1e−13 and its output matches the independent overlap-add model to the `f32`
quantization (4e−8). The neutral wet path is shown not to be a dry shortcut by three things: it carries the
transform's rounding residue where the dry path is bit-exact, it follows a scaled spectrum, and a mutated window or
scale breaks it (`docs/verification/mutation.md`).

After the input stops, the frames that still contain it reconstruct rounding residue (about 1e−16) for up to one
more window; after that the output is exact zero. `Engine::is_quiet` waits for the exact zero.

## Phase in a frame

`C_j[k]` is referred to the window centre: a steady sinusoid at `ν` bins has the same phase in every bin of its
main lobe, and that phase advances by `2π·ν·H / N = ν·π/2` per frame. The instantaneous frequency of bin `k` is
estimated as the TDD writes it:

```
expected = k·π/2              (reduced exactly through k mod 4)
delta    = wrap(arg(C_j[k]·conj(C_(j−1)[k])) − expected)        principal value in [−π, π)
ν        = k + delta·2/π      bins, bounded to [0, K − 1]
```

The previous spectrum is kept every frame, neutral or not, so the estimate is available the moment a route becomes
active. When either magnitude is below 1e−8, missing or non-finite there is no estimate: the bin centre is used and
the route's phase for that peak starts anew.

## Moving lobes instead of bins

The fused Warp/Replication pass (`replicate.rs`) follows TDD §3.2:

* **Peaks:** interior bins with `A[k] > A[k−1]`, `A[k] ≥ A[k+1]` (the lower bin of a tied plateau) and
  `A[k] ≥ 1e−7` (about −140 dBFS; below it nothing is moved and only the direct spectrum plays). DC and Nyquist are
  never peaks.
* **Groups:** every interior bin belongs to its nearest peak by index, a tie going to the lower peak. With no peak
  the transformed routes contribute nothing.
* **Matching:** peaks are matched in ascending order to the nearest unclaimed peak of the previous frame within two
  bins (order of preference 0, −1, +1, −2, +2). Bounded: five probes per peak, no sorting, no allocation.
* **Routes:** the direct spectrum with weight `(1 − W)(1 − R)` and five transformed routes: warped main
  `W(1 − R)`, unwarped up and down `(1 − W)·R/2` each, warped up and down `W·R/2` each. Each transformed route keeps
  one propagated phase per peak: a matched peak advances by `π/2` times its **mapped** instantaneous frequency in
  bins; a new peak starts from the source phase (from its negative under Mirror). The whole group is rotated by the
  one factor `exp(i(φ_route − θ_peak))` (under Mirror: conjugated, then `exp(i(φ_route + θ_peak))`), so the lobe
  keeps its internal phase relations, and it is written around the target with its bin offsets kept (reversed under
  Mirror). A fractional target scatters to the two neighbouring bins with weights `1 − frac` and `frac`.
* **Edges:** a route whose target peak or mapped instantaneous frequency is not strictly inside the band is
  omitted for that peak; arriving weight is multiplied by 0 on DC and Nyquist and 0.5 on the bin next to each.
  Nothing is folded, nothing is renormalized.
* **A route that carries no weight is inactive**; when it gets weight again its peaks start from the source phase.
  Since weights come from smoothed controls, that start happens at a weight near zero.

Per channel, with no reference to the other channel: identical inputs give identical channels, and mono equals the
left channel of stereo (`mut02_remap`).

## Proposed amendment: where a moved lobe is centred

TDD §3.2 says: *"Target bin positions use mapped peak center and local offset; phase increments use the mapped
instantaneous peak frequency."* Read literally, the peak **bin** `p` is mapped and the lobe is written around
`map(p)`. But the lobe is not centred on `p`: it is centred on the tone's real position `ν`, up to half a bin away.
For a map of slope `s` the lobe then lands `(s − 1)·(ν − p)` bins away from the frequency its phase advances at.
Inside every frame the lobe says one frequency and the phase progression another, and the difference is lost in the
overlap-add.

The implementation instead writes the lobe so that its measured centre lands on the mapped instantaneous frequency:
the peak bin goes to `map(ν) + (p − ν)` (to `map(ν) − (p − ν)` under Mirror). Where the map has slope one
(Translate) the two rules are identical; under Mirror they are identical as well; they differ for Bend and for the
replicas.

Measured on the production engine, Bend with exponent 2 around 1 kHz, steady sine, amplitude of the mapped tone
relative to the input (`mut02_remap::lobe_placement_evidence_for_adr_0003`):

| Input | Output | Slope | Peak-bin rule (TDD literal) | Instantaneous rule (implemented) |
|---:|---:|---:|---:|---:|
| 1009.3 Hz | 1018.7 Hz | 2.0 | 0.863 | 0.856 |
| 1500.0 Hz | 2250.0 Hz | 3.0 | 1.000 | 1.000 |
| 2011.7 Hz | 4046.9 Hz | 4.0 | 0.776 | 0.924 |
| 2500.7 Hz | 6253.5 Hz | 5.0 | **0.400** | 0.943 |
| 3002.9 Hz | 9017.4 Hz | 6.0 | 0.776 | 0.859 |
| worst | | | 0.400 (−8.0 dB) | 0.856 (−1.4 dB) |

Both rules put the tone at the mapped frequency to within 0.001 Hz. The literal rule makes a tone's level depend on
where it happens to sit between two bins, by up to 8 dB at this setting and more at stronger ones; the implemented
rule leaves only the interpolation loss.

**Status:** this is a deviation from one sentence of the TDD, made because the literal rule is measurably worse at
what the same section asks for (coherent lobes), and recorded here rather than made silently. Both rules exist in
the code (`replicate::Placement`); the engine uses `Instantaneous`; `Engine::set_lobe_placement` exists for this
measurement only. **The owner decides:** accept the amendment (replace the sentence with "the lobe is placed so
that its measured centre lands on the mapped instantaneous frequency; without an estimate the bin centre is used"),
or ask for the literal rule, which is a one-line change of the default.

## Mode changes

A change of Warp Mode fades the three warped routes over two frames (gains 1, 0.5, 0), switches the mode in the
silent frame and drops only the warped routes' phases there, and fades back in (0.5, 1). The direct spectrum and
the unwarped replicas keep their weights throughout: "the original route keeps playing" is read as "is not
touched", not as "takes over the warped share", so the warped part dips for about three frames instead of the
unprocessed sound flashing in at full level. The fade state advances every frame whether Warp is audible or not.
The most recent request always wins: a request that changes during the fade is taken in the silent frame; a return
to the playing mode fades back in without a switch (`warp::ModeFade`, `mut02_remap`).

Bend and Translate at Shape exactly 0 are the identity map: the warped routes are not used and the direct spectrum
gets their weight, whatever Warp is. Returning Shape to 0 therefore ends with the original spectrum; the frame in
which the smoother snaps to 0 can differ from its neighbour by the phase the warped route had accumulated, which
the overlapping windows cross-fade.

## Measured limits (steady sines, amplitude 0.25, `mut02_remap`)

| Mapping | Frequency error | Amplitude re nominal | Strongest other component |
|---|---|---|---|
| Translate +750 Hz, 48 and 96 kHz (integer-bin shift) | < 0.001 Hz | 1.000 | −85 dB and lower |
| Translate +750 Hz, 44.1 kHz (fractional shift) | < 0.001 Hz | 0.921 | −52 dB |
| Mirror around 3 kHz | < 0.001 Hz | 1.000 at 48/96 kHz, 0.863 at 44.1 kHz | −49 to −54 dB (44.1 kHz) |
| Bend, exponent 2^0.5 around 1 kHz | < 0.001 Hz | 0.849 to 0.967 | −49 to −61 dB |
| Replication 0.8: main / up / down | < 0.001 Hz | 0.200 / 0.340–0.400 / 0.340–0.400 (nominal 0.2 / 0.4 / 0.4) | −44 to −60 dB |

The contract's tolerance is `max(1 Hz, 0.2 bin)`. The amplitude loss of up to 1.4 dB is the price of interpolating
between two bins with non-negative weights, which the norm bound requires (ADR 0004); a sharper interpolator would
need negative weights. These are measurements on steady isolated tones. Dense, noisy or fast-moving material does
not have isolated stable peaks: lobes are regrouped from frame to frame and new peaks start new phases, which is
heard as a grainy, metallic colouring. That colouring is part of the effect's character and also its limit; it is
not claimed to be absent.

## Verification

`mut01_stft` (10 tests) and `mut02_remap` (11 tests), plus the unit tests in `stft.rs`, `phase.rs`, `warp.rs`,
`replicate.rs`. Mutations of the FFT scale, the window, the overlap position, the phase wrap, a dropped route and a
folded frequency are in `scripts/mutation_check.py`.
