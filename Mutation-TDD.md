# MUTATION — Technical Design Document and Acceptance Contract
**Design:** 1.0 · **Target:** 0.1.0 · **Date:** 2026-12-22  
**Product:** Mutation — experimental spectral transformation effect  
**Proposed repository:** `rawdawg-audio/mutation`  
**Platforms:** Windows x64 (MSVC), Ubuntu x86_64 (22.04+) · **Formats:** CLAP, VST3  
**Proposed license:** AGPL-3.0-or-later

This document is the proposed implementation and review contract, following the rawDAWg audio ecosystem's Mandelbrot, Attractor and Event Horizon conventions. Requirements MUT-01…MUT-15 are normative once adopted. Illustrative Rust sketches may be adapted without weakening them. All performance, sound-quality and numerical thresholds are targets until measured. Identity, legal publisher and release require owner confirmation; no remote write or release is authorized by this document.

## 1. Product thesis

Mutation takes an existing audio signal, decomposes it into short-time spectra, and reshapes its magnitude, frequency and phase structure before reconstructing audio. The purpose is not a conventional EQ, pristine pitch corrector, reverb, or generic FFT playground, but an instrument-like effect for radical yet controllable transformation.

A single guitar note can become inharmonic metallic glass; a voice can become an alien texture; percussion can disintegrate into moving spectral fragments; Mandelbrot and Attractor gain entirely new timbres. The operator effects are stackable, continuously controllable, and driven by real input energy.

### v0.1 scope

- Fixed real-input STFT and weighted overlap-add (WOLA) with verified perfect reconstruction under neutral settings, fixed reported latency, aligned dry/mix/bypass.
- Six simultaneous operators in a fixed pipeline: **Warp** (Bend, Translate, Mirror), **Replication**, **Diffusion**, **Erosion**, **Phase Mutation**, and **Spectral Feedback**. A single deterministic evolving spectral mask drives erosion/phase. No generic modular DSP graph.
- Transient protection using a measured positive spectral flux detector; protection can be disabled for experimental textures. No claim of pristine pitch shifting or perfect transient reconstruction.
- Mono→mono and stereo→stereo processing, stable stereo behavior; one state/parameter/engine implementation shared by both formats.
- Native shared editor with synchronized input/output spectrograms, spectral transfer visualization, meaningful meters and editing/presets.
- ≥16 hand-curated factory patches, offline render/listen/bench/soak tools, both plugin formats on both operating systems, actual ABI/validator/host tests, packaging and CI/release machinery.

Deferred deliberately: sidechain cross-synthesis/vocoding, user-defined frequency grids/microtonal quantization, spectral freeze (already represented in Event Horizon), variable FFT size/quality or dynamic latency, multiband graph/routing, convolution, arbitrary scripts, generative synthesis without input, MIDI, MPE, tempo synchronization, external assets, additional formats/platforms and standalone DAW. These are not hidden behind flags. Mutation must work without rawDAWg, Mandelbrot, Attractor, Event Horizon or Stargate; standard routing is the integration.

### 1.1 Musical examples (targets, not claims)

- Attractor → Mutation → Event Horizon: chaotic oscillation transformed into metallic spectral clouds, then spatialized.
- Acoustic or electric guitar → Mutation: nonharmonic bending, resonant duplication and spectral glissandi.
- Vocals → Mutation: moving spectral holes or mirrored frequency structure.
- Drums → Mutation: eroded percussion with spectral trails, protected attack if desired.
- Attractor/Mandelbrot → Mutation → Stargate: spectral audio transformation followed by real audiovisual response.

Do not implement full reverb or pitch correction to make these demos sound good. Demonstrate the dry effect before any optional sibling processing.

## 2. Architecture, source references and repository

