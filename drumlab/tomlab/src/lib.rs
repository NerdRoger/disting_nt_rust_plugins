//! Layered tom synthesis with background-rendered hits.
#![no_std]
#![cfg_attr(not(test), forbid(unsafe_code))]

#[path = "../../layered-drums/layer.rs"]
mod layer;
#[path = "../../layered-drums/layer_page.rs"]
mod layer_page;
#[path = "../../layered-drums/lowpass.rs"]
mod lowpass;
#[allow(dead_code)]
#[path = "../../layered-drums/mix.rs"]
mod mix;
mod models;
#[path = "../../layered-drums/playback.rs"]
mod playback;
#[path = "../../layered-drums/preset.rs"]
mod preset;
#[path = "../../layered-drums/random.rs"]
mod random;
mod render;
#[path = "../../layered-drums/scope.rs"]
mod scope;
#[path = "../../layered-drums/spectral.rs"]
mod spectral;
#[path = "../../layered-drums/trigger_controls.rs"]
mod trigger_controls;
mod voice;
#[allow(dead_code)]
#[path = "../../layered-drums/wave_math.rs"]
mod wave_math;

use distingnt_api::api::cpu_cycle_count;
use models::{Model, CONTROLS, MODEL_NAMES};

use core::ffi::{c_char, CStr};
use distingnt_api::{
    api::{
        audio::bus_index,
        background::DramBuffers,
        drawing::Canvas,
        json::{JsonReader, JsonWriter},
        metadata::{Definition, Name},
        parameters::{Audio, ReadOnly, Ui},
        plugin::{
            Configuration, Context, Metadata, ParameterPreset, Plugin, RegionInitializer,
            SharedResources, Specification,
        },
        state_memory::Sram,
    },
    *,
};
use layer_page::{
    add_layer_controls, definition, page_name_storage, page_names, write_model_name,
    write_randomize_label, write_text, PageNameBytes, LAYER_FIRST_CONTROL, LAYER_LEVEL, LAYER_MUTE,
    LAYER_RANDOMIZE, LAYER_SOLO,
};
use playback::Player;
use preset::ParameterSetup;
use random::random_value;
use scope::Scope;

const MIN_LAYERS: usize = 1;
const MAX_LAYERS: usize = 6;
const OUTPUT_BUFFERS_SPECIFICATION: Specification =
    playback::output_buffers_specification(2, 10, 6);
const DEFAULT_OUTPUT_BUFFERS: usize = OUTPUT_BUFFERS_SPECIFICATION.default as usize;
const MAX_OUTPUT_BUFFERS: usize = OUTPUT_BUFFERS_SPECIFICATION.max as usize;
const TRIGGER: usize = 0;
const OUTPUT: usize = 1;
const OUTPUT_MODE: usize = 2;
const TUNE: usize = 3;
const CUTOFF: usize = 4;
const MASTER_DRIVE: usize = 5;
const GAIN: usize = 6;
const RANDOMIZE_LAYERS: usize = 7;
const LEGACY_GLOBALS: usize = 8;
const TRIGGER_CONTROLS: trigger_controls::TriggerControls =
    trigger_controls::TriggerControls::new(LEGACY_GLOBALS, false);
