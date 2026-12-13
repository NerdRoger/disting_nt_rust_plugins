# Tom Lab

Tom Lab is a mono tom synthesizer for the disting NT. Each trigger plays a mix
of up to six layers. The factory patch combines Wavefold at 95% and Modal Drum
at 74%. With one layer, the factory patch starts with Wavefold. Additional
layer slots start Off.

## Getting started

1. Add Tom Lab with **Max Layers** set to 2 and **Output Buffers** set to 6.
2. Patch a trigger to **Input 1** and listen to **Output 1**. The **Trigger** and
   **Output** controls also select internal buses. **Replace** writes to the
   selected bus and **Add** mixes into it.
3. Use the layer pages to set **Model**, **Level**, **Solo**, and **Mute**.
4. To make a set of matching toms, duplicate an instance and use **Tune** to
   transpose the entire patch from −12 to +12 semitones.

A rising edge at 1 V starts a hit. The input rearms at 0.3 V or below.

## Models and randomization

| Model | Sound |
| --- | --- |
| Two-Head Tom | A struck batter head coupled to a separately tuned bottom head. |
| Pitch Sweep | A falling sine pitch with a filtered click. |
| Resonator | A bipolar strike excites a resonant head with pitch drift. |
| Two-Operator FM | A phase-modulated attack over a swept carrier. |
| Hard Sync | A sync transient that settles into a pitched tail. |
| Wavefold | A folded attack that fades into a rounded tone. |
| Bit Logic | Two clocked ramps combined with a selectable logic operation. |
| Spectral Pulse | A narrow pitched body and a wider, dispersed snap. |
| Modal Drum | Five drumhead modes with a filtered stick transient. |
| Noise Sweep | A sweeping band-pass filter with adjustable Q and grain. |
| Delay Drum | A filtered strike recirculating through a tuned delay. |
| Ring Mod | A pitched difference tone with an adjustable metallic clang. |

**Randomize** rolls the current layer's model settings and keeps its level.
**Randomize Layers** uses the prototype's Feeling Lucky rules. It rolls up to
six distinct models, limited by Max Layers, and sorts them by descending level.
Noise Sweep, Ring Mod, and Delay Drum use levels from 10% to 30%. The roll clears
Solo and Mute and turns unused slots Off. Both actions ask for confirmation.

## Render and playback

**Low Pass** ranges from 40 Hz to 20 kHz and defaults to Off. **Master Gain**
starts at −4.1 dB. Body and Bottom Head Decay range up to 1,000 ms, with a separate
850 ms ceiling for Spectral Pulse. The final mix including the filter tail is
at most one second. Full-length mixes taper from 500 ms to silence.

Edits render in the background. New triggers continue using the previous mix
until its replacement is ready, and sounding hits keep their original tails.
The waveform display shows the most recent finished mix and a five-second
buffer meter. **Max Layers** is 1–6 and **Output Buffers** is 2–10. Both affect
preallocated DRAM use. Save the NT preset to keep the patch.

## Build and install

Run `make plugins/tomlab.o` in the repository devcontainer. Copy the built
object to `/programs/plug-ins/` on the NT's SD card and rescan plugins.
See the [repository guide](../../README.md#getting-started) for firmware requirements.
