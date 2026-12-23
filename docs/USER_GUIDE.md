# Mutation — user guide

Mutation is an audio effect. It changes sound that passes through it; with no input it is silent.

> Nobody has listened to this version on a sound device yet (the development machine has none).
> What the presets are *meant* to do is described below; the measured levels and spectra are in
> [verification/listening-manifest.md](verification/listening-manifest.md). Treat descriptions of
> sound as intentions until the listening review is done.

## Installing and routing

Install `Mutation.clap` or the `Mutation.vst3` bundle from a package (see the README, or
`INSTALL.txt` inside the package), then rescan plugins in your host. Mutation appears as an
**effect** with one input and one output, mono or stereo.

- Insert it on an audio or instrument track, after the instrument. It works on anything; pitched
  material shows the frequency operators best, drums show Erosion, Feedback and Protect.
- It has no reverb or delay of its own. Put one after it if you want space; put Mutation after a
  synth such as Attractor or Mandelbrot to give it a new timbre.
- **Latency is 2048 samples** (46.4 ms at 44.1 kHz, 42.7 ms at 48 kHz, 21.3 ms at 96 kHz). Hosts
  compensate for it on playback. It does not change with any setting, including Bypass. Playing
  through Mutation live, you will hear the delay.
- **Mono and stereo.** Both channels get the same pattern and the same transient detector, so a
  centred source stays centred.

## How it works, in one paragraph

The input is cut into overlapping 2048-sample frames. Each frame is turned into a spectrum, the
operators below change that spectrum in a fixed order, and the frame is turned back into sound and
overlapped with its neighbours. With every operator at zero the result is the input again, exactly
aligned with the dry signal. Because a frame is 2048 samples long, anything the operators do is
spread over about 43 ms (at 48 kHz): attacks soften unless Protect restores them.

## The controls

Operators are applied in this order. An operator at 0 does nothing at all.

### Warp

| Control | Range | What it does |
|---|---|---|
| **Warp Mode** | Bend, Translate, Mirror | Which frequency map is used. Changing it fades the warped part out, switches, and fades it back in (about 40 ms). |
| **Warp** | 0 to 100 % | How much of the sound takes the warped path. The rest stays unwarped. |
| **Shape** | −1 to +1 | *Bend:* frequency ratios relative to Pivot are raised to the power 2^(2·Shape): positive values spread partials apart, negative values squeeze them together; at 0 nothing moves. *Translate:* every frequency is shifted by 2000 Hz × Shape. *Mirror:* not used. |
| **Pivot** | 80 Hz to 8 kHz | *Bend:* the frequency that stays where it is. *Mirror:* the frequency the spectrum is reflected around (f becomes 2·Pivot − f). *Translate:* not used. |

Anything mapped below 0 Hz or above half the sample rate disappears; it never folds back as an
alias. Translate and Mirror turn a harmonic sound inharmonic (its overtones stop being multiples of
one pitch): that is the point. Mirror can throw bass into the midrange, where the ear is more
sensitive: lower Wet Gain.

### Replication

| Control | Range | What it does |
|---|---|---|
| **Replication** | 0 to 80 % | This share of the sound is replaced by two copies, one transposed up and one down. |
| **Interval** | 1 to 24 semitones | How far the copies are from the original. 12 is an octave, 7 a fifth. |

The copies are spectral, not time-stretched: they keep the original's timing and envelope. A copy
that would land above half the sample rate is dropped, and the rest is not made louder to
compensate.

### Diffusion

| Control | Range | What it does |
|---|---|---|
| **Diffusion** | 0 to 100 % | How much of each partial is smeared onto its neighbours. |
| **Radius** | 1 to 12 bins | How far the smear reaches to each side. A bin is the sample rate divided by 2048: 23.4 Hz at 48 kHz, so 12 bins is about ±280 Hz there and ±560 Hz at 96 kHz. The editor shows both. |

Sharp tones turn into narrow bands of noise-like breath around their pitch.

### Erosion and Phase Mutation