const GLOBALS: usize = TRIGGER_CONTROLS.end();
const CUTOFF_OFF: i16 = 101;
const LAYER_FIELDS: usize = LAYER_FIRST_CONTROL + CONTROLS;
const LAYER_PREFIXES: [&[u8]; MAX_LAYERS] = [b"L1: ", b"L2: ", b"L3: ", b"L4: ", b"L5: ", b"L6: "];
static LAYER_PAGE_NAME_STORAGE: [[PageNameBytes; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_name_storage(&MODEL_NAMES);
static LAYER_PAGE_NAMES: [[Name; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_names(&LAYER_PAGE_NAME_STORAGE);

// The browser factory patch in raw parameter order, with the Wavefold decay capped.
const INITIAL_LAYERS: [(Model, i16, &[i16]); 2] = [
    (
        Model::Wavefold,
        95,
        &[1479, 1000, 4, 12, 1, 59, -40, 14, 34],
    ),
    (Model::ModalDrum, 74, &[1523, 263, 2, 32, 65, 36, 100, 26]),
];

const UNUSED: Definition = definition(c"Unused", 0, 0, 0, UNIT_NONE, SCALING_NONE);

type LayerPatch = layer::LayerPatch<Model, CONTROLS>;
type Layer = layer::Layer<Model, CONTROLS>;

#[derive(Clone, Copy)]
struct Job {
    layers: [Layer; MAX_LAYERS],
    rate: u32,
    gain: f32,
    drive: f32,
    cutoff: i16,
    tuning: f32,
    output_buffers: u8,
    layer_count: u8,
}
impl Job {
    fn initialize(destination: &mut RegionInitializer<'_, Self>) {
        distingnt_api::initialize_region!(
            destination,
            Job {
                rate: 0,
                gain: 0.0,
                drive: 0.0,
                cutoff: 0,
                tuning: 1.0,
                output_buffers: DEFAULT_OUTPUT_BUFFERS as u8,
                layer_count: 0,
            },
            arrays {
                layers: |_| Layer::OFF
            }
        );
    }
}

#[derive(Clone, Copy)]
enum Randomize {
    All,
    Layer(usize),
}

impl Randomize {
    fn action(self) -> usize {
        match self {
            Self::All => RANDOMIZE_LAYERS,
            Self::Layer(layer) => model_index(layer) + LAYER_RANDOMIZE,
        }
    }

    fn includes(self, layer: usize) -> bool {
        match self {
            Self::All => true,
            Self::Layer(target) => layer == target,
        }
    }
}

#[derive(Clone, Copy)]
struct RolledLayer {
    model: Model,
    level: i16,
    values: [i16; CONTROLS],
}

impl RolledLayer {
    const OFF: Self = Self {
        model: Model::Off,
        level: 100,
        values: [0; CONTROLS],
    };
}

#[derive(Clone, Copy)]
struct RenderWork {
    job: Job,
    plan: Option<render::RenderPlan>,
    pending: bool,
    randomize: Option<Randomize>,
    seed: u32,
    rolled: [RolledLayer; MAX_LAYERS],
    // The worker alone uses these keys and the per-layer DRAM slots.
    cached_layers: [render::CachedLayer; MAX_LAYERS],
    length: Option<usize>,
    scope: Scope,
}

impl RenderWork {
    #[inline(never)]
    fn prepare_plan(&mut self) {
        if let Some(request) = self.randomize {
            self.roll_patch(request);
        }
        // Plan construction can use its own frame before entering the renderer.
        self.plan = Some(render::RenderPlan::new(&self.job));
    }

    fn roll_patch(&mut self, request: Randomize) {
        let layers = usize::from(self.job.layer_count);
        if matches!(request, Randomize::All) {
            let (stack, _) = roll_stack(&mut self.seed, layers);
            for ((patch, rolled), (model, level)) in self
                .job
                .layers
                .iter_mut()
                .zip(&mut self.rolled)
                .zip(stack)
                .take(layers)
            {
                *patch = Layer::OFF;
                patch.patch.model = model;
                patch.level = f32::from(level) / 100.0;
                rolled.level = level;
            }
        }
        for (index, (layer, rolled)) in self
            .job
            .layers
            .iter_mut()
            .zip(&mut self.rolled)
            .take(layers)
            .enumerate()
        {
            if !request.includes(index) {
                continue;
            }
            let model = layer.patch.model;
            rolled.model = model;
            models::roll_controls(model, self.job.tuning, &mut self.seed, &mut rolled.values);
            for ((sample, &value), control) in layer
                .patch
                .controls
                .iter_mut()
                .zip(&rolled.values)
                .zip(model.controls())
            {
                *sample = control.decode(value);
            }
            layer.patch.controls[0] *= self.job.tuning;
        }
    }

    #[inline(never)]
    fn advance_render(&mut self, slot: u32, buffers: &WaveBuffers, start: u32) {
        let tile_slot = layer_slot(
            usize::from(self.job.output_buffers),
            usize::from(self.job.layer_count),
        );
        let status = buffers
            .with(slot as usize, |samples| {
                let plan = self.plan.as_mut()?;
                buffers.with(tile_slot, |tile| {
                    plan.advance(
                        &self.job,
                        &mut self.cached_layers,
                        buffers,
                        samples,
                        tile,
                        &mut self.scope,
                        start,
                    )
                })?
            })
            .flatten();
        self.pending = matches!(status, Some(render::RenderStatus::Pending));
        match status {
            Some(render::RenderStatus::Complete(length)) => self.length = Some(length),
            None => {
                self.length = None;
            }
            Some(render::RenderStatus::Pending) => {}
        }
    }
}

#[derive(Clone, Copy)]
struct State {
    layers: usize,
    models: [Model; MAX_LAYERS],
    rate: u32,
    parameter_setup: ParameterSetup,
    dirty: bool,
    randomize: Option<Randomize>,
    rolled: [RolledLayer; MAX_LAYERS],
    output_buffers: u8,
    in_flight: Option<usize>,
    buffer_usage: BufferUsage,
    player: Player,
    scope: Scope,
    // Stage parameter reads without touching the worker's active snapshot.
    job: Job,
}

struct TomLab;
const MIX_TILE_FRAMES: usize = 512;
type BufferUsage = playback::BufferUsage<{ MAX_OUTPUT_BUFFERS + 1 }>;
type WaveBuffers = DramBuffers<f32, { MAX_OUTPUT_BUFFERS + MAX_LAYERS + 1 }>;
type Resources = SharedResources<RenderWork, (), WaveBuffers>;
type Callback<'a, Mode> = Context<'a, State, (), Mode, Sram, Resources>;

fn layer_slot(output_buffers: usize, layer: usize) -> usize {
    output_buffers + layer
}

fn layer_count(specs: &[i32]) -> Option<usize> {
    let count = usize::try_from(*specs.first()?).ok()?;
    (MIN_LAYERS..=MAX_LAYERS).contains(&count).then_some(count)
}

fn output_buffer_count(specs: &[i32]) -> Option<usize> {
    playback::output_buffer_count(&OUTPUT_BUFFERS_SPECIFICATION, *specs.get(1)?)
}

fn model_index(layer: usize) -> usize {
    GLOBALS + LAYER_FIELDS * layer
}

// Flat presets stored the layer blocks immediately after the original common parameters.
fn flat_parameter_index(index: usize, layers: usize) -> Option<usize> {
    const LEGACY_LAYER_FIELDS: usize = 16;
    let Some(offset) = index.checked_sub(LEGACY_GLOBALS) else {
        return Some(index);
    };
    let layer = offset / LEGACY_LAYER_FIELDS;
    (layer < layers).then(|| model_index(layer) + offset % LEGACY_LAYER_FIELDS)
}

fn cutoff_hz(value: i16) -> i16 {
    if value >= CUTOFF_OFF {
        return 0;
    }
    (40.0 * api::math::exp2(f32::from(value.max(0)) * (8.965_784 / 100.0)) + 0.5) as i16
}

fn control_index(layer: usize, slot: usize) -> usize {
    model_index(layer) + LAYER_FIRST_CONTROL + slot
}

fn layer_page_indices(layer: usize) -> [u8; LAYER_FIELDS] {
    core::array::from_fn(|field| (model_index(layer) + field) as u8)
}

fn parameter_layer(parameter: i32, layers: usize) -> Option<(usize, usize)> {
    let offset = usize::try_from(parameter).ok()?.checked_sub(GLOBALS)?;
    let layer = offset / LAYER_FIELDS;
    (layer < layers).then_some((layer, offset % LAYER_FIELDS))
}

#[derive(Clone, Copy)]
enum ModelValues<'a> {
    Defaults,
    Restore,
    Rolled(&'a [i16; CONTROLS]),
}

fn update_model_controls(context: &mut Callback<'_, Audio>, layer: usize, values: ModelValues<'_>) {
    let base = model_index(layer);
    let model = Model::from_value(context.read_parameters().value(base).unwrap_or(0));
    let Some(previous) = context.state_mut().models.get_mut(layer) else {
        return;
    };
    let changed = model != *previous;
    if !changed && matches!(values, ModelValues::Defaults) {
        return;
    }
    *previous = model;
    let redefine = changed || matches!(values, ModelValues::Restore);
    let controls = model.controls();
    for slot in 0..CONTROLS {
        let index = control_index(layer, slot);
        let control = controls.get(slot).copied();
        // Read saved controls before the host can clamp them to the new definition.
        let value = control.map_or(0, |control| match values {
            ModelValues::Restore => context
                .read_parameters()
                .value(index)
                .unwrap_or(control.initial)
                .max(control.range[0])
                .min(control.range[1]),
            ModelValues::Defaults => control.initial,
            ModelValues::Rolled(rolled) => rolled.get(slot).copied().unwrap_or(control.initial),
        });
        if redefine {
            let definition = control
                .and_then(models::Control::definition)
                .unwrap_or(UNUSED);
            context.parameters().replace_definition(index, definition);
        }
        if (control.is_some() || changed) && context.read_parameters().value(index) != Some(value) {
            context.parameters().set(index, value);
        }
    }
    if !redefine {
        return;
    }
    let indices = layer_page_indices(layer);
    let visible = if model == Model::Off {
        1
    } else {
        LAYER_FIRST_CONTROL + controls.len()
    };
    if let (Some(names), Some(indices)) = (LAYER_PAGE_NAMES.get(layer), indices.get(..visible)) {
        context.set_named_page(layer + 1, names[model as usize], indices);
    }
}

fn restore_model_controls(context: &mut Callback<'_, Audio>) {
    // Ignore nested notifications while publishing the restored definitions.
    context.state_mut().parameter_setup = ParameterSetup::Restoring;
    for layer in 0..context.state().layers {
        update_model_controls(context, layer, ModelValues::Restore);
        // A nonzero action restored with a preset is a stale request.
        let action = model_index(layer) + LAYER_RANDOMIZE;
        if context.read_parameters().value(action) == Some(1) {
            context.parameters().set(action, 0);
        }
    }
    if context.read_parameters().value(RANDOMIZE_LAYERS) == Some(1) {
        context.parameters().set(RANDOMIZE_LAYERS, 0);
    }
    TRIGGER_CONTROLS.restore_graying(context);
    let state = context.state_mut();
    state.parameter_setup = ParameterSetup::Ready;
    state.dirty = true;
}

fn pitch_scale(semitones: f32) -> f32 {
    api::math::exp2(semitones / 12.0)
}

fn request_randomize(context: &mut Callback<'_, Audio>, request: Randomize) {
    let action = request.action();
    if context.read_parameters().value(action) != Some(1) {
        return;
    }
    if let Some(active) = context.state().randomize {
        if action != active.action() {
            context.parameters().set(action, 0);
        }
        return;
    }
    context.state_mut().randomize = Some(request);
}

fn roll_stack(seed: &mut u32, layers: usize) -> ([(Model, i16); MAX_LAYERS], usize) {
    let count = random_value(seed, 1, layers as i16) as usize;
    let mut stack = [(Model::Off, 100); MAX_LAYERS];
    let mut selected = 0u16;
    for (index, item) in stack.iter_mut().take(count).enumerate() {
        let remaining = Model::ACTIVE.len() - index;
        let choice = random_value(seed, 0, remaining as i16 - 1) as usize;
        let Some(model) = Model::ACTIVE
            .into_iter()
            .filter(|&model| selected & (1 << model as u8) == 0)
            .nth(choice)
        else {
            break;
        };
        selected |= 1 << model as u8;
        let (min, max) = if model.quiet_layer() {
            (10, 30)
        } else {
            (0, 100)
        };
        *item = (model, random_value(seed, min, max));
    }
    // Stable, descending level order, with Off slots trailing the active stack.
    for index in 1..count {
        let mut position = index;
        while position > 0 {
            let Some([left, right]) = stack.get_mut(position - 1..=position) else {
                break;
            };
            if left.1 >= right.1 {
                break;
            }
            core::mem::swap(left, right);
            position -= 1;
        }
    }
    (stack, count)
}

#[inline(never)]
fn commit_randomize(context: &mut Callback<'_, Audio>, request: Randomize) {
    // Host setters can reenter parameter_changed while we commit this batch.
    context.state_mut().parameter_setup = ParameterSetup::Restoring;
    let layers = context.state().layers;
    for layer in 0..layers {
        if !request.includes(layer) {
            continue;
        }
        let Some(&rolled) = context.state().rolled.get(layer) else {
            break;
        };
        let base = model_index(layer);
        if matches!(request, Randomize::All) {
            for (index, value) in [
                (base, rolled.model as i16),
                (base + LAYER_LEVEL, rolled.level),
                (base + LAYER_SOLO, 0),
                (base + LAYER_MUTE, 0),
            ] {
                if context.read_parameters().value(index) != Some(value) {
                    context.parameters().set(index, value);
                }
            }
        }
        update_model_controls(context, layer, ModelValues::Rolled(&rolled.values));
    }
    context.parameters().set(request.action(), 0);
    let state = context.state_mut();
    state.randomize = None;
    state.parameter_setup = ParameterSetup::Ready;
}

fn handle_parameter_change(context: &mut Callback<'_, Audio>, parameter: i32) {
    if context.state().parameter_setup != ParameterSetup::Ready {
        return;
    }

    if TRIGGER_CONTROLS.parameter_changed(context, parameter) {
        return;
    }
    if parameter == RANDOMIZE_LAYERS as i32 {
        request_randomize(context, Randomize::All);
        return;
    }
    let layers = context.state().layers;
    let layer_field = parameter_layer(parameter, layers);
    if let Some((layer, LAYER_RANDOMIZE)) = layer_field {
        request_randomize(context, Randomize::Layer(layer));
        return;
    }
    if layer_field.is_none()
        && !matches!(
            usize::try_from(parameter),
            Ok(MASTER_DRIVE | GAIN | TUNE | CUTOFF)
        )
    {
        return;
    }
    if let Some((layer, 0)) = layer_field {
        update_model_controls(context, layer, ModelValues::Defaults);
    }
    context.state_mut().dirty = true;
}

enum RenderCompletion {
    Resume,
    Publish(usize, Option<Randomize>),
    RetryRandomize,
    Failed(Option<Randomize>),
}

fn process_render(context: &mut Callback<'_, Audio>) {
    if let Some(slot) = context.state().in_flight {
        let completion = context.with_shared_state(|state, work| {
            if work.pending {
                return RenderCompletion::Resume;
            }
            state.in_flight = None;
            let Some(length) = work.length else {
                return RenderCompletion::Failed(work.randomize);
            };
            if work.randomize.is_some() {
                if state.dirty {
                    // An edit changed the snapshot. Try the action again with current inputs.
                    return RenderCompletion::RetryRandomize;
                }
                state.rolled = work.rolled;
            }
            state.scope = work.scope;
            RenderCompletion::Publish(length, work.randomize)
        });
        match completion {
            Err(_) => return,
            Ok(RenderCompletion::Resume) => {
                // A full firmware queue leaves the render in-flight for the next retry.
                let _ = context.submit_audio_worker(slot as u32);
                return;
            }
            Ok(RenderCompletion::Publish(length, randomize)) => {
                if let Some(request) = randomize {
                    commit_randomize(context, request);
                }
                context.state_mut().player.publish(slot, length);
            }
            Ok(RenderCompletion::RetryRandomize) => {}
            Ok(RenderCompletion::Failed(randomize)) => {
                if let Some(request) = randomize {
                    context.parameters().set(request.action(), 0);
                    context.state_mut().randomize = None;
                }
                context.state_mut().dirty = true;
            }
        }
    }
    let state = context.state();
    if state.parameter_setup != ParameterSetup::Ready || (!state.dirty && state.randomize.is_none())
    {
        return;
    }
    let processing = context.processing();
    let state = processing.state;
    let Some(slot) = state
        .buffer_usage
        .next_render_slot(&state.player, usize::from(state.output_buffers))
    else {
        return;
    };
    let job = &mut state.job;
    job.rate = state.rate;
    job.output_buffers = state.output_buffers;
    job.layer_count = state.layers as u8;
    let parameters = processing.parameters;
    job.gain = parameters.scaled(GAIN).unwrap_or(0.0);
    job.drive = parameters.scaled(MASTER_DRIVE).unwrap_or(0.0);
    job.cutoff = cutoff_hz(parameters.value(CUTOFF).unwrap_or(CUTOFF_OFF));
    job.tuning = pitch_scale(parameters.scaled(TUNE).unwrap_or(0.0));
    for (layer, (snapshot, &model)) in job
        .layers
        .iter_mut()
        .zip(&state.models)
        .enumerate()
        .take(state.layers)
    {
        let base = model_index(layer);
        snapshot.patch.model = model;
        snapshot.level = parameters
            .value(base + LAYER_LEVEL)
            .unwrap_or(0)
            .clamp(0, 100) as f32
            / 100.0;
        snapshot.solo = parameters.value(base + LAYER_SOLO) == Some(1);
        snapshot.mute = parameters.value(base + LAYER_MUTE) == Some(1);
        for (index, decoded) in snapshot.patch.controls.iter_mut().enumerate() {
            let Some(control) = model.controls().get(index) else {
                *decoded = 0.0;
                continue;
            };
            let value = parameters
                .value(control_index(layer, index))
                .unwrap_or(control.initial);
            *decoded = control.decode(value);
        }
        snapshot.patch.controls[0] *= job.tuning;
    }
    if context
        .with_shared_state(|state, work| {
            work.job = state.job;
            work.plan = None;
            work.randomize = state.randomize;
            work.pending = false;
            work.length = None;
        })
        .is_ok()
        && context.submit_audio_worker(slot as u32).is_ok()
    {
        context.state_mut().in_flight = Some(slot);
        context.state_mut().dirty = false;
    }
}

impl Plugin for TomLab {
    type State = State;
    type Region = ();
    type StateMemory = Sram;
    type ExtraRegions = Resources;

    const GUID: u32 = multichar(b'A', b'T', b't', b'l');
    const NAME: &'static CStr = c"Tom Lab";
    const DESCRIPTION: &'static CStr = c"Layered tom synthesizer";
    const TAGS: u32 = TAG_INSTRUMENT;
    const PARAMETER_TEXT: bool = true;
    const PARAMETER_PRESETS: bool = true;
    const MIDI: bool = true;
    const SERIALIZATION_IN_DRAM: bool = true;
    const AUDIO_WORKER_STACK_SIZE: u32 = 2048;
    const INITIALIZATION_IN_DRAM: bool = true;
    const DRAWING_IN_DRAM: bool = true;
    const SPECIFICATIONS: &'static [Specification] = &[
        Specification {
            name: c"Max Layers",
            min: MIN_LAYERS as i32,
            max: MAX_LAYERS as i32,
            default: 2,
            kind: TYPE_GENERIC,
        },
        OUTPUT_BUFFERS_SPECIFICATION,
    ];

    fn configuration(specs: &[i32]) -> Option<Configuration> {
        let layers = layer_count(specs)?;
        output_buffer_count(specs)?;
        Some(Configuration {
            parameters: model_index(layers),
            pages: layers + 1,
            page_indices: model_index(layers),
            regions: 0,
        })
    }

    fn dram_buffer_len(_: &[i32], rate: u32) -> usize {
        if (32_000..=192_000).contains(&rate) {
            render::max_frames(rate)
        } else {
            0
        }
    }

    fn dram_buffer_count(specs: &[i32]) -> usize {
        match (output_buffer_count(specs), layer_count(specs)) {
            (Some(output_buffers), Some(layers)) => layer_slot(output_buffers, layers) + 1,
            _ => 0,
        }
    }

    fn dram_buffer_len_at(specs: &[i32], rate: u32, slot: usize) -> usize {
        let Some(output_buffers) = output_buffer_count(specs) else {
            return 0;
        };
        if layer_count(specs).is_some_and(|layers| slot >= layer_slot(output_buffers, layers)) {
            return MIX_TILE_FRAMES.max(voice::delay_scratch_frames(rate));
        }
        Self::dram_buffer_len(specs, rate)
    }

    fn initialize_state(
        destination: &mut RegionInitializer<'_, State>,
        specs: &[i32],
        rate: u32,
    ) -> Option<()> {
        if Self::dram_buffer_len(specs, rate) == 0 {
            return None;
        }
        distingnt_api::initialize_region!(
            destination,
            State {
                layers: layer_count(specs)?,
                rate: rate,
                parameter_setup: ParameterSetup::AwaitingAudio,
                dirty: true,
                randomize: None,
                output_buffers: output_buffer_count(specs)? as u8,
                in_flight: None,
            },
            arrays {
                models: |_| Model::Off,
                rolled: |_| RolledLayer::OFF
            },
            regions {
                player: |player| Player::initialize(player, rate),
                scope: Scope::initialize,
                buffer_usage: BufferUsage::initialize,
                job: Job::initialize
            }
        );
        Some(())
    }

    fn initialize_region(_: &mut RegionInitializer<'_, ()>, _: &[i32], _: usize) -> Option<()> {
        None
    }

    fn initialize_shared_resources(
        destination: &mut RegionInitializer<'_, RenderWork>,
        _: &[i32],
    ) -> Option<()> {
        distingnt_api::initialize_region!(
            destination,
            RenderWork {
                length: None,
                plan: None,
                pending: false,
                randomize: None,
                seed: cpu_cycle_count() | 1,
            },
            arrays {
                rolled: |_| RolledLayer::OFF,
                cached_layers: |_| render::CachedLayer::EMPTY
            },
            regions {
                job: Job::initialize,
                scope: Scope::initialize
            }
        );
        Some(())
    }

    fn metadata(specs: &[i32], metadata: &mut Metadata<'_>) -> Option<()> {
        let globals = [
            definition(
                c"Trigger",
                0,
                LAST_BUS as i16,
                1,
                UNIT_CV_INPUT,
                SCALING_NONE,
            ),
            definition(
                c"Output",
                0,
                LAST_BUS as i16,
                13,
                UNIT_AUDIO_OUTPUT,
                SCALING_NONE,
            ),
            definition(c"Output Mode", 0, 1, 1, UNIT_OUTPUT_MODE, SCALING_NONE),
            definition(c"Tune", -12, 12, 0, UNIT_SEMITONES, SCALING_NONE),
            definition(
                c"Low Pass",
                0,
                CUTOFF_OFF,
                CUTOFF_OFF,
                UNIT_HAS_STRINGS,
                SCALING_NONE,
            ),
            definition(c"Master Drive", 0, 240, 0, UNIT_DB, SCALING_10),
            definition(c"Master Gain", -360, 120, -41, UNIT_DB, SCALING_10),
            definition(c"Randomize Layers", 0, 1, 0, UNIT_CONFIRM, SCALING_NONE),
        ];
        for (index, item) in globals.into_iter().enumerate() {
            metadata.set_parameter(index, item)?;
        }
        let layers = layer_count(specs)?;
        TRIGGER_CONTROLS.add_common_page(metadata, Self::NAME)?;
        for (layer, names) in LAYER_PAGE_NAMES.iter().take(layers).enumerate() {
            let base = model_index(layer);
            let (model, level, initial_controls) =
                INITIAL_LAYERS
                    .get(layer)
                    .copied()
                    .unwrap_or((Model::Off, 100, &[]));
            metadata.set_parameter(
                base,
                definition(
                    c"Model",
                    0,
                    (MODEL_NAMES.len() - 1) as i16,
                    model as i16,
                    UNIT_CONFIRM,
                    SCALING_NONE,
                ),
            )?;
            add_layer_controls(metadata, base)?;
            metadata.set_parameter(
                base + LAYER_LEVEL,
                Definition::new(c"Level", 0, 100, level, UNIT_PERCENT, SCALING_NONE, None)?,
            )?;
            for slot in 0..CONTROLS {
                let initial = initial_controls.get(slot).copied().unwrap_or(0);
                metadata.set_parameter(
                    control_index(layer, slot),
                    definition(
                        c"Loading",
                        i16::MIN,
                        i16::MAX,
                        initial,
                        UNIT_NONE,
                        SCALING_NONE,
                    ),
                )?;
            }
            // Reserve the full page capacity so changing models can reveal controls.
            let indices = layer_page_indices(layer);
            metadata.add_named_page(names[model as usize], 1, &indices)?;
        }
        Some(())
    }

    fn serialise_parameters(
        context: &mut Callback<'_, ParameterPreset>,
        writer: &mut JsonWriter<'_>,
    ) {
        preset::serialise(context, writer);
    }

    fn deserialise_parameters(
        context: &mut Callback<'_, ParameterPreset>,
        reader: &mut JsonReader<'_>,
    ) -> bool {
        preset::deserialise(context, reader, flat_parameter_index)
    }

    fn parameter_string(
        context: &mut Callback<'_, ReadOnly>,
        parameter: i32,
        value: i32,
        output: &mut [c_char],
    ) -> i32 {
        if let Some(length) = TRIGGER_CONTROLS.channel_text(parameter, value, output) {
            return length;
        }
        let layer_field = parameter_layer(parameter, context.state().layers);
        if parameter == RANDOMIZE_LAYERS as i32 || matches!(layer_field, Some((_, LAYER_RANDOMIZE)))
        {
            return write_randomize_label(output, value);
        }
        if matches!(layer_field, Some((_, 0))) {
            return write_model_name(output, &MODEL_NAMES, value);
        }
        if parameter == CUTOFF as i32 {
            let hz = cutoff_hz(value as i16);
            if hz == 0 {
                return write_text(output, b"Off");
            }
            if let Some(length) = api::text::format_integer_chars(output, i32::from(hz)) {
                return output.get_mut(length..).map_or(length as i32, |suffix| {
                    length as i32 + write_text(suffix, b" Hz")
                });
            }
        }
        0
    }

    fn prefix(context: &mut Callback<'_, ReadOnly>, parameter: i32, output: &mut [c_char]) -> i32 {
        let layers = context.state().layers;
        parameter_layer(parameter, layers)
            .map(|(layer, _)| layer)
            .and_then(|layer| LAYER_PREFIXES.get(layer))
            .map_or(0, |prefix| write_text(output, prefix))
    }

    fn parameter_changed(context: &mut Callback<'_, Audio>, parameter: i32) {
        handle_parameter_change(context, parameter);
    }

    distingnt_api::nt_dram_section! {
    fn audio_worker_with_dram(work: &mut RenderWork, slot: u32, buffers: &WaveBuffers) {
        let start = cpu_cycle_count();
        if work.plan.is_none() {
            work.prepare_plan();
        }
        work.advance_render(slot, buffers, start);
    }
    }

    fn draw(context: &mut Callback<'_, Ui>, canvas: Canvas<'_>) -> bool {
        let state = context.state();
        state.scope.draw(
            canvas,
            state.buffer_usage.peak(),
            state.buffer_usage.waits(),
            c"1000 ms",
        );
        false
    }

    fn midi_message(context: &mut Callback<'_, Audio>, status: u8, note: u8, velocity: u8) {
        if let Some((gain, _)) = TRIGGER_CONTROLS.midi_hit(context, status, note, velocity) {
            context.state_mut().player.trigger(gain);
        }
    }

    fn step(context: &mut Callback<'_, Audio>, buses: &mut [f32], frames: usize) {
        match context.state().parameter_setup {
            ParameterSetup::AwaitingAudio => restore_model_controls(context),
            ParameterSetup::Ready => process_render(context),
            ParameterSetup::Restoring => {}
        }
        let parameters = context.read_parameters();
        let trigger = parameters.value(TRIGGER).and_then(bus_index);
        let trigger_gain = TRIGGER_CONTROLS.cv_gain(context);
        let output = parameters.value(OUTPUT).and_then(bus_index);
        let replace = parameters.value(OUTPUT_MODE) == Some(1);
        let mut player = context.state().player;
        let used = player.used_buffers(context.state().in_flight);
        let mut diagnostics = playback::PlaybackDiagnostics::default();
        player.play(
            context.dram_buffers(),
            buses,
            frames,
            trigger,
            trigger_gain,
            output,
            replace,
            &mut diagnostics,
        );
        let state = context.state_mut();
        state.player = player;
        state.buffer_usage.observe(used, frames, state.rate);
    }
}

distingnt_api::export_plugin!(TomLab);

#[cfg(test)]
mod tests;
