# Clap Lab

Clap Lab is a mono clap synthesizer for the disting NT. Stack filtered noise
bursts, clocked noise, and delayed reflections to build a single hit.

## Getting started

1. Add Clap Lab with **Max Layers** set to 3 and **Output Buffers** set to 6.
2. Patch a trigger or gate to **Input 1** and listen to **Output 1**. The
   **Trigger** and **Output** controls can also select internal buses.
3. Start on **1-808 Clap**. Try **Burst Spacing** to spread the attack and
   **Burst Balance** to shift emphasis from the early bursts to the later ones.
4. Use **Level**, **Solo**, and **Mute** to balance the stack. Confirm a
   different **Model** to load that model’s settings or select **Off** to disable
   a layer.

A rising edge at 1 V starts a hit. A held gate plays one hit and rearms when the
signal falls to 0.3 V or below.

## Models and controls

| Model | Sound |
| --- | --- |
| **808 Clap** | One filtered noise source feeds up to six short bursts and a longer tail. Use **Burst Count**, **Noise Frequency**, and **Noise Focus** to shape the hit. |
| **909 Clap** | One-bit clocked noise feeds four sharp bursts and a delayed tail with its own filter. **Noise Clock** runs from 4 to 48 kHz. |
| **Reflection** | A delayed burst of filtered noise with a smooth attack. Adjust **Delay** and **Brightness** to place it behind the clap. |

**Randomize** varies the selected layer’s settings around its model defaults
and preserves its model and level. **Randomize Layers** replaces the stack with
up to four clap layers and up to two reflections, subject to the available
slots. It clears Solo and Mute and sets unused layers to Off. Randomized
reflections start after the main clap bursts and use a lower center frequency
than the dominant clap. Both actions ask for confirmation on the NT.

**Master Gain** and **Master Drive** default to 0 dB. **Output Mode** defaults
to **Replace**, which writes the clap to the selected bus. **Add** sums the clap
into the bus.

## Specifications and waveform

**Max Layers** is 1–6 and defaults to 3. The first three layers start as
**808 Clap** at 93%, **909 Clap** at 54%, and **Reflection** at 53%, in that
order, up to the specified layer count. Layers 4–6 start **Off**. Use
**Respecify** to change the number of available layers. **Output Buffers** is
2–10 and defaults to 6. Increasing either
specification uses more DRAM.

The waveform screen shows the rendered mix and its peak level across one second.
Edits render in the background. New triggers use the last completed mix until
the replacement is ready, and sounding hits can finish their tails. The
five-second buffer meter shows the peak slots used and how often an edit waited
for a free slot. Save the NT preset to keep your sound.

## Installation

Copy `claplab.o` to `/programs/plug-ins/` on the NT’s SD card and rescan
plugins. Use firmware that supports plugin API 15 for background rendering.
Build with `make plugins/claplab.o` from the repository root in the project’s
devcontainer. See the [repository build guide](../../README.md#getting-started).
