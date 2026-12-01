# Hat Lab

Hat Lab is a mono hi-hat synthesizer for the disting NT. Closed and open
hits share a layer stack and have independent decay controls. The initial patch
mixes two FM Metal layers at 41% and 32%. With three or more layers, it also
adds an unmuted Violet Noise layer at 28%.

## Getting started

1. Add Hat Lab with **Max Layers** set to 2 and **Output Buffers** set to 6.
2. Patch closed triggers to **Input 1**, open triggers to **Input 2**, and listen
   to **Output 1**. Change **Closed Trigger**, **Open Trigger**, or **Output** on
   the main page to select different inputs, outputs, or internal buses.
3. Adjust **Closed Decay** and **Open Decay** on the main page. Use **Level**,
   **Solo**, and **Mute** to balance the layers. Confirm a new **Model** to load
   its initial settings or choose **Off** to disable the layer.

Each input fires once on a rising edge at 1 V and rearms at 0.3 V or below. A
closed hit fades all sounding open hits over 6 ms. If both inputs rise on the
same sample, the closed hit takes priority.

## Controls

| Control | Function |
| --- | --- |
| **Output Mode** | **Replace** writes the hi-hat signal to the destination and is the default. **Add** mixes it into the destination. |
| **Closed Decay** | 12–220 ms, default 115 ms. |
| **Open Decay** | 60–500 ms, default 500 ms. |
| **Master Drive**, **Master Gain** | Drive adds saturation to the mix and defaults to 0 dB. Gain adjusts the output level and defaults to +2.9 dB. |
| **Randomize Layers** | After confirmation, creates a new stack with a metallic layer and a noise layer. It clears Solo and Mute and turns unused layers Off. |
| **Randomize** | After confirmation, varies the layer’s model settings while keeping the model and level. |
| **Tail Length** | Scales that layer’s decay for both articulations from 35–130%. Each rendered hit tapers to silence within 1 second. |

| Model | Sound |
| --- | --- |
| **Metal Osc.** | Six drifting pulses for a dry drum-machine sizzle. |
| **Modal Cymbal** | A short strike followed by dense modes that ring out. |
| **FM Metal** | Bright FM sidebands with a decaying modulation depth. |
| **Feedback Cmb** | A noise strike through five feedback delays for a splashy tail. |
| **White, Pink, Brown, Blue, Violet Noise** | Five noise spectra using the same Brightness, Filter Q, and Tail Length controls. |

## Specifications and waveform display

**Max Layers** is 2–8. Layers 4–8 start Off. **Output Buffers** is 2–10
per articulation and defaults to 6. Increasing either specification uses more
DRAM. At 48 kHz the waveform and synthesis buffers use about 2.32 MB at the
default settings and 5.20 MB at the maximum settings.

Each layer caches a closed and an open waveform. Edits render in the
background. The selected articulation keeps its last completed mix until a
replacement is ready, and sounding hits keep their buffer versions.

The scope starts on Closed and follows the last hit played. It shows the
latest completed waveform for that articulation, using a 500 ms axis for
Closed and a 1,000 ms axis for Open. The buffer meter tracks both articulations
over the last five seconds. **Used** is the highest number of mix slots occupied
at once, and **Waits** counts occasions when a render had to wait for a slot.

## Installation

Copy `hatlab.o` to `/programs/plug-ins/` on the NT’s SD card and rescan
plugins. Use firmware that supports plugin API 15 for background rendering.
Build with `make plugins/hatlab.o` from the repository root in the project’s
devcontainer. See the [repository build guide](../../README.md#getting-started).
