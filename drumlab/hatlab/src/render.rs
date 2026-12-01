use distingnt_api::api::{cpu_cycle_count, plugin::RegionInitializer};

use crate::{
    mix::{db_gain, mix_single, MasterDrive},
    scope::Scope,
    voice::Voice,
    Articulation, Layer, LayerPatch, WaveBuffers, MAX_LAYERS,
};

const SLICE_CYCLES: u32 = 1_800_000;
const SYNTH_CHUNK: usize = 64;
const MIX_CHUNK: usize = 512;
const SCOPE_COLUMNS: usize = 8;

#[derive(Clone, Copy)]
pub(crate) struct Job {
    pub(crate) layers: [Layer; MAX_LAYERS],
    pub(crate) art: Articulation,
    pub(crate) rate: u32,
    pub(crate) decay: i16,
    pub(crate) gain: f32,
    pub(crate) drive: f32,
    pub(crate) output_buffers: usize,
    pub(crate) layer_count: usize,
}

impl Job {
    pub(crate) const EMPTY: Self = Self {
        layers: [Layer::OFF; MAX_LAYERS],
        art: Articulation::Closed,
        rate: 0,
        decay: 0,
        gain: 0.0,
        drive: 0.0,
        output_buffers: 0,
        layer_count: 0,
    };

    fn initialize(destination: &mut RegionInitializer<'_, Self>) {
        distingnt_api::initialize_region!(
            destination,
            Job {
                art: Articulation::Closed,
                rate: 0,
                decay: 0,
                gain: 0.0,
                drive: 0.0,
                output_buffers: 0,
                layer_count: 0,
            },
            arrays {
                layers: |_| Layer::OFF
            }
        );
    }
}

#[derive(Clone, Copy)]
struct CachedLayer {
    patch: LayerPatch,
    decay: i16,
    length: usize,
}

impl CachedLayer {
    const EMPTY: Self = Self {
        patch: LayerPatch::OFF,
        decay: 0,
        length: 0,
    };
}

#[derive(Clone, Copy)]
enum Stage {
    Layers,
    Mix,
    Scope,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Status {
    Pending,
    Complete(usize),
    Failed,
}

#[derive(Clone, Copy)]
pub(crate) struct RenderWork {
    job: Job,
    cached: [[CachedLayer; 2]; MAX_LAYERS],
    voice: Option<Voice>,
    stage: Stage,
    position: usize,
    layer: usize,
    length: usize,
    peak: f32,
    scope_peak: f32,
    solo_active: bool,
    pub(crate) scope: Scope,
    pub(crate) status: Status,
}

impl RenderWork {
    pub(crate) fn initialize(destination: &mut RegionInitializer<'_, Self>) {
        distingnt_api::initialize_region!(
            destination,
            RenderWork {
                voice: None,
                stage: Stage::Layers,
                position: 0,
                layer: 0,
                length: 0,
                peak: 0.0,
                scope_peak: 0.0,
                solo_active: false,
                status: Status::Pending,
            },
            arrays {
                cached: |_| [CachedLayer::EMPTY; 2]
            },
            regions {
                job: Job::initialize,
                scope: Scope::initialize,
            }
        );
    }

    pub(crate) fn start(&mut self, job: &Job) {
        self.job = *job;
        self.solo_active =
            Layer::solo_active(job.layers.get(..job.layer_count).unwrap_or_default());
        self.voice = None;
        self.stage = Stage::Layers;
        self.position = 0;
        self.layer = 0;
        self.length = 0;
        self.peak = 0.0;
        self.scope_peak = 0.0;
        self.status = Status::Pending;
    }

    pub(crate) fn advance(&mut self, slot: usize, buffers: &WaveBuffers) {
        let start = cpu_cycle_count();
        let status = loop {
            let step = match self.stage {
                Stage::Layers => self.render_layer(buffers),
                Stage::Mix => self.mix_chunk(slot, buffers),
                Stage::Scope => self.capture_scope(slot, buffers),
            };
            match step {
                Some(Status::Pending) if cpu_cycle_count().wrapping_sub(start) < SLICE_CYCLES => {}
                result => break result.unwrap_or(Status::Failed),
            }
        };
        self.status = status;
    }