Use the existing native Rust layout. Primary effect reference: [Event Horizon](https://github.com/rawdawg-audio/event-horizon), whose README, AGENTS.md and Cargo.toml were inspected for this design (shared engine/editor/CLAP/VST3/xtask; realfft; state, evidence, and package conventions). Instrument/editor/CI references: [Mandelbrot](https://github.com/rawdawg-audio/mandelbrot) and [Attractor](https://github.com/rawdawg-audio/attractor). Attractor's PROGRESS.md was inspected: it documents two native window/host-thread defects and the Windows locale fix; review the actual fixes before adapting anything. Do not copy known bugs. [rawDAWg](https://github.com/rawdawg-audio/rawDAWg), notably its docs/PLUGIN_API.md and current host code, is a read-only reference host, not a code dependency.

Record the actual commit SHAs consulted at implementation start in ADR 0001, and the same-owner infrastructure adapted with provenance/notices. No sibling repository modifications, no rawDAWg code/IDs, no special-casing a DAW. A host defect gets a minimal standards-compliant reproduction and a verification finding. Reuse compatible boilerplate only where it saves work. Don't create a new plugin framework.

Baseline from sibling manifests: native Rust 1.99.0 / edition 2021, clack-plugin and clack-extensions 0.2.0, vst3 0.3.0, egui 0.37.0, egui-baseview 0.9.0, baseview 0.4.2 and realfft 3.5.1. Verify installed registry APIs/toolchain and license compatibility rather than guessing. Exact dependency pins, committed Cargo.lock, crates.io only; no git deps, no JUCE, no external spectral effect engine. FFT library primitives are acceptable; the STFT, phase handling and transformations are Mutation code. Core forbids unsafe; FFI and window code may use audited unsafe with SAFETY comments, denied undocumented unsafe and unsafe_op_in_unsafe_fn.

```
mutation/
  Mutation-TDD.md
  AGENTS.md
  CLAUDE.md                         # delegates to AGENTS.md
  README.md
  PROGRESS.md
  CHANGELOG.md
  CONTRIBUTING.md
  CODE_OF_CONDUCT.md
  SECURITY.md
  LICENSE
  THIRD-PARTY-NOTICES.md
  Cargo.toml
  Cargo.lock
  rust-toolchain.toml
  deny.toml
  about.hbs
  .cargo/config.toml                # cargo xtask alias
  .github/
    workflows/{ci,release}.yml
    dependabot.yml
  crates/
    core/
      Cargo.toml
      src/{lib,params,engine,events,rt,state,presets,analysis}.rs
      src/spectral/
        mod.rs
        stft.rs
        phase.rs
        warp.rs
        replicate.rs
        diffusion.rs
        erosion.rs
        feedback.rs
        transient.rs
        telemetry.rs
      tests/{mut01_*,mut02_*,mut03_*,mut04_*,mut05_*,mut06_*,mut07_*}
      tests/common/mod.rs           # independent DFT/phase/reference model
    editor/
      Cargo.toml
      src/{lib,ui,port,window,library,spectrogram}.rs
      tests/mut08_editor.rs
    clap/
      Cargo.toml
      src/...
      tests/{mut09_clap_abi,mut09_clap_gui}.rs
    vst3/
      Cargo.toml
      src/...
      tests/{mut10_vst3_abi,mut10_vst3_gui}.rs
  xtask/
    Cargo.toml
    src/...
  test-support/{alloc_guard,host_window}.rs
  scripts/
    check_pins.py
    check_test_inventory.py
    mutation_check.py
    test_release_scripts.py
    release/...
    rawdawg_journey.py
    rawdawg_drive.py
  docs/
    IMPLEMENTATION_PLAN.md
    USER_GUIDE.md
    adr/{0001-scope-identities-license,0002-invariants-failure-model,
         0003-stft-and-phase,0004-operators-and-bounds,
         0005-state-thread-and-abi-contract}.md
    verification/{README,acceptance,hosts-and-validators,rawdawg,
                  rawdawg-host-findings,bench,mutation,listening-manifest}.md
    verification/{logs,screenshots}/
```

Granularity can be reduced if helpful; this is a layout, not a requirement to create abstraction for its own sake. Core has no host SDK, GUI, project format or file dependency. Editor depends on core; adapters depend on core and editor, not each other. Single format-independent normalized parameter schema and DSP.

### 2.1 Stable identity

Propose display name **Mutation**, vendor `leo-aa88`, CLAP ID `com.leo-aa88.mutation`, 2 independent unique 128-bit VST3 class IDs (processor/controller generated once and recorded in ADR, checked for collisions with sibling IDs). Effect classification (not instrument), stereo/mono configuration. State kind `mutation-state`, v1; preset extension `.mutationpreset`. Names `Mutation.clap`, `Mutation.vst3`, packages `mutation-<version>-<linux|windows>-x86_64`. Fixed numeric parameter IDs (section 7), never recycle. No changed identity on repository transfer. Host display names, legal publisher and signing choices confirmed before distribution.

## 3. Fixed STFT engine and reconstruction (MUT-01)

### 3.1 Streaming timeline

Host audio f32, internal f64 FFT/math preferred (benchmark before choosing f32; if f32, uphold all thresholds). Sample rates finite [32 kHz,192 kHz], explicitly test 32/44.1/48/88.2/96/176.4/192 kHz. Layouts mono→mono and stereo→stereo; reject mixed/asymmetric/sidechain/unsupported sample sizes. No audio input to event bus or note port, no MIDI. Fixed N=2048, H=N/4=512, bins K=N/2+1=1025. No replan, resize or FFT size automation while active.

Let input global sample index n≥0, with x[n<0]=0. Frame j≥0 starts at s_j=(j+1)H−N and is available immediately after ingesting sample (j+1)H−1. Apply the periodic square-root Hann analysis window

```
w[m] = sqrt(0.5 - 0.5*cos(2*pi*m/N)), 0<=m<N
X_j[k] = DFT(x[s_j+m] * w[m]) / N
C_j[k] = (-1)^k * X_j[k]  # centered phase reference
```

Use a real FFT, store nonredundant half spectrum. Centering by (-1)^k references phase to the window center and makes adjacent-bin interpolation less destructive. After mutation center-unreference by (-1)^k, enforce real DC and Nyquist, reconstruct with conjugate symmetry through real IFFT. Account explicitly for FFT library scaling (if unnormalized inverse, normalized analysis coefficients already supply 1/N; unit tests independently verify scale). Synthesis multiply by w[m]/2, since for H=N/4 the squared-window sum is 2. Place reconstructed frame into output overlap ring at global indices s_j+N+m. Emit output sample n before ingesting input n; in-place host processing reads current input before overwriting. All contributing frames are computed before their first scheduled output sample. No waiting on worker thread. Startup uses zero-padded initial frames; drain with zeros as for normal audio. No incorrectly normalized first/last partial overlaps.

Reference path: if every spectral operator is neutral/disabled, use original C directly; even when mutating, retain original C for transient protection. Entire neutral wet reconstruction (not an optimized dry shortcut) must match input delayed by **N=2048 host frames** to max absolute error ≤2e−6 for input in [-.5,.5]; report RMS/null as well. FFT plans, scratch and rings constructed off RT. Ring wrap and absolute frame counters must not depend on block partition. Prefill dry delay with N zeros. Fixed latency is 46.44 ms at 44.1k, 42.67 ms at 48k, 21.33 ms at 96k, 10.67 ms at 192k. Correctly report samples to both formats; all modes share this latency so PDC works. Latency is intentionally acceptable for mixing/experimental processing but not marketed as low-latency live monitoring. No hidden zero-latency wet mode. Modified spectra can create pre-echo relative to the aligned input transient within the window; the plugin remains causal on the host timeline, but this is not a pure delay of nonlinear/transformed content. Fixed latency is the neutral alignment reference, not a promise that the wet onset always occurs at exactly input+N.

### 3.2 Analysis and phase continuity

For each non-endpoint bin k, analysis phase theta_j[k]=arg C_j[k], magnitude A_j[k]=|C_j[k]|. Frequency estimate, using principal wrapping to [-pi,pi):

```
expected = 2*pi*k*H/N
delta = wrap(theta_j[k]-theta_(j-1)[k]-expected)
nu_hz = fs*(k/N + delta/(2*pi*H))
```

For missing, nonfinite or near-zero preceding/current magnitude (threshold 1e−8 normalized coefficient), fall back to center k*fs/N and reset relevant new-route phase. Bound valid frequency estimates to [0,fs/2]. Maintain actual analysis phase every frame including neutral processing. Use centered phases consistently in interpolation and IFFT. Maintain propagated phase per active route and peak/bin, never create an arbitrary new random phase each hop. Phase is an angle modulo 2*pi, reduce every update. Derivation and limits: see [Laroche and Dolson, Improved Phase Vocoder Time-Scale Modification of Audio](https://seniordesign.cs.tcu.edu/1516Ribbit/resources/ImprovedPhaseVocoder.pdf) and [Phase-Vocoder: About this phasiness business](https://www.ee.columbia.edu/~dpwe/papers/LaroD97-phasiness.pdf). These justify phase propagation, not a claim that Mutation implements their full algorithm or avoids all phase artifacts.

For remapping (Warp, Replication), preserve locally coherent spectral lobes instead of moving unrelated FFT bins with arbitrary phases:

- Detect deterministic local magnitude peaks among interior bins using a strict > one neighbor and ≥ the other (lower-index tied plateau wins), ignore peaks below absolute threshold; group interior bins to nearest peak by index, stable tie toward lower index. If no significant peak, leave remap contribution zero for below-threshold spectrum and use ordinary identity branch (or exact per-bin center mapping for above-threshold nonpeak plateau). Define boundary tests and never allocate. Group ranges can be found with forward/backward passes.
- Track prior peaks in a ±2 bin neighborhood, match current peaks in ascending order to nearest unclaimed prior peak, tie lower index. Matching is per channel, with exact mono equivalence and stereo consistent when inputs identical. No unbounded matching or sorting.
- Each transformed branch propagates its matched peak phase by 2*pi*H*target instantaneous frequency/fs; newly appearing peak initializes from source centered phase (negative for Mirror). A bin in the group follows its peak phase plus its source-relative centered phase (negated for Mirror). Place local offset from peak center at the target peak, preserving its offset in bins (reverse order for Mirror). This preserves local spectral width, not an exact remapping of every FFT component; document. Identity branch uses original complex C without phase reconstruction. Target bin positions use mapped peak center and local offset; phase increments use the mapped instantaneous peak frequency. Fractional destination scatter to floor/ceil with nonnegative weights (sum ≤1); drop out-of-band weight rather than fold/wrap. Handle center phase before scattering and uncenter once at synthesis. Peak crossings/rapid modulation and broad noise may still produce intentional or unwanted coloration; test off-bin tones and dense material and disclose limits.
- Precompute fixed route arrays for at most six routes (identity/warped × original/up/down replicas), with transformed-route peak phase state, previous/current arrays and match flags for independent channels. Keep phases of muted routes advancing when well-defined, or reinitialize only when they are fully inactive and fade branch in. Never reset active transformed phases due to an unrelated control. No FFT replan on operator changes.

The frequency shift is an experimental spectral effect, not a general high-fidelity frequency shifter or pitch/time stretcher. Never claim perfect phase locking. Quality acceptance is measured mapping of stable tones, meaningful textures and audible review.

## 4. Mutation operators (MUT-02, MUT-03)

Fixed pipeline:

```
current input C
  -> Warp with identity blend -> Replication (up/down)
  -> Diffusion -> Erosion -> Phase Mutation
  -> Feedback recurrence -> Transient blend against C
  -> Hermitian reconstruction / WOLA -> Wet gain / protection
  -> aligned dry/wet/bypass
```

Warp and Replication may be implemented in a fused route-scatter pass to avoid repeatedly interpolating bins. In conceptual pipeline, outputs agree with this explicitly defined composition; do not turn the order into a user-editable graph. All gains nonnegative in amplitude weighting, phases rotate without changing magnitude. Out-of-band components disappear, never frequency-wrap. Use a smooth 2-bin taper at DC/Nyquist for transformed contributions and never create imaginary endpoint bins. All *unchanged* direct contributions including endpoints are preserved exactly. For nonneutral operations that operate on existing endpoints, maintain real endpoints (for diffusion/shift, exclude endpoints from moved source/target contributions and retain their unmoved fractional branch). Enforce finite values.

### 4.1 Warp (spectral displacement)

Define warp mix W ∈ [0,1], shape S∈[-1,1], pivot P in [80,8000] Hz constrained to fs/2−2 bins (prepare ranges tested; current supported fs makes 8000 valid). For f>0:

| Mode | f' | Musical effect |
|---|---|---|
| Bend | P * (f/P)^(2^(2S)) | S=0 identity; positive spreads frequency ratios away from pivot, negative compresses |
| Translate | f + 2000*S Hz | Uniform linear frequency displacement, not pitch ratio |
| Mirror | 2P − f | Spectral inversion; reverses local bin orientation and relative phase |

Bend/Translate with S=0 use identical direct C regardless of W (except Replication operations); Mirror ignores Shape with visible explanation. Blend (1−W) identity route + W warped route. For each active route map peak center and instantaneous frequency with same scalar formula; clip **contributions** at boundary, not frequency into a fixed endpoint. If target peak or transformed instant frequency is invalid/out of band, omit that route; taper target neighborhood at boundaries. Test monotonic Bend maps, constant shift, reflection, off-bin sinusoids, high-frequency removal, mode switch, parameter sweeps. Mode changes shall fade warp contribution to zero over two hops, switch/reset only affected warped-route phases when fully zero, fade back over two hops (original route keeps playing), honor most recent selection deterministically on rapid changes. No graph reset or click from switching FFT plans. Zero warp or inactive shape preserves all other effects.

### 4.2 Replication (spectral duplication)

Replication R∈[0,.8], Interval I∈[1,24] semitones. Each post-warp route branches into main with weight (1−R) and two copies with R/2 each. Copies' peak mappings multiply frequencies by 2^(±I/12); preserve local group offsets (Mirror reverses), propagate independent phases using mapped instantaneous frequency. Mix all branches by convex weights; no automatic gain boost for lost out-of-band replica. Zero replication exactly no extra branches. Identity/main direct remains original C when Warp is neutral. One octave copies of a stable sine must exhibit expected frequencies and bounded amplitude; compare against independent route mapping.

### 4.3 Diffusion (coherent spectral smearing)

Amount D∈[0,1], Radius B∈[1,12] bins (continuous). For source bin k and integer radius b, distribute (1−D) to k and D through ±m, m=1…b, using symmetric triangular weights (b+1−m)/(b(b+1)); the ± weights together sum to 1. For fractional B convexly interpolate the integer kernels at floor and ceil. Moved coefficients are phase-rotated by exp(i*2*pi*offset*j*H/N) in centered frame convention; since H/N=1/4, implement this exactly as one of ±1/±i (bounded index modulo four), ensuring nominal carrier progression for bin shifts. Do not merely smear magnitudes and reuse arbitrary destination phases. Clip moved endpoints and out-of-band weight without renormalizing. Complex destructive interference is possible and part of this design; isolated tone tests demonstrate neighboring spectral energy, not guarantee every complex voice becomes louder. Width in Hz depends on sample rate; display B bins and corresponding Hz. Zero D is exact identity. Bound work by 25 destinations/bin + constant.

### 4.4 Erosion (moving spectral holes)

Erosion E∈[0,1], Density Q∈[.05,.95] (fraction of the sinusoidal mask favored; not exact retained bin percentage), Evolution V∈[.02,4] Hz. Deterministic global pattern clock tau advances by V/fs every input sample (wrap to [0,1)); sample clock at each frame completion, no host transport dependency. Seed integer 0…65535, default 2026. Define reproducible integer hash (e.g. SplitMix64) from seed and group index, convert high 53 bits to uniform [0,1). Group spacing 8 bins; linearly interpolate adjacent **scalar pattern values**, not wrapped angles. For group g define m_g=0.5+0.5*sin(2*pi*tau + 2*pi*hash(seed,g)). At bin k let m interpolate between g=floor(k/8) and g+1. Let pass=smoothstep(Q_cut−.08,Q_cut+.08,m), Q_cut=1−Q; smoothstep clamps x then uses x*x*(3−2*x). Erosion gain G=(1−E)+E*pass. With E=1 deep coherent spectral holes sweep across the spectrum; no unseeded per-frame coin flips, no artificial noise generation. Seed changes update per-bin target masks and phases at hop boundaries; retain current values and smooth towards new target with 30 ms one-pole hop coefficient exp(−H/(.03 fs)). Erosion=0 does not leak the mask. Apply same mask pattern to both stereo channels by default.

### 4.5 Phase Mutation

Amount A∈[0,1]. Use second independently hashed group phase pattern with same tau, scalar interpolation across 8 bins. Define signed q∈[-1,1] as interpolated sin; multiply interior coefficients by exp(i*pi*A*q), smoothing seed/pattern changes in scalar domain as in Erosion. DC/Nyquist are left real/unrotated. Continuous bounded phase changes over time, intentional temporal smearing/decorrelation; not white random phase per frame. At A=0 exact identity. L/R use the same deterministic phase mutation; identical channels remain identical, no random stereo width from independent RNG. No audio-rate jitter, no claimed transient preservation at full depth.

### 4.6 Spectral Feedback (bounded recursive migration)

Feedback G∈[0,.96], Drift J∈[-8,8] bins/hop (continuous). Previous complex output Y_(j−1) is retained in preallocated array. For each bin k of previous Y, scatter towards k+J using nonnegative interpolated weights; rotate each moved contribution by exp(i*2*pi*destination_integer*H/N) to advance nominal destination-bin phase from previous hop. Interior target only for drifted sources, DC/Nyquist can stay when drift=0 with their real phase advance. For fractional J, interpolate the two destination bins and taper/discard out-of-range weight. Denote linear operator T_J. Recurrence:

```
Y_j = (1-G_j) * M_j + G_j * T_(J_j)(Y_(j-1))
```

M_j is the current output of §4.1–4.5, not the raw analysis. Store **Y before transient protection** as memory; no time-domain feedback through final limiter/dry path. G=0 exact current mutation, all memories update coherently, no latent unbounded feedback or sustain. This normalized recurrence trades immediate transient gain for bounded trails at high G; transient protection/aligned dry can restore attack. Feedback drift provides progressive spectral migration, not reapplying every expensive phase-vocoder stage to previous memory. It is a deliberate single bounded transform. Show drift in bins and Hz per hop; higher sample rates imply different physical migration speed, do not claim time/frequency invariance across fs. Feedback controls are smoothed; no freeze/infinite tail.

**Proof obligation.** Define B(C)=sum of absolute normalized half-spectrum coefficients. Every scatter/interpolation/branch stage is column-substochastic (sum of absolute contribution weights from each source ≤1); all other operators multiply by gain ≤1 or unit complex rotation (phase), so B(M)≤B(C). Clipping endpoints and out-of-band weight cannot increase B. T has B(T(Y))≤B(Y); hence B(Y_j)≤(1−G) B(M_j)+G B(Y_(j−1)). For bounded input and zero initial state the frame norm cannot exceed max input norm. This is an amplitude-norm bound, not RMS preservation or a sample peak guarantee; summations can cancel, overlap-add can create peaks. Transient blend is convex and preserves that bound. Implement independent randomized property tests per operator and combined recurrence with FP tolerance. If a later algorithm violates this proof, it is out of contract until reviewed.

After N-sample input history is all exact zero (track sanitized nonzero count), count consecutive completely silent analysis frames. After 512 such hops clear recurrence to exact zero; at max G, .96^512 is below 1e−9, so cutoff is deliberately finite and negligible in frame-norm relative to bounded starting energy. No hard gate merely because low-level input is quiet. OLA drains after cleared frame. Report conservative fixed tail **512*H+3*N host frames** (including latency allowance) for all patches; actual tail can end earlier. Test impulse, long silence, G sweeps, drift windows, repeated excitation, subnormal input and reset, exact idle. No plugin-generated sound with no input/history.

## 5. Transients, mix, safety and metering (MUT-04)

Detector uses unmodified input magnitudes before mutation: flux L=sum(max(0, A_j−A_prev)), normalized by max(sum(A_j),1e−8). Clamp [0,1]. On the first frame after silence, use actual zero previous magnitude. For stereo use max of channel flux for linked response. Define detector envelope e=max(smoothstep(.12,.55,flux), e_prev*exp(−H/(.045*fs))) (instantaneous hop attack, 45 ms decay). Final t=TransientProtect*e; output frame Z=(1−t)Y+t*C, same coefficient per channel. Run detector even at zero Protect, but when Protect=0 history cannot leak protection. This restores a proportion of the original spectral frame on attacks; it does not guarantee time-domain transients preserved exactly. Tests show improved impulse onset correlation/reduced mutation on selected transient fixtures vs steady tone, and disclose limits.

Input sanitize: reject NaN/Inf to 0; clamp finite samples to [-8,8], count altered samples. All admitted dry values are preserved bit-for-bit at Mix=0 or fully engaged Bypass after N-sample delay (f32 input, exact delay, dry endpoint branch). For ordinary audio (|x|≤1), no dry safety processing or automatic normalization. Wet gain dB applied to reconstructed signal only (−36…+12 dB); wet safety ceiling linear through |a|=.85, above sign(a)*(.85+.14*(1−exp(−(|a|−.85)/.14))) and final clamp ±.99. Finite guard on intermediate arithmetic and output; if invalid FFT/step unexpectedly occurs despite valid input, zero affected wet frame/channel, clear affected phase/feedback memory and meter DSP fault; leave aligned dry timeline intact. Do not conceal routine faults with clipping.

Aligned linear mix (1−m)dry+m*wet, m=smoothed Mix*(1−smoothed Bypass), exact endpoint branch when m=0 or 1. Use linear rather than equal-power mix to avoid +3 dB summing perfectly correlated neutral dry and wet. Wet only is limited; dry can contain legal above-full-scale floating headroom, so overall absolute bound is 8, and ≤max(peak_delayed_dry,.99), not falsely guaranteed ≤.99 for arbitrary dry input. Mix=1 wet is finite, bounded .99; neutral reconstruction null test uses low levels below knee and 0 dB gain. No auto normalization, compressors or gates. Bypass transitions via bounded 5 ms linear ramp with exact endpoints and retarget from current value; processing/history continues while bypassed so re-entry stable, no latency change. Host must not advertise zero latency bypass. During processing meter input, pre/post wet peak, mixed output peak, protection count, invalid input/DSP faults, transient blend, feedback magnitude/tail and latency. GUI consumes snapshots only.

Reset clears input/dry/OLA rings, phase/masks/temporal clock, feedback history, meters/telemetry and sample counters; retains validated patch and resets smoothers to patch. Re-activation at new sample rate reconstructs prepared state, never old FFT buffers through a rate change. Host transport stop alone does not reset a continuous effect. Exact sample partition invariance applies to identical admitted input/timed events/reset/restore sequence on same target/build/fs; no requirement of bitwise equality on different platforms.

## 6. Real-time engine and event ownership (MUT-05, MUT-06)

Engine owns FFT plans/scratch, channel rings, peak/route state, transform buffers, feedback, delay, smoothers and bounded counters. Prepare off RT. Core `#![forbid(unsafe_code)]`; no GUI or host SDK in engine. Suggested API:

```rust
fn prepare(spec: PrepareSpec, patch: Patch) -> Result<Engine, PrepareError>;
fn process(&mut self, audio: AudioBlock<'_>, events: &[TimedEvent]) -> ProcessStatus;
fn reset(&mut self);
fn latency_frames(&self) -> u32; // 2048
fn tail_frames(&self) -> u32;    // conservative finite bound
```

Audio callback and everything reachable (including adapters, reset/flush, FFT scratch APIs) has zero heap allocation AND deallocation, mutex/try_lock/spin, logging, formatting, I/O, thread creation, panic or unbounded work. Verify library FFT process calls accept prepared scratch and do not allocate. No main-thread cancellation required for audio progression; no waiting for GUI or background FFT. Callback work bound O(samples + frames_completed*(K*constant+N log N) + admitted_events). Peak matching ±2, ≤6 scatter routes, ≤25 diffusion destinations per bin, one feedback scatter and two FFTs/channel/hop. No dynamic graph or unbounded peak matching. Optimize measured hot spots with precomputed window, FFT plan, trig/phase tables and fixed scratch; no changes to sound or reduced bins to meet benchmark silently.

Events: canonical TimedParam(offset, id, value). Physical/normalized mapping one schema (§7). Apply before ingesting sample at offset; dry gain/mix smooth per sample, spectral coefficients sample smoothed values at frame completion (within at most one H interval, plus WOLA response/latency). Frame covers preceding samples, so spectral automation is frame-granular, not pointwise exact, and UI/docs must explain this. Discrete selectors at next frame and Warp Mode changes under §4.1 fade. Seed targets smoothly updated. Clock evolution sample-accurate and independent of block divisions. For same-sample CLAP events preserve delivered order; VST3 merge sorted queues by offset and parameter ID, later duplicate in same queue wins. Zero-frame flush accepts param updates at offset zero, retains last committed value and updates target/query coherence without advancing time; bounded valid no-sample calls. Decide offset==frames semantics against actual ABI: if permitted as end boundary, treat as next rendered sample (bounded pending storage), else reject under ABI rule; document and test. Unknown well-formed unsupported events ignored and counted toward admission cap. No MIDI/notes. Admit ≤4096 event/point entries per call, validate bounded metadata/offsets/nonfinite IDs/values before committing. Reject malformed/over-budget event set transactionally (counter, no partial patch edits); continue audio with prior patch and existing timeline for otherwise valid buffers. Invalid buffer/layout: return appropriate error, silence safely writable output, no unsound pointer dereference. Process larger-than-prepared valid blocks in bounded chunks, preserving absolute event offsets/frame scheduling and scratch capacity. Input/output aliasing (in-place) and separate buffers explicitly tested.

Thread ownership (ADR 0005): audio alone mutates engine. Main/control thread parses state/presets and publishes bounded fixed-size snapshots through audited lock-free mailbox/atomic ownership-transfer mechanism. No data races on non-atomic memory, no unbounded retries/audio-thread final Arc drops. State save/query coherent parameter generation including zero-sample flush and committed pending update; no torn mixed patch. Successful state load supersedes older pending params, later delivered automation wins; order with generation/sequence and actual declared lifecycle. Apply active load at next block boundary as one patch, continue history/phase and delay, smooth as normal. No transient feedback state serialized; reset separate. Invalid state leaves current and pending data untouched. DSP telemetry intentionally lossy nonblocking bounded SPSC; main can retry off RT, audio never waits; editor open/close cannot affect samples.

## 7. Parameter schema (MUT-05, MUT-07)

All numeric IDs stable, canonical plain values and normalized [0,1] mappings, finite ranges and formatting. Log units v=min*(max/min)^n; linear for other continuous ranges. Step rounding deterministic. Smooth knobs exp(−1/(tau*fs)) per sample before hop snapshot unless specified. Discrete selectors use frame transitions. All stored params automatable; seed is an integer with safe per-hop smoothing. If an adapter cannot express a stepped automatable integer correctly, fix the mapping rather than change the parameter contract. Host flags truthful. Format display/parse canonical; malformed nonfinite automation ignored/rejected before mutation, finite out-of-range host values clamped, state strict.

| ID | key / display | Domain | Default | Transition |
|---:|---|---|---:|---|
| 100 | warp_mode / Warp Mode | 0 Bend, 1 Translate, 2 Mirror | 0 | two-hop out/switch/two-hop in |
| 101 | warp_mix / Warp | 0…1 | 0 | 25 ms |
| 102 | warp_shape / Shape | −1…1 | 0 | 30 ms, inactive in Mirror |
| 103 | pivot_hz / Pivot | 80…8000 Hz log | 1000 | 30 ms log-frequency; inactive in Translate |
| 104 | replication / Replication | 0…0.8 | 0 | 25 ms |
| 105 | interval_st / Interval | 1…24 semitones | 12 | 30 ms |
| 106 | diffusion / Diffusion | 0…1 | 0 | 25 ms |
| 107 | radius_bins / Radius | 1…12 bins | 4 | 30 ms |
| 108 | erosion / Erosion | 0…1 | 0 | 25 ms |
| 109 | density / Density | .05….95 | .5 | 30 ms |
| 110 | phase / Phase Mutation | 0…1 | 0 | 30 ms |
| 111 | evolution_hz / Evolution | .02…4 Hz log | .2 | 40 ms log-rate |
| 112 | seed / Seed | integer 0…65535 | 2026 | target per hop, 30 ms mask smoothing |
| 113 | feedback / Feedback | 0….96 | 0 | 30 ms |
| 114 | drift_bins / Drift | −8…8 bins/hop | 0 | 30 ms |
| 115 | transient_protect / Protect | 0…1 | .35 | 20 ms |
| 116 | mix / Mix | 0…1 | 1 | 10 ms |
| 117 | wet_gain_db / Wet Gain | −36…+12 dB | 0 | 20 ms, linear gain domain |
| 118 | bypass / Bypass | 0/1 | 0 | exact-endpoint 5 ms linear ramp |

Default patch neutral deliberately (all mutations 0), demonstrating transparent delayed processing; default UI prominently offers factory preset audition, not silent/requiring effect. Neutral path convergence: one-pole effective values snap to exact target only when difference ≤1e−8 times max(1, physical range); apply deterministic same timeline; document all endpoints. This also ensures Mix=0 exact delayed dry and re-neutralization eventually exact. Log smoothing on listed units in transformed log domain (maintain domain-specific targets). Disabled secondary controls retain values and show why inactive; no changes to params when underlying operator mix zero. The meaning of each control and units are identical in both adapters and CLI. Distinct bypass parameter flags in VST3 and CLAP per verified SDK. Reset does not change patch. UI can restore defaults or preset atomically.

## 8. State and presets (MUT-07, MUT-11)

Strict UTF-8 JSON serialized patch, max 64 KiB before parse:
```json
{
  "kind": "mutation-state",
  "version": 1,
  "params": {
    "warp_mode": 0, "warp_mix": 0.0, "warp_shape": 0.0, "pivot_hz": 1000.0,
    "replication": 0.0, "interval_st": 12.0, "diffusion": 0.0, "radius_bins": 4.0,
    "erosion": 0.0, "density": 0.5, "phase": 0.0, "evolution_hz": 0.2,
    "seed": 2026, "feedback": 0.0, "drift_bins": 0.0, "transient_protect": 0.35,
    "mix": 1.0, "wet_gain_db": 0.0, "bypass": 0
  }
}
```
All keys required; reject unknown/duplicate keys, wrong types, nonintegral stepped values, out-of-range/nonfinite, truncated/oversized, wrong kind/version and trailing garbage. Whole-document atomic validation; don't change current patch on failure. Presets separate kind `mutation-preset`, version 1, name ≤128 bytes, optional description ≤512 bytes, same validated patch params/schema; no binaries or scripts/files. Store float round-trip values; state bytes portable between formats/OS. Patch includes chosen Seed but no transient spectral history, clock, FFT size (fixed), meter, GUI size, external file or dry delay. Save/load recalls parameters; not continuous exact mid-tail resume. File access and atomic save on non-RT, preserve old file on error. No automatic writes during process/host project save.

Factory library ≥16 genuinely distinct curated patches, all measured and auditioned. Suggested names and intended outcomes (hypotheses):
- Reference (neutral, test fixture).
- Broken Harmonics (Bend), Frequency Drift (Translate), Mirror World (Mirror).
- Shattered Glass (Replication+Bend), Octave Swarm (Replication+Diffusion).
- Spectral Fog (Diffusion), Distant Particles (Diffusion+Phase).
- Hollow Signal (Erosion), Dissolving Voices (Erosion+Phase).
- Phase Fracture (Phase), Metallic Whisper (Translate+Phase).
- Recursive Decay (Feedback/drift), Inward Spiral (Mirror+Feedback), Entropic Trail (Erosion+Feedback).
- Alien Orchestra (stack), Percussive Ruin (strong mutation with attack protection).
Reference is not one of 16 distinct creative patches; use ≥16 nonneutral presets plus reference. No randomized padding or inaudible defaults. Include mild/musical through severe/experimental patches and low/high frequency cases. Avoid excessive wet gain, protection activation, or defaults that remove all energy in relevant input; if a deliberately dark preset is low-pass/infrasonic, label clearly and test A-weighted/audible bands. Validate via generated stimuli (sines/off-bin/harmonic stacks/chords, impulses/transients, chirps, filtered noise, synthetic percussion, original dry test melody), and optional owner-supplied recordings (voice/guitar/flute) with permission. No copyrighted assets required. Render dry, latency-aligned wet and optional mix with production engine; preserve recorded input gain, don't normalize WAV silently. Manifest metadata: input source/fixture, preset/seed, rate, event timeline, latency/tail, RMS, band/A-weighted RMS, peak/protection/faults, render/hash and exact revision. Mark audibly assessed only after actual listening; if dev machine has no sound device, measurements are not taste. Ask owner for listening review; revise under explicit agreement.

## 9. Editor and UX (MUT-08)

Native shared egui editor embedded via baseview/egui-baseview (sibling's proven approach with Attractor's toolkit fixes reviewed). Dark design, restrained high-contrast spectral palette. Initial ~1100x700 logical px, usable minimum ~780x520 with scroll/reflow, resizable, 100–200% DPI. Big visualization and immediately accessible effect chain. No decorative copy, no fake UI or animation. Controls must be actual host parameter gestures, not an independent UI-only state. No new framework, hardware GPU dependency beyond reference editor's graphics stack. Generic host params usable with graphics unavailable.

Suggested layout:
- Header: Mutation, preset browser/load/save, previous/next, reset defaults, bypass, mix/wet gain and truthful latency readout (samples/ms).
- Main view: synchronized input and wet-output spectrograms (shared horizontal time, log frequency 30 Hz–Nyquist, same explicit scale e.g. −90…0 dBFS calibrated), freeze visual history only if offered; no audio freeze. Overlay current transfer mapping curve on spectrum/graph tab and optionally current erosion mask: computed from exact core snapshot/map, labels actual mapping and dropped regions, no invented spectral response. Visualize before and after spectral frames from production core; distinguish wet spectral frame before WOLA/gain/limiter vs actual post-processing sample output meters. History at most 256 columns × 128 bins; nonblocking.
- Operator section: fixed order Warp (mode/shape/pivot/amount), Replication (amount/interval), Diffusion (amount/radius), Erosion (amount/density), Phase, Evolution/Seed, Feedback (drift/amount), Protect. Group related controls; numeric input, keyboard/wheel interaction, reset on deliberate gesture; no inactive knobs with unexplained behavior. Provide tooltip for parameter latency/smoothing and wet-gain-only.
- Readouts: linked input/wet/actual mixed peaks, protection events, feedback tail/activity, transient protection, invalid/fault flags. No simulated levels.

At each hop publish pooled telemetry snapshot with frame index/sample clock, original magnitudes, actual Z magnitudes, current parameters and optional effective mask (fixed ≤128 bins for plotting; aggregate max or power with documented bins and scaling). No audio-thread rendering, unbounded queue, FFT for GUI separate in RT. Use fixed bounded storage, drop telemetry if full, track gaps; UI displays gap rather than drawing continuous fake frames. Spectrum magnitude dB scaling calibrated on test tone; note FFT window/analysis effects. If no input, show actual silence, not invented waveform. GUI refresh ≤60Hz. Scope optional only if real samples are provided. Changing editor visibility or opening many instances must not change audio.

Test via egui_kittest real pointer/keyboard/text gestures, control values/automation/state & preset workflow, inactive states, resize min/default high DPI, actual telemetry update and gap, no input behavior, native X11/Win32 child attach/detach/hide/show/reparent/teardown and concurrent gesture host callbacks on allowed thread. Verify clipped parent window on Windows (Attractor paint flood regression) and X11 close during drag (Attractor off-thread host gesture regression); watchdog bounded event pump. Capture and inspect actual screenshots at min/default sizes. Graphics failure leaves functional generic parameter UI, no false GUI capability.

## 10. Plugin adapters and ecosystem integration (MUT-09/10/14)

**Common:** actual effect, audio input/output (mono layout and stereo layout select before activation), no note ports, f32 processing, reject unsupported arrangements and f64 negotiation unless explicitly added to contract. Test in-place and out-of-place audio, silence flags accurately account for wet tail, state caching and latency. Both report N=2048 sample latency and conservative finite tail. Actual sleep when both delay and OLA/feedback idle and input silent if API permits; awake with input/events. Bypass remains aligned and active. Exact lifecycle/threads, panic containment across FFI, validated counts and pointers where legally safe. Stable version/identity metadata.

- CLAP use real clap_entry/factory, audio-ports/config (mono/stereo), params (gesture/flush/rescan), state, latency, tail, GUI and timer when supported, correct process status/sleep behavior. Don't advertise unsupported extensions. Use actual host callback thread contract. No audio-thread locks, synchronous I/O or allocations.
- VST3 real GetPluginFactory, unique processor/controller FUIDs, setupProcessing/setBusArrangements/setActive/setProcessing, normalized param queues and sample offsets, coherent component/controller state handoff, proper COM ownership/refs, IPlugView platform lifecycle, latency/tail, silence flags and bypass flag. Handle zero-samples flush and state ordering when active; no skipped audio when main performs state operations. Use tested same-owner infrastructure only after actual review.
- Actual binary tests via dynamic load and real exported factory, instantiate/configure/apply timed params/play impulse/complex input/compare referenced core/flush/load/save/restart/destroy. Compare bit-identical outputs when canonical inputs and plain parameter conversions exactly match; if format conversion differs, explicit numeric tolerance and separate parameter tests (do not excuse drift as "experimental effect"). Include two simultaneous isolated instances and allocation guard in actual process callbacks. Validate package versions and metadata; load from unpacked distribution, not test replacement.
- Confirm current CLAP/VST3 specs and use installed external validators (clap-validator and Steinberg validator, pluginval optional) with exact version/commands. No unauthorized downloading/executing binaries; if unavailable, mark open gate. Use validator to inform compliance, not replace ABI tests.

Reference rawDAWg journey: isolated settings/catalog/data/plugin folders, copied projects on current unmodified host build, record SHA and host limitations. Scan both formats and verify effect classification/not quarantined, insert after a native synth or independent instrument, open real editor, play signal, measure input/wet and audible-independent output, adjust via GUI and host controls, save/reopen, state recall, bypass latency/PDC impulse or phase null against aligned unprocessed path where supported. Compare rawDAWg offline/export behavior rather than assume; historical third-party export limitations documented by siblings may persist. Do not change rawDAWg. Optionally test Mandelbrot and Attractor into Mutation and Event Horizon after it, if available, without dependency. Use Windows disposable account or isolated profile and Ubuntu X11/XWayland. Independent format-capable host if authorized. Log exact steps and real screenshots, pass/fail and limitations; screenshots/meters don't equal listening. Host bug gets minimal reproduction, never workaround specific to rawDAWg.

## 11. Acceptance matrix and independent evidence

Production path tests, independent small-N direct DFT/WOLA oracle and independent closed-form/simple scatter simulation. Do not compare code against itself. For acceptance gates retain tested commit, OS/CPU, sample/event rates, commands, return codes, artifacts and PASS/FAIL/NOT RUN/BLOCKED. Thresholds below are engineering decisions, not preexisting measurements. If a limit is unattainable, provide reproducible data and proposed amendment. Keep tests deterministic, avoid demanding subjective perfection for experimental processing.

| Gate | Required acceptance |
|---|---|
| MUT-01 STFT | Independent DFT and WOLA fixtures; exact window overlap sum, impulse latency N incl startup/drain, neutral max error ≤2e−6 below ceiling for stereo/mono and all named rates, RMS/null, DC/Nyquist, zeros, chirp/noise, in-place, ring wrap, arbitrary blocks. Prove production neutral transform not bypass. |
| MUT-02 Remap and phase | Analytic mapping, peak matching/fallback/ties, phase unwrap and seeded first phase, bin-center and off-bin sine center frequencies: Translate/Replication/Mirror within max(1 Hz,.2 bin) after steady state for isolated well-in-band fixture frequencies; Bend same tolerance against defined map for isolated peaks, no wrapped aliases outside Nyquist, broad noise, mono equivalence/stereo identity, mode transition under rapid toggles. Quantify spectral sidebands/phasiness and clipping, no promise perfect tone quality. |
| MUT-03 Operators + feedback | Replication expected 3 components; diffusion increases isolated-tone neighboring-band energy; erosion mask bounds/evolution/seed repeat; phase rotation unit magnitude/neutral; drift and recurrence closed-form, norm proof/property tests per operator and stack, long max-G feedback with automation, 512-hop quiet clear and conservative exact tail, no spontaneous output. Independent reference on tiny spectra; endpoints real. |
| MUT-04 Gain/transients | Neutral wet and dry/mix null below ceiling, delay-aligned bypass incl ramp/rapid toggles, no correlated +3 dB boost, wet peak ≤.99, above-full-scale and NaN sanitization with safe dry bound, impulse/attack correlation improved at Protect vs no Protect on selected measured fixtures (record metrics and steady state), gain and protection counters actual. |
| MUT-05 Timeline | Canonical event ordering, sample-param smoothing, hop snapshots, zero flush, boundary offset per ABI, rapid automation/mode/seed changes, randomized partitions of identical stream bit-identical same build/target/fs (1,7,64,127,256,511,512,1024, arbitrary), longer-than-prepared blocks, malformed/excess events transactionally rejected. |
| MUT-06 RT | Counting allocator verifies zero allocations AND frees on core/real CLAP/VST3 process/reset/flush with dense automation and worst spectral stack/feedback/telemetry, no locks/blocking, fixed work/memory, concurrency apply/load/query. Dedicated timing targets §13; shared runs informational. |
| MUT-07 State | Golden identity/schema; invalid/duplicate/unknown/oversize/trailing fields/types rejected atomically; active load & reset ordering incl stale updates and save/query pending values; portable patch/preset, multi-instance isolation, identical replay from reset. |
| MUT-08 Editor | Real interaction tests, transfer/mask accurate, input/output actual frame telemetry and correct gaps/meter, GUI-open vs closed identical audio, native lifecycle/parent clipping/held gesture and host main-thread regression, screenshot min/default DPI no clipping, generic UI without graphics. |
| MUT-09 CLAP | Dynamically load actual entry/factory, effect/audio layouts, latency/tail/sleep, params/bypass, state, process lifecycle, GUI/test host, core parity, allocation guard, validator. |
| MUT-10 VST3 | Dynamically load actual factory, component/controller, layouts/f32, queues/flush/state incl live loads, silence/tail/PDC, COM ownership, GUI, parity/allocator, validator. |
| MUT-11 Presets/listening set | ≥16 distinct creative presets plus reference, all validated; representative inputs dry/wet/mixed and metadata; no unexpected faults, measured audibility/peaks; manual listening checklist separate owner review. |
| MUT-12 Resilience | 30-min worst-stack mono/stereo core soak and each actual ABI process soak, random automation/state/finites, extreme legal input, subnormal, adversarial bins/frame events, GUI telemetry pressure, no memory growth/faults except deliberate injections, exact tail and deterministic replay, repeated creation/destruction. |
| MUT-13 Build/release | Native Ubuntu 22.04 and Windows MSVC green fmt/clippy/all tests/embedded GUI/release build/pkg/ABI smoke, exact payload/checksum, license/pins, release negative tests and dry run no publication. |
| MUT-14 Host | Isolated unmodified rawDAWg journey both formats and representative OS, correct effect/PDC/load/save/editor/insert routing; independent host/validator evidence; incomplete environment honest gate status. |
| MUT-15 Musical review | Owner audition: recognizable transformations per operator, interesting stack, useful subtle/strong presets, aligned mix, no systematic clicks/deafening gain or undesired dead presets; explicit sign-off before public release. |

Require mutation testing against named actual defects: wrong FFT normalization, wrong WOLA window/latency/startup, incorrect phase wrap or dropping a branch, wrap out-of-band frequency, diffusion weights>1, mask leak at neutral, remove feedback bound/tail, ignore transient protection, bypass delay mismatch, move event to block boundary, skip invalid state validation/RT guard/ABI smoke. A surviving mutant is analyzed as equivalent/unreachable or test gap; don't set cosmetic arbitrary mutation % target. Do not create thousands of low-value tests of fixtures unrelated to production. Independent oracle on small N acceptable even though product uses fixed N; also verify production size/reference. Numerical tests use realistic floating tolerance. Test inventory script proves mandatory targets ran, no fake green when display/validator missing; record actual failure paths and reproduce.

## 12. CLI, CI and distribution (MUT-13)

Mirroring Event Horizon/Attractor:
```sh
cargo fmt --all -- --check
cargo clippy --workspace --all-targets --locked -- -D warnings
MUT_REQUIRE_DISPLAY=1 xvfb-run -a cargo test --workspace --locked --no-fail-fast
cargo build --workspace --release --locked
cargo xtask render --preset "Shattered Glass" --input chord --seconds 12 --out artifacts/glass.wav
cargo xtask render --preset "Inward Spiral" --input-file guitar.wav --seconds 12 --out artifacts/spiral.wav
cargo xtask listen --out artifacts/listening --manifest docs/verification/listening-manifest.md
cargo xtask bench --seconds 10 --out docs/verification/bench.md
cargo xtask soak --minutes 30
cargo xtask package
cargo xtask abi-smoke --package dist/mutation-0.1.0-linux-x86_64 --expect-version 0.1.0
cargo xtask install --from dist/mutation-0.1.0-linux-x86_64
```
Render through production engine, standard PCM/IEEE float mono/stereo WAV input via vetted hound or equivalent, explicitly negotiate sample rate or refuse mismatch (no hidden resampling), bounded duration/size, append tail option and explicit latency alignment option, no silent normalization, no audio device. Synthetic test stimuli reproducible and original. Benchmark core and actual packaged adapters. Soak separate cases and actual adapter processes (possibly separate command options); assert counters and tail. Package includes conventional platform-specific CLAP and VST3 bundle structure, LICENSE, THIRD-PARTY-NOTICES.md, INSTALL.txt, SHA256SUMS; refuse malformed or extra payload, unpack and verify hashes and actual ABI smoke. Installation explicit to per-user dirs (`~/.clap`, `~/.vst3`; Windows per-user Common CLAP/VST3), no admin, custom isolated folders, refuse overwrite unless --force, verify package first. Unsigned clearly labeled until owner signing decision; no runtime downloads.

CI Linux+Windows native together, not later port. Pin Actions commits, Rust/deps, preserve Cargo.lock, check licenses/sources using cargo deny and regenerate notices via cargo about or verified equivalent. UTF-8 explicit in all Python script files/pipes (Attractor regression), set PYTHONUTF8 for workflow output, test locale. CI on PR/main/manual, native Xvfb on Linux with MUT_REQUIRE_DISPLAY; actual Windows GUI embedding tests; use clipped-window and one-core race regressions without runaway loops. Fmt/clippy/test inventory/release build/package/checksums/unpacked ABI smoke/release negative tests/license audit. Informational benchmark artifacts on shared runners, not proof of RT deadline. Record exact versions and pass evidence.

Release workflow mirror Mandelbrot/Attractor: manually authorized dispatch bump/dry-run or owner-pushed semver tag, resolve exact release commit and require newest complete green CI for same SHA; local disposable version stamp, verify locked external dependency graph unchanged, both platform archives built and smoke-tested after extraction; publish only when all authorized gates pass, least privilege, read-default, only publish job write, concurrency guard, no remote commits. Dry run builds/verifies but creates no tag/release. Negative tests missing/failed CI, wrong version, extra/missing payload, checksum corruption, dependency graph change, encoding; document Release dry-run result, no automatic publication by agent.

## 13. Performance and failure budget (MUT-06/12)

At 48 kHz, 256 frames deadline 5.333 ms. Primary dedicated disclosed x64 target: worst legal full stereo stack with frequent automation, all transforms active including feedback, telemetry on, true adapters; p99 ≤1.6 ms, p99.9 ≤2.7 ms, zero missed 5.333 ms deadlines over 10 min. Because FFT work arrives in hop bursts, separately measure blocks with/without a completed hop and report max as well as p50/p95/p99/p99.9. Record CPU, compiler, target, OS, power/load/GUI, sample rate, block length, active operators, events count, allocation counter. Profile 48k/64, 96k/128, 192k/256 and 1/16-frame partitions and unusually dense events as separate stress scenarios; very small buffer deadlines may be limited by hop burst and are not guaranteed by the primary budget; disclose limits and test actual host. Shared CI performance informational, never certify dedicated deadline. No silent FFT size/latency/phase quality or operator reduction to meet budget. If performance fails, profile and propose explicit change (e.g. measured scheduling optimization, or narrower v1) instead of dropping tests. Preallocate fixed banks/plans/rings at prepare, record memory footprint and worst per-hop work. Bound allocation size independently of runtime block to prevent abusive oversized requests.

## 14. Implementation slices

1. MUT-00 orient, inspect sibling source, verify identity/license/SDK/toolchain, write AGENTS/CLAUDE/ADRs, Cargo layout and CI skeleton, PROGRESS and gate table. No remote writes.
2. MUT-01 streaming WOLA + independent oracle and exact latency/null; aligned dry/bypass early, offline render. Do not begin operator work until trusted reconstruction.
3. MUT-02 phase tracking, Warp/Replication, peak tests, one-tone/complex renders, prototype and verify chosen mapping math; maintain route identity and strict bounds.
4. MUT-03 diffusion, erosion/phase, recurrence/tail, property tests. MUT-04 transient/gain, listen to individual and stacked operators.
5. MUT-05/06 sample/hop events, RT/allocator/communication, timing profile; MUT-07 strict state and presets, CLI.
6. MUT-09/10 shared core real CLAP and VST3 adapters/ABI and package smoke, both platforms tested in same CI strategy.
7. MUT-08 shared editor and native embedding, true telemetry, regressions and screenshots. MUT-11 full factory audition/render set.
8. MUT-12/13 stress, mutation, package, native CI, release dry-run, documentation. MUT-14 real reference host journey.
9. MUT-15 owner listening, fix findings, repeat relevant gates; final artifact review.

For every slice, establish scope, invariants, failure model, accepted limitations and verification. Tests first when reasonable; run production engine/real ABI, update user guide, ADR and PROGRESS. Do not stop at a plan; continue independently through unblocked slices. Record context handoff with last exact commands/results, blockers, next concrete action. Do not edit TDD to retroactively accommodate poor implementation; propose explicit owner-approved amendments. Do not endlessly rewrite correct code for scenarios beyond admitted contract.

## 15. Done, risks and owner decisions

Deliver fully working effect with actual local installable CLAP/VST3 artifacts for both OSes and shared editor, versioned portable patches, curated sounds, meaningful independent verification, CI, packaging, instructions and evidence. Distinguish build-ready from release-ready; every open mandatory gate means not release-ready. Owner musical review before release. Do not imply human listening occurred if it didn't.

Proposed decisions: name/repo/identity/license; fixed FFT N=2048 and H=512 with 2048-frame latency; mono+stereo; six composable operators/fixed order and Warp submodes; no sidechain, arbitrary frequency quantization, freeze or variable quality in v1; contract numerical/CPU targets; preset names. Fixed analysis window trades frequency resolution for transient precision and monitoring latency. Phase-vocoder peak matching, interpolation, feedback audibility and FFT-burst CPU cost are the main technical risks. The operator definitions are design proposals, not validated implementation. A spectacular spectrogram cannot substitute for a compelling audible result. Prove reconstruction, real DSP and output first; polish UI and widen scope only after output is worth using.

### Preliminary design sanity check (not acceptance evidence)

An independent NumPy experiment used N=2048, H=512, periodic square-root Hann, the centered normalized spectrum and inverse reconstruction as written, startup zero padding and overlap placement s+N. With 7,213 deterministic random samples in [-.5,.5], neutral max reconstruction error was 2.78e−16 and the four-window squared-sum maximum deviation from 2 was 8.88e−16; pre-delay/tail roundoff was approximately 1.15e−16. The scalar maximum-gain residual .96^512 was 8.37e−10. This is a mathematical concept check, NOT a test of the Rust streaming implementation, FFT library, transforms, RT behavior or plugin ABI. Test MUT-01 onwards on production code.
