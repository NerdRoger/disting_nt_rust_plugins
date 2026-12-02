use distingnt_api::api::cpu_cycle_count;

use crate::{
    layer_slot,
    mix::{db_gain, mix_pair, mix_single, mix_tile, MasterDrive, MixInput},
    voice::{natural_frames, Voice},
    Job, Layer, LayerPatch, Scope, WaveBuffers, MAX_LAYERS, MIX_TILE_FRAMES,
};

const SYNTHESIS_FRAMES: usize = 256;
const SCOPE_COLUMNS: usize = 8;
const SLICE_CYCLES: u32 = 1_800_000;
const SLICE_UNITS: usize = 32;

pub(super) fn max_frames(rate: u32) -> usize {
    // The longest voice is the 808's 600 ms tail, extended by 50%, plus the fade.
    (rate as usize * 905).div_ceil(1000)
}

#[derive(Clone, Copy)]
pub(super) struct CachedLayer(Option<LayerPatch>);

impl CachedLayer {
    pub(super) const EMPTY: Self = Self(None);
}

pub(super) enum RenderStatus {
    Pending,
    Complete(usize),
}

#[derive(Clone, Copy)]
enum Stage {
    Synthesis,
    Mix,
    Drive,
    Scope,
}

#[derive(Clone, Copy)]
pub(super) struct RenderPlan {
    stage: Stage,
    position: usize,
    layer: usize,
    voice: Option<Voice>,
    inputs: [Option<MixInput>; MAX_LAYERS],
    length: usize,
    gain: f32,
    boost: Option<f32>,
    peak: f32,
    display_peak: f32,
}

impl RenderPlan {
    pub(super) fn new(job: &Job) -> Self {
        let solo = Layer::solo_active(&job.layers);
        let mut inputs = [None; MAX_LAYERS];
        let mut length = 0;
        for (index, (layer, input)) in job.layers.iter().zip(&mut inputs).enumerate() {
            if layer.audible(solo) {
                let end = natural_frames(&layer.patch, job.rate);
                *input = Some(MixInput {
                    slot: layer_slot(usize::from(job.output_buffers), index),
                    end,
                    level: layer.level,
                });
                length = length.max(end);
            }
        }
        Self {
            stage: if length == 0 {
                Stage::Scope
            } else {
                Stage::Synthesis
            },
            position: 0,
            layer: 0,
            voice: None,
            inputs,
            length,
            gain: db_gain(job.gain),
            boost: (job.drive > 0.0).then(|| db_gain(job.drive)),
            peak: 0.0,
            display_peak: 0.0,
        }
    }

    fn enter(&mut self, stage: Stage) {
        self.position = 0;
        self.stage = stage;
    }

    pub(super) fn advance(
        &mut self,
        job: &Job,
        cached: &mut [CachedLayer; MAX_LAYERS],
        buffers: &WaveBuffers,
        samples: &mut [f32],
        tile: &mut [f32],
        scope: &mut Scope,
        start: u32,
    ) -> Option<RenderStatus> {
        for _ in 0..SLICE_UNITS {
            match self.stage {
                Stage::Synthesis => self.synthesize(job, cached, buffers)?,
                Stage::Mix => {
                    self.mix(buffers, samples, tile)?;
                    if self.position == self.length {
                        self.enter(if self.boost.is_some() {
                            Stage::Drive
                        } else {
                            Stage::Scope
                        });
                    }
                }
                Stage::Drive => {
                    let end = (self.position + MIX_TILE_FRAMES).min(self.length);
                    MasterDrive::new(self.boost?, self.peak, self.gain)
                        .apply(samples.get_mut(self.position..end)?);
                    self.position = end;
                    if end == self.length {
                        self.peak = 1.0;
                        self.enter(Stage::Scope);
                    }
                }
                Stage::Scope => {
                    let end = (self.position + SCOPE_COLUMNS).min(Scope::COLUMNS);
                    let trim = self.peak.max(1.0).recip();
                    let peak = scope.capture_columns(
                        samples.get_mut(..self.length)?,
                        job.rate,
                        self.position..end,
                        |sample, _| *sample *= trim,
                    );
                    self.display_peak = self.display_peak.max(peak);
                    self.position = end;
                    if end == Scope::COLUMNS {
                        scope.finish_capture(self.display_peak);
                        return Some(RenderStatus::Complete(self.length));
                    }
                }
            }
            if cpu_cycle_count().wrapping_sub(start) >= SLICE_CYCLES {
                break;
            }
        }
        Some(RenderStatus::Pending)
    }

    fn synthesize(
        &mut self,
        job: &Job,
        cached: &mut [CachedLayer; MAX_LAYERS],
        buffers: &WaveBuffers,
    ) -> Option<()> {
        while let Some(input) = self.inputs.get(self.layer) {
            let patch = &job.layers.get(self.layer)?.patch;
            let key = &mut cached.get_mut(self.layer)?.0;
            if let Some(input) = input.filter(|_| key.as_ref() != Some(patch)) {
                if self.voice.is_none() {
                    *key = None;
                    self.voice = Voice::new(patch, self.layer, job.rate, input.end);
                }
                let voice = self.voice.as_mut()?;
                let end = (voice.position + SYNTHESIS_FRAMES).min(input.end);
                buffers.with(input.slot, |wave| {
                    voice.render(wave.get_mut(voice.position..end)?);
                    Some(())
                })??;
                if end == input.end {
                    *key = Some(*patch);
                    self.voice = None;
                    self.layer += 1;
                }
                return Some(());
            }
            self.layer += 1;
        }
        self.enter(Stage::Mix);
        Some(())
    }

    fn mix(&mut self, buffers: &WaveBuffers, samples: &mut [f32], tile: &mut [f32]) -> Option<()> {
        let start = self.position;
        let end = (start + MIX_TILE_FRAMES).min(self.length);
        let dest = samples.get_mut(start..end)?;
        let mut inputs = self.inputs.iter().flatten();
        let first = *inputs.next()?;
        match (inputs.next(), inputs.next()) {
            (Some(_), Some(_)) => mix_tile(buffers, dest, tile, start, &self.inputs)?,
            (Some(&second), None) => mix_pair(buffers, dest, start, first, second)?,
            (None, _) => {
                buffers.with(first.slot, |wave| {
                    mix_single(dest, wave.get(start..end)?, 0, first.level)
                })??;
            }
        }
        let gain = if self.boost.is_some() { 1.0 } else { self.gain };
        for sample in dest {
            *sample *= gain;
            self.peak = self.peak.max(sample.abs());
        }
        self.position = end;
        Some(())
    }
}
