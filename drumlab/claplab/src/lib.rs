//! Layered clap synthesis with background-rendered hits.
#![no_std]
#![cfg_attr(not(test), forbid(unsafe_code))]

#[path = "../../layered-drums/layer.rs"]
mod layer;
#[path = "../../layered-drums/layer_page.rs"]
mod layer_page;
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
#[path = "../../layered-drums/trigger_controls.rs"]
mod trigger_controls;
mod voice;
#[allow(dead_code)]
#[path = "../../layered-drums/wave_math.rs"]
mod wave_math;

use distingnt_api::api::cpu_cycle_count;
use models::{Model, ReflectionLimits, CONTROLS, MODEL_NAMES, NOISE_CLOCK_STEP_HZ};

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
const MASTER_DRIVE: usize = 3;
const GAIN: usize = 4;
const RANDOMIZE_LAYERS: usize = 5;
const LEGACY_GLOBALS: usize = 6;
const TRIGGER_CONTROLS: trigger_controls::TriggerControls =
    trigger_controls::TriggerControls::new(LEGACY_GLOBALS, false);
const GLOBALS: usize = TRIGGER_CONTROLS.end();
const LAYER_FIELDS: usize = LAYER_FIRST_CONTROL + CONTROLS;
const LAYER_PREFIXES: [&[u8]; MAX_LAYERS] = [b"L1: ", b"L2: ", b"L3: ", b"L4: ", b"L5: ", b"L6: "];
static LAYER_PAGE_NAME_STORAGE: [[PageNameBytes; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_name_storage(&MODEL_NAMES);
static LAYER_PAGE_NAMES: [[Name; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_names(&LAYER_PAGE_NAME_STORAGE);

// Live patch captured from the NT, in each model's raw parameter order.
const INITIAL_LAYERS: [(Model, i16, &[i16]); 3] = [
    (
        Model::Analog,
        93,
        &[6, 150, 23, 200, 1300, 150, 51, 435, 79],
    ),
    (
        Model::Machine909,
        54,
        &[331, 124, -33, 288, 1430, 1350, 56, 450, 71],
    ),
    (Model::Reflection, 53, &[80, 2700, 83, 30, 10]),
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
struct RenderWork {
    job: Job,
    plan: Option<render::RenderPlan>,
    pending: bool,
    // The worker alone uses these keys and the per-layer DRAM slots.
    cached_layers: [render::CachedLayer; MAX_LAYERS],
    length: Option<usize>,
    scope: Scope,
}

impl RenderWork {
    #[inline(never)]
    fn prepare_plan(&mut self) {
        // Plan construction can use its own frame before entering the renderer.
        self.plan = Some(render::RenderPlan::new(&self.job));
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
    randomizing: u16, // One bit per layer, followed by the global action.
    output_buffers: u8,
    random_seed: u32,
    in_flight: Option<usize>,
    buffer_usage: BufferUsage,
    player: Player,
    scope: Scope,
    // Stage parameter reads without touching the worker's active snapshot.
    job: Job,
}

struct ClapLab;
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
    const LEGACY_LAYER_FIELDS: usize = 14;
    let Some(offset) = index.checked_sub(LEGACY_GLOBALS) else {
        return Some(index);
    };
    let layer = offset / LEGACY_LAYER_FIELDS;
    (layer < layers).then(|| model_index(layer) + offset % LEGACY_LAYER_FIELDS)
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

fn update_model_controls(context: &mut Callback<'_, Audio>, layer: usize, restoring: bool) {
    let base = model_index(layer);
    let model = Model::from_value(context.read_parameters().value(base).unwrap_or(0));
    let Some(previous) = context.state_mut().models.get_mut(layer) else {
        return;
    };
    if !restoring && model == *previous {
        return;
    }
    *previous = model;
    let controls = model.controls();
    for slot in 0..CONTROLS {
        let index = control_index(layer, slot);
        let control = controls.get(slot).copied();
        let def = control
            .and_then(models::Control::definition)
            .unwrap_or(UNUSED);
        // Read saved controls before the host can clamp them to the new definition.
        let value = control.map_or(0, |control| {
            if restoring {
                let [min, max] = control.range;
                context
                    .read_parameters()
                    .value(index)
                    .unwrap_or(control.initial)
                    .max(min)
                    .min(max)
            } else {
                control.initial
            }
        });
        context.parameters().replace_definition(index, def);
        if (!restoring || control.is_some())
            && context.read_parameters().value(index) != Some(value)
        {
            context.parameters().set(index, value);
        }
    }
    if !restoring && model != Model::Off {
        context
            .parameters()
            .set(base + LAYER_LEVEL, model.default_level());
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
        update_model_controls(context, layer, true);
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

fn reflection_limits(context: &Callback<'_, Audio>, layers: usize) -> ReflectionLimits {
    let parameters = context.read_parameters();
    let models = context.state().models.iter().take(layers);
    let clap_solo = models.clone().enumerate().any(|(layer, model)| {
        model.is_clap() && parameters.value(model_index(layer) + LAYER_SOLO) == Some(1)
    });
    let mut limits = ReflectionLimits::default();
    for (layer, &model) in models.enumerate() {
        let base = model_index(layer);
        let level = parameters.value(base + LAYER_LEVEL).unwrap_or(0);
        if !model.is_clap()
            || level <= 0
            || parameters.value(base + LAYER_MUTE) == Some(1)
            || (clap_solo && parameters.value(base + LAYER_SOLO) != Some(1))
        {
            continue;
        }
        if let [count, spacing, _, decay, frequency, ..] = model.controls() {
            let value = |slot, control: &models::Control| {
                control.decode(
                    parameters
                        .value(control_index(layer, slot))
                        .unwrap_or(control.initial),
                )
            };
            limits.observe(
                model,
                level,
                value(0, count),
                value(1, spacing),
                value(3, decay),
                value(4, frequency),
            );
        }
    }
    limits
}

fn randomize_model_controls(
    context: &mut Callback<'_, Audio>,
    layer: usize,
    model: Model,
    limits: ReflectionLimits,
) {
    for (slot, control) in model.controls().iter().enumerate() {
        let fraction =
            random_value(&mut context.state_mut().random_seed, 0, i16::MAX) as f32 / 32768.0;
        context.parameters().set(
            control_index(layer, slot),
            control.randomized(fraction, model, slot, limits),
        );
    }
}

fn randomize_layer(context: &mut Callback<'_, Audio>, layer: usize) {
    let action = model_index(layer) + LAYER_RANDOMIZE;
    let request = 1 << layer;
    if context.state().randomizing & request != 0
        || context.read_parameters().value(action) != Some(1)
    {
        return;
    }
    let Some(&model) = context.state().models.get(layer) else {
        return;
    };
    context.state_mut().randomizing |= request;
    if model != Model::Off {
        let limits = if model == Model::Reflection {
            reflection_limits(context, context.state().layers)
        } else {
            ReflectionLimits::default()
        };
        randomize_model_controls(context, layer, model, limits);
        context.state_mut().dirty = true;
    }
    context.parameters().set(action, 0);
    context.state_mut().randomizing &= !request;
}

fn randomize_layers(context: &mut Callback<'_, Audio>) {
    let request = 1 << MAX_LAYERS;
    if context.state().randomizing & request != 0
        || context.read_parameters().value(RANDOMIZE_LAYERS) != Some(1)
    {
        return;
    }
    context.state_mut().randomizing |= request;
    let layers = context.state().layers;
    let seed = &mut context.state_mut().random_seed;
    let clap_count = (random_value(seed, 1, 4) as usize).min(layers);
    let reflection_count = (random_value(seed, 0, 2) as usize).min(layers - clap_count);
    let first_is_909 = random_value(seed, 0, 1) != 0;
    let mut limits = ReflectionLimits::default();
    for layer in 0..layers {
        let (model, level) = if layer < clap_count {
            let seed = &mut context.state_mut().random_seed;
            let is_909 = match layer {
                0 => first_is_909,
                1 => !first_is_909,
                _ => random_value(seed, 0, 1) != 0,
            };
            let model = if is_909 {
                Model::Machine909
            } else {
                Model::Analog
            };
            (model, random_value(seed, 45, 100))
        } else if layer < clap_count + reflection_count {
            (
                Model::Reflection,
                random_value(&mut context.state_mut().random_seed, 10, 55),
            )
        } else {
            (Model::Off, 100)
        };
        let base = model_index(layer);
        if context.read_parameters().value(base) != Some(model as i16) {
            context.parameters().set(base, model as i16);
            // Publish new model controls even if the host defers its notification.
            update_model_controls(context, layer, false);
        }
        context.parameters().set(base + LAYER_LEVEL, level);
        for offset in [LAYER_SOLO, LAYER_MUTE] {
            let parameter = base + offset;
            if context.read_parameters().value(parameter) == Some(1) {
                context.parameters().set(parameter, 0);
            }
        }
        randomize_model_controls(context, layer, model, limits);
        if layer + 1 == clap_count && reflection_count != 0 {
            limits = reflection_limits(context, clap_count);
        }
    }
    context.state_mut().dirty = true;
    context.parameters().set(RANDOMIZE_LAYERS, 0);
    context.state_mut().randomizing &= !request;
}

fn handle_parameter_change(context: &mut Callback<'_, Audio>, parameter: i32) {
    if context.state().parameter_setup != ParameterSetup::Ready {
        return;
    }

    if TRIGGER_CONTROLS.parameter_changed(context, parameter) {
        return;
    }
    if parameter == RANDOMIZE_LAYERS as i32 {
        randomize_layers(context);
        return;
    }
    let layers = context.state().layers;
    let layer_field = parameter_layer(parameter, layers);
    if let Some((layer, LAYER_RANDOMIZE)) = layer_field {
        randomize_layer(context, layer);
        return;
    }
    if layer_field.is_none() && parameter != MASTER_DRIVE as i32 && parameter != GAIN as i32 {
        return;
    }
    if let Some((layer, 0)) = layer_field {
        update_model_controls(context, layer, false);
    }
    context.state_mut().dirty = true;
}

fn process_render(context: &mut Callback<'_, Audio>) {
    if let Some(slot) = context.state().in_flight {
        let resume = context.with_shared_state(|state, work| {
            if work.pending {
                return true;
            }
            if let Some(length) = work.length {
                state.player.publish(slot, length);
                state.scope = work.scope;
            } else {
                state.dirty = true;
            }
            state.in_flight = None;
            false
        });
        if resume == Ok(true) {
            // The previous slice released the worker reservation. A full
            // firmware queue leaves this slot in-flight for the next retry.
            let _ = context.submit_audio_worker(slot as u32);
            return;
        }
    }
    if context.state().parameter_setup != ParameterSetup::Ready || !context.state().dirty {
        return;
    }
    if context.state().in_flight.is_some() {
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
    }
    if context
        .with_shared_state(|state, work| {
            work.job = state.job;
            work.plan = None;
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

impl Plugin for ClapLab {
    type State = State;
    type Region = ();
    type StateMemory = Sram;
    type ExtraRegions = Resources;

    const GUID: u32 = multichar(b'A', b'T', b'c', b'l');
    const NAME: &'static CStr = c"Clap Lab";
    const DESCRIPTION: &'static CStr = c"Layered clap synthesizer";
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
            default: 3,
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
            return MIX_TILE_FRAMES;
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
                randomizing: 0,
                output_buffers: output_buffer_count(specs)? as u8,
                random_seed: distingnt_api::api::cpu_cycle_count() | 1,
                in_flight: None,
            },
            arrays {
                models: |_| Model::Off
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
            },
            arrays {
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
            definition(c"Master Drive", 0, 240, 0, UNIT_DB, SCALING_10),
            definition(c"Master Gain", -360, 120, 0, UNIT_DB, SCALING_10),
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
        if let Some((layer, LAYER_FIRST_CONTROL)) = layer_field {
            if context.state().models.get(layer) == Some(&Model::Machine909) {
                let hz = value.clamp(40, 480) * NOISE_CLOCK_STEP_HZ;
                if let Some(length) = api::text::format_integer_chars(output, hz) {
                    return output.get_mut(length..).map_or(length as i32, |suffix| {
                        length as i32 + write_text(suffix, b" Hz")
                    });
                }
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

distingnt_api::export_plugin!(ClapLab);

#[cfg(test)]
mod tests;
