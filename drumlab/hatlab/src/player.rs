use crate::profile::PlaybackTrace;
use crate::{
    playback::{gate_edge, OUTPUT_VOLTS, REARM_VOLTS},
    Articulation, WaveBuffers,
};
use distingnt_api::api::plugin::RegionInitializer;

const VOICES: usize = 8;

#[derive(Clone, Copy)]
struct Wave {
    slot: usize,
    len: usize,
}

#[derive(Clone, Copy)]
struct Hit {
    wave: Wave,
    frame: usize,
    fade: Option<Fade>,
    output_scale: f32,
}

#[derive(Clone, Copy)]
struct Fade {
    remaining: usize,
    step: f32,
}

impl Fade {
    fn new(frames: usize) -> Self {
        Self {
            remaining: frames,
            step: 1.0 / frames as f32,
        }
    }
}

impl Hit {
    const EMPTY: Self = Self::new(Wave { slot: 0, len: 0 }, 1.0);

    const fn new(wave: Wave, gain: f32) -> Self {
        Self {
            wave,
            frame: 0,
            fade: None,
            output_scale: OUTPUT_VOLTS * gain,
        }
    }

    fn active(&self) -> bool {
        self.frame < self.wave.len
    }

    fn advance(&mut self, count: usize) {
        self.frame = (self.frame + count).min(self.wave.len);
        if let Some(fade) = &mut self.fade {
            fade.remaining = fade.remaining.saturating_sub(count);
            if fade.remaining == 0 {
                self.frame = self.wave.len;
            }
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Player {
    current: [Option<Wave>; 2],
    voices: [Hit; VOICES],
    stolen: Hit,
    gate_high: [bool; 2],
    displayed: Articulation,
    choke_frames: usize,
    steal_frames: usize,
}

impl Player {
    pub(crate) fn initialize(destination: &mut RegionInitializer<'_, Self>, rate: u32) {
        distingnt_api::initialize_region!(
            destination,
            Player {
                current: [None; 2],
                stolen: Hit::EMPTY,
                gate_high: [false; 2],
                displayed: Articulation::Closed,
                choke_frames: (rate as usize * 6 / 1000).max(1),
                steal_frames: (rate as usize / 500).max(1),
            },
            arrays {
                voices: |_| Hit::EMPTY
            }
        );
    }

    pub(crate) fn publish(&mut self, art: Articulation, slot: usize, len: usize) {
        self.current[art as usize] = Some(Wave { slot, len });
    }

    pub(crate) fn displayed(&self) -> Articulation {
        self.displayed
    }

    pub(crate) fn occupied(&self, pending: Option<usize>) -> u32 {
        let mut occupied = pending.map_or(0, |slot| 1 << slot);
        for wave in self.current.iter().flatten() {
            occupied |= 1 << wave.slot;
        }
        for hit in self.voices.iter().chain([&self.stolen]) {
            if hit.active() {
                occupied |= 1 << hit.wave.slot;
            }
        }
        occupied
    }

    pub(crate) fn trigger(
        &mut self,
        art: Articulation,
        open_start: usize,
        gain: f32,
        trace: &mut PlaybackTrace,
    ) {
        let Some(wave) = self.current[art as usize] else {
            trace.rejected(true);
            return;
        };
        if art == Articulation::Closed {
            for hit in self.voices.iter_mut().chain([&mut self.stolen]) {
                if hit.active() && hit.wave.slot >= open_start && hit.fade.is_none() {
                    hit.fade = Some(Fade::new(self.choke_frames));
                }
            }
        }
        if wave.len != 0 && gain > 0.0 {
            if let Some(voice) = self.voices.iter_mut().find(|voice| !voice.active()) {
                *voice = Hit::new(wave, gain);
            } else if !self.stolen.active() {
                if let Some(oldest) = self.voices.iter_mut().max_by_key(|voice| voice.frame) {
                    let stolen = core::mem::replace(oldest, Hit::new(wave, gain));
                    // Set the fade before storing the hit to avoid an ARM memmove call.
                    self.stolen = Hit {
                        fade: Some(stolen.fade.unwrap_or_else(|| Fade::new(self.steal_frames))),
                        ..stolen
                    };
                }
            } else {
                trace.rejected(false);
                return;
            }
        }
        trace.accepted(art, wave.len == 0 || gain == 0.0);
        self.displayed = art;
    }

    pub(crate) fn play(
        &mut self,
        buffers: &WaveBuffers,
        buses: &mut [f32],
        frames: usize,
        inputs: [Option<usize>; 2],
        trigger_gain: f32,
        output: Option<usize>,
        replace: bool,
        open_start: usize,
        trace: &mut PlaybackTrace,
    ) {
        let inputs = inputs.map(|bus| bus.map(|bus| bus * frames));
        let output = output.map(|bus| bus * frames);
        let mut start = 0;
        for frame in 0..frames {
            let mut edges = [false; 2];
            for ((_art, input), (edge, high)) in inputs
                .into_iter()
                .enumerate()
                .zip(edges.iter_mut().zip(&mut self.gate_high))
            {
                let voltage = input
                    .and_then(|base| buses.get(base + frame))
                    .copied()
                    .unwrap_or(0.0);
                #[cfg(feature = "profiling")]
                if _art == 0 {
                    trace.observe_closed_voltage(frame, voltage, *high);
                }
                *edge = gate_edge(voltage, high, REARM_VOLTS);
            }
            let art = match edges {
                [true, _] => Articulation::Closed,
                [false, true] => Articulation::Open,
                _ => continue,
            };
            trace.edges(edges, frame);
            // Read both trigger inputs before touching the corresponding output frame.
            self.mix(buffers, buses, output, start..frame, replace, trace);
            self.trigger(art, open_start, trigger_gain, trace);
            start = frame;
        }
        self.mix(buffers, buses, output, start..frames, replace, trace);
    }

    fn mix(
        &mut self,
        buffers: &WaveBuffers,
        buses: &mut [f32],
        output: Option<usize>,
        frames: core::ops::Range<usize>,
        replace: bool,
        trace: &mut PlaybackTrace,
    ) {
        let length = frames.len();
        if length == 0 {
            return;
        }
        let samples = output.and_then(|bus| buses.get_mut(bus + frames.start..bus + frames.end));
        if let Some(samples) = samples {
            if replace {
                samples.fill(0.0);
            }
            for hit in self.voices.iter_mut().chain([&mut self.stolen]) {
                if hit.active() {
                    let count = (hit.wave.len - hit.frame).min(length);
                    let read = buffers.with(hit.wave.slot, |wave| {
                        if let Some(fade) = hit.fade {
                            let count = count.min(fade.remaining);
                            let Some(wave) = wave.get(hit.frame..hit.frame + count) else {
                                return false;
                            };
                            let scale = fade.step * hit.output_scale;
                            for (index, (out, &sample)) in samples.iter_mut().zip(wave).enumerate()
                            {
                                *out += sample * (fade.remaining - index) as f32 * scale;
                            }
                        } else {
                            let Some(wave) = wave.get(hit.frame..hit.frame + count) else {
                                return false;
                            };
                            for (out, &sample) in samples.iter_mut().zip(wave) {
                                *out += sample * hit.output_scale;
                            }
                        }
                        true
                    });
                    trace.observe_read(read == Some(true));
                    hit.advance(length);
                }
            }
        } else {
            for hit in self.voices.iter_mut().chain([&mut self.stolen]) {
                hit.advance(length);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stealing_the_oldest_voice_preserves_its_choke_or_starts_a_fade() {
        for fade in [None, Some(Fade::new(144))] {
            let open = Wave { slot: 2, len: 500 };
            let mut player = Player {
                current: [None, Some(open)],
                voices: [Hit::new(open, 0.5); VOICES],
                stolen: Hit::EMPTY,
                gate_high: [false; 2],
                displayed: Articulation::Open,
                choke_frames: 288,
                steal_frames: 96,
            };
            player.voices[0].frame = 100;
            player.voices[0].fade = fade;

            player.trigger(Articulation::Open, 2, 1.0, &mut PlaybackTrace::default());

            assert_eq!(player.voices[0].frame, 0);
            assert!(player.voices[0].fade.is_none());
            assert_eq!(player.stolen.frame, 100);
            assert_eq!(player.voices[0].output_scale, OUTPUT_VOLTS);
            assert_eq!(player.stolen.output_scale, OUTPUT_VOLTS * 0.5);
            let expected = fade.unwrap_or_else(|| Fade::new(96));
            let stolen_fade = player.stolen.fade.unwrap();
            assert_eq!(stolen_fade.remaining, expected.remaining);
            assert_eq!(stolen_fade.step, expected.step);
        }
    }
}