| Control | Range | What it does |
|---|---|---|
| **Erosion** | 0 to 100 % | Depth of the holes a moving pattern cuts into the spectrum. At 100 % they are fully silent. |
| **Density** | 5 to 95 % | How much of the pattern lets sound through. Low values leave a few open bands, high values a few holes. Not an exact percentage of frequencies. |
| **Phase Mutation** | 0 to 100 % | Depth of a second moving pattern that rotates phases by up to half a turn. Levels do not change; the time structure inside each frame does, so the sound blurs and attacks soften. |
| **Evolution** | 0.02 to 4 Hz | How fast both patterns move. 0.2 Hz is one cycle in five seconds. |
| **Seed** | 0 to 65535 | Which pattern. The same seed always gives the same pattern, so a render is repeatable. A change glides over about 30 ms. |

The pattern clock starts when the plugin is activated or reset and does not follow the host's
transport.

### Feedback

| Control | Range | What it does |
|---|---|---|
| **Feedback** | 0 to 96 % | How much of the previous spectral frame is fed into the next one. |
| **Drift** | −8 to +8 bins per frame | How far the fed-back spectrum moves each frame. 1 bin per frame is about 2200 Hz per second at 48 kHz. |

Feedback is *normalized*: the new input is turned down by the same amount the feedback is turned
up, so the loop cannot grow, however you automate it. The price is that high Feedback makes the
direct sound quieter; the factory presets make that up with Wet Gain, and Mix or Protect bring the
attack back. Two things worth knowing:

- **Whole-number drifts (…, −1, 0, 1, 2, …) keep trails longest.** A fractional drift averages
  neighbouring frequencies on every pass, which makes noisy material fade faster.
- **The tail is finite.** After 512 frames of complete silence at the input (about 5.5 seconds at 48 kHz)
  whatever is left, by then far below audibility, is cleared.

### Protect

| Control | Range | What it does |
|---|---|---|
| **Protect** | 0 to 100 % | How much of the *unprocessed* spectrum is blended back in when an attack is detected. |

The detector looks at the input, reacts within one frame and lets go over about 45 ms. At 100 % a
drum hit comes through almost as it went in and the mutation follows it; at 0 % everything is
mutated. Steady sounds are not affected at any setting. Protect restores the whole moment of the
attack, not only the click itself, and it cannot find a soft attack hidden under a loud sustained
sound.

### Output

| Control | Range | What it does |
|---|---|---|
| **Mix** | 0 to 100 % | Blend between the dry signal (delayed to match) and the wet signal. At 0 % the output is the input, bit for bit, 2048 samples late. |
| **Wet Gain** | −36 to +12 dB | Level of the wet signal only. The dry signal is never changed. |
| **Bypass** | off, on | Crossfades to the delayed dry signal in 5 ms. The latency stays, and the effect keeps running inside, so switching back is seamless. |

The wet signal passes a gentle ceiling just below full scale (it starts at 0.85 and never exceeds
0.99); the **ceiling** readout shows when it is working. The dry signal is not limited. Nothing is
normalized or compressed.

## What moves when: automation

Every control can be automated. Mix, Wet Gain and Bypass respond on the exact sample. The spectral
controls (everything else) are smoothed and then read once per analysis frame, every 512 samples
(10.7 ms at 48 kHz), and each frame is itself 2048 samples long: fast automation of a spectral
control is heard as a quick glide, not as a sample-exact step. Warp Mode and Seed change on the next
frame, with the fades described above.

## Presets

The preset browser in the header loads factory presets and your own. Loading a preset replaces the
whole patch at once. *Defaults* returns to the neutral patch. Your own presets are saved as
`.mutationpreset` files (small text files) in `~/.local/share/mutation/presets` on Linux or
`%APPDATA%\Mutation\Presets` on Windows; a file is never overwritten without asking, and a damaged
file is refused without changing the current sound.