    fn render_layer(&mut self, buffers: &WaveBuffers) -> Option<Status> {
        if self.layer == self.job.layer_count {
            self.stage = Stage::Mix;
            return Some(Status::Pending);
        }
        let job = &self.job;
        let layer = job.layers.get(self.layer)?;
        let cached = &mut self.cached.get_mut(self.layer)?[job.art as usize];
        if !layer.audible(self.solo_active) {
            self.layer += 1;
            return Some(Status::Pending);
        }
        if cached.patch == layer.patch && cached.decay == job.decay {
            self.length = self.length.max(cached.length);
            self.layer += 1;
            return Some(Status::Pending);
        }
        let scratch_slot = 2 * job.output_buffers + job.layer_count;
        let cache_slot = 2 * job.output_buffers + self.layer;
        let offset = job.art.cache_offset(job.rate);
        buffers.with(scratch_slot, |scratch| {
            if self.voice.is_none() {
                *cached = CachedLayer::EMPTY;
                self.voice = Some(Voice::new(
                    layer.patch,
                    job.art,
                    job.decay,
                    job.rate,
                    self.layer,
                    scratch,
                )?);
                // Leave initialization and the first render chunk in separate budget checks.
                return Some(Status::Pending);
            }
            let voice = self.voice.as_mut()?;
            if !voice.prepared() {
                return Some(Status::Pending);
            }
            let end = (self.position + SYNTH_CHUNK).min(voice.len);
            buffers.with(cache_slot, |samples| {
                let dest = samples.get_mut(offset + self.position..offset + end)?;
                voice.render(dest, self.position, scratch);
                Some(())
            })??;
            self.position = end;
            if end == voice.len {
                *cached = CachedLayer {
                    patch: layer.patch,
                    decay: job.decay,
                    length: end,
                };
                self.length = self.length.max(end);
                self.position = 0;
                self.layer += 1;
                self.voice = None;
            }
            Some(Status::Pending)
        })?
    }

    fn mix_chunk(&mut self, slot: usize, buffers: &WaveBuffers) -> Option<Status> {
        if self.position == self.length {
            self.stage = Stage::Scope;
            self.position = 0;
            return Some(Status::Pending);
        }
        let start = self.position;
        let end = (start + MIX_CHUNK).min(self.length);
        let offset = self.job.art.cache_offset(self.job.rate);
        buffers.with(slot, |samples| {
            let dest = samples.get_mut(start..end)?;
            let mut written = 0;
            for (index, (layer, cached)) in self
                .job
                .layers
                .iter()
                .zip(&self.cached)
                .take(self.job.layer_count)
                .enumerate()
            {
                if !layer.audible(self.solo_active) {
                    continue;
                }
                let length = cached[self.job.art as usize].length;
                let count = length.min(end).saturating_sub(start);
                if count == 0 {
                    continue;
                }
                buffers.with(2 * self.job.output_buffers + index, |cache| {
                    mix_single(
                        dest.get_mut(..count)?,
                        cache.get(offset + start..offset + start + count)?,
                        written,
                        layer.level,
                    )
                })??;
                written = written.max(count);
            }
            dest.get_mut(written..)?.fill(0.0);
            for sample in dest {
                self.peak = self.peak.max(sample.abs());
            }
            self.position = end;
            Some(Status::Pending)
        })?
    }

    fn capture_scope(&mut self, slot: usize, buffers: &WaveBuffers) -> Option<Status> {
        let master = MasterDrive::new(db_gain(self.job.drive), self.peak, db_gain(self.job.gain));
        let end = (self.position + SCOPE_COLUMNS).min(Scope::COLUMNS);
        buffers.with(slot, |samples| {
            let samples = samples.get_mut(..self.length)?;
            let peak = self.scope.capture_columns(
                samples,
                self.job.art.frames(self.job.rate) as u32,
                self.position..end,
                |sample, _| {
                    master.apply(core::slice::from_mut(sample));
                },
            );
            self.scope_peak = self.scope_peak.max(peak);
            self.position = end;
            if end == Scope::COLUMNS {
                self.scope.finish_capture(self.scope_peak);
                Some(Status::Complete(self.length))
            } else {
                Some(Status::Pending)
            }
        })?
    }
}