| Preset | Operators | Intended result |
|---|---|---|
| Reference | none | The input, delayed. A starting point. |
| Broken Harmonics | Bend | Harmonics stretched away from 440 Hz: bell-like, inharmonic. Mild. |
| Frequency Drift | Translate | Every partial 150 Hz higher: a detuned, ring-modulator-like tone without the lower sideband. |
| Mirror World | Mirror | The spectrum reflected around 1.6 kHz: lows become highs, melodies invert. |
| Shattered Glass | Bend + Replication + light Diffusion | Bent partials with copies a fifth above and below: brittle clusters. |
| Octave Swarm | Replication + Diffusion + Feedback | Octave copies, smeared and gently recirculated. |
| Spectral Fog | Diffusion (+ a little Phase) | Partials blurred into bands of breath. Mild, 85 % wet. |
| Distant Particles | Diffusion + Phase + Erosion | The source dissolved into shimmering fragments. |
| Hollow Signal | Erosion | Slow holes sweeping through the spectrum. |
| Dissolving Voices | Erosion + Phase + Feedback | Sustained sounds breaking up and smearing. Made with voice in mind. |
| Phase Fracture | Phase | Timbre kept, attacks softened, image blurred. No protection. |
| Metallic Whisper | Translate + Phase + Erosion | A quiet metallic halo around the source, 80 % wet. |
| Recursive Decay | Feedback, drifting down | Every sound leaves a trail that sinks. |
| Inward Spiral | Mirror + Feedback, drifting up | Reflections that climb away. Made with guitar in mind. |
| Entropic Trail | Erosion + Feedback | Holes moving through a decaying cloud. |
| Alien Orchestra | all six | Compressed ratios, distant copies, smear, holes, phase motion, a sinking trail. Made with harmonic synths in mind. |
| Percussive Ruin | all six, Protect at 100 % | Severe mutation with the attacks kept. Made with drums in mind. |

## The editor

- **Two spectrograms**, input above and output below, on the same time and frequency axes
  (30 Hz to half the sample rate, logarithmic) and the same colour scale in dBFS. The lower one
  shows the *wet spectral frame*, after the operators and before it is turned back into sound,
  the wet gain and the ceiling; the level meters show the actual output. Both are drawn from data
  the audio engine produced. If the display cannot keep up, the missing frames are shown as a gap,
  not filled in; if the host is not processing audio, the display says so and stops.
- **Transfer view**: where each input frequency goes under the current Warp and Replication
  settings, computed from the same formula the audio uses, with the regions that fall out of
  range marked as dropped; and the current Erosion pattern.
- **Controls** in the order above. Drag, use the mouse wheel or the arrow keys, type a value, and
  double-click to reset. A typed value means what the control shows: for a control shown in
  percent, `30` and `30 %` are both 30 %; a frequency may be typed as `440`, `440 Hz`, `1.6k` or
  `1.6 kHz`; anything with a unit the control does not have is refused, not guessed. A control that currently has no effect is dimmed and says why (for
  example Shape in Mirror mode, or Radius while Diffusion is at 0); it still keeps its value.
- **Readouts**: input, wet and output peaks; the ceiling's activity; how much Protect is blending;
  feedback activity and remaining tail; counters for invalid input samples (NaN or far out of
  range, which are silenced) and internal faults (should stay 0).

If the editor cannot open (no OpenGL, remote session), the plugin still works: use your host's
generic parameter view.

## Troubleshooting

| What you notice | Why | What to do |
|---|---|---|
| Everything sounds late | 2048 samples of latency | Normal. Your host compensates on playback; monitor the dry signal elsewhere when recording. |
| Attacks are soft or smeared | The operators act on 43 ms frames | Raise Protect, or lower Mix. |
| The wet sound is much quieter | Erosion removes content; high Feedback turns the direct sound down; Warp can push content out of range | Raise Wet Gain. |
| The wet sound is much louder than expected | Mirror or Translate moved bass into the midrange | Lower Wet Gain. |
| Trails die quickly with Drift | Fractional drift on noisy material | Use a whole-number Drift. |
| The sound differs between projects at 44.1 and 96 kHz | Radius and Drift are in bins, and a bin's width depends on the sample rate | Adjust them; the editor shows hertz. |
| A reloaded project does not continue a tail | Saved state holds the settings, not the audio in flight | Play the passage again. |
| The ceiling readout is active | The wet signal is very loud | Lower Wet Gain. |
