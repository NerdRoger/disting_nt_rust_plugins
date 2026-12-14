//! A layered open and closed hi-hat synthesizer for the disting NT.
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
#[allow(dead_code)]
#[path = "../../layered-drums/playback.rs"]
mod playback;
mod player;
#[path = "../../layered-drums/preset.rs"]
mod preset;
mod profile;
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
use models::{Model, CONTROLS, MODEL_NAMES};
use player::Player;
use preset::ParameterSetup;
use random::random_value;
use render::{Job, RenderWork, Status};
use scope::Scope;

const MIN_LAYERS: usize = 2;
const MAX_LAYERS: usize = 8;
const OUTPUT_BUFFERS: Specification = playback::output_buffers_specification(2, 10, 6);
const MAX_OUTPUT_BUFFERS: usize = OUTPUT_BUFFERS.max as usize;
const CLOSED_TRIGGER: usize = 0;
const OPEN_TRIGGER: usize = 1;
const OUTPUT: usize = 2;
const OUTPUT_MODE: usize = 3;
const MASTER_DRIVE: usize = 4;
const GAIN: usize = 5;
const CLOSED_DECAY: usize = 6;
const OPEN_DECAY: usize = 7;
const RANDOMIZE_LAYERS: usize = 8;
const LEGACY_GLOBALS: usize = 9;
const TRIGGER_CONTROLS: trigger_controls::TriggerControls =
    trigger_controls::TriggerControls::new(LEGACY_GLOBALS, true);
const GLOBALS: usize = TRIGGER_CONTROLS.end();
const LAYER_FIELDS: usize = LAYER_FIRST_CONTROL + CONTROLS;
const LAYER_PREFIXES: [&[u8]; MAX_LAYERS] = [
    b"L1: ", b"L2: ", b"L3: ", b"L4: ", b"L5: ", b"L6: ", b"L7: ", b"L8: ",
];
const CLOSED_DEFAULT: i16 = 115;
const OPEN_DEFAULT: i16 = 500;
// Raw control values from the initial patch, in each model's parameter order.
const INITIAL_LAYERS: [(Model, i16, &[i16]); 3] = [
    (Model::Fm, 41, &[1950, 89, 445, 282, 7750, 126]),
    (Model::Fm, 32, &[1720, 244, 460, 123, 6550, 89]),
    (Model::Violet, 28, &[6660, 350, 99]),
];
const UNUSED: Definition = definition(c"Unused", 0, 0, 0, UNIT_NONE, SCALING_NONE);
static LAYER_PAGE_NAME_STORAGE: [[PageNameBytes; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_name_storage(&MODEL_NAMES);
static LAYER_PAGE_NAMES: [[Name; MODEL_NAMES.len()]; MAX_LAYERS] =
    page_names(&LAYER_PAGE_NAME_STORAGE);

type LayerPatch = layer::LayerPatch<Model, CONTROLS>;
type Layer = layer::Layer<Model, CONTROLS>;
type BufferUsage = playback::BufferUsage<{ 2 * MAX_OUTPUT_BUFFERS + 1 }>;
type WaveBuffers = DramBuffers<f32, { 2 * MAX_OUTPUT_BUFFERS + MAX_LAYERS + 1 }>;
type Resources = SharedResources<RenderWork, (), WaveBuffers>;
type Callback<'a, Mode> = Context<'a, State, (), Mode, Sram, Resources>;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Articulation {
    Closed,
    Open,
}

impl Articulation {
    const BOTH: u8 = Self::Closed.bit() | Self::Open.bit();

    const fn bit(self) -> u8 {
        1 << self as u8
    }

    fn other(self) -> Self {
        match self {
            Self::Closed => Self::Open,
            Self::Open => Self::Closed,
        }
    }

    fn frames(self, rate: u32) -> usize {
        match self {
            Self::Closed => rate as usize / 2,
            Self::Open => rate as usize,
        }
    }

    fn cache_offset(self, rate: u32) -> usize {
        match self {
            Self::Closed => 0,
            Self::Open => Self::Closed.frames(rate),
        }
    }

    fn bright_decay_divisor(self) -> f32 {
        match self {
            Self::Closed => 3.1,
            Self::Open => 1.6,
        }
    }
}

#[derive(Clone, Copy)]
struct Pending {
    art: Articulation,
    slot: usize,
}

#[derive(Clone, Copy)]
struct State {
    layers: usize,
    models: [Model; MAX_LAYERS],
    rate: u32,
    parameter_setup: ParameterSetup,
    dirty: u8,
    randomizing: u16,
    output_buffers: usize,
    random_seed: u32,
    in_flight: Option<Pending>,
    next: Articulation,
    buffer_usage: BufferUsage,
    player: Player,
    closed_scope: Scope,
    open_scope: Scope,
    #[cfg_attr(not(feature = "profiling"), allow(dead_code))]
    meter: profile::Meter,
}

fn specification_counts(specs: &[i32]) -> Option<(usize, usize)> {
    let count = usize::try_from(*specs.first()?).ok()?;
    let buffers = playback::output_buffer_count(&OUTPUT_BUFFERS, *specs.get(1)?)?;
    (MIN_LAYERS..=MAX_LAYERS)
        .contains(&count)
        .then_some((count, buffers))
}

// Fixed-width records keep surviving layer parameters at the same ordinal.
fn layer_base(layer: usize) -> usize {
    GLOBALS + LAYER_FIELDS * layer
}

// Flat presets stored the layer blocks immediately after the original common parameters.
fn flat_parameter_index(index: usize, layers: usize) -> Option<usize> {
    const LEGACY_LAYER_FIELDS: usize = 11;
    let Some(offset) = index.checked_sub(LEGACY_GLOBALS) else {
        return Some(index);
    };
    let layer = offset / LEGACY_LAYER_FIELDS;
    (layer < layers).then(|| layer_base(layer) + offset % LEGACY_LAYER_FIELDS)
}

fn layer_page_indices(layer: usize) -> [u8; LAYER_FIELDS] {
    let base = layer_base(layer);
    core::array::from_fn(|field| (base + field) as u8)
}

fn parameter_layer(parameter: i32, layers: usize) -> Option<(usize, usize)> {
    let offset = usize::try_from(parameter).ok()?.checked_sub(GLOBALS)?;
    let layer = offset / LAYER_FIELDS;
    (layer < layers).then_some((layer, offset % LAYER_FIELDS))
}

fn visible_fields(model: Model) -> usize {
    if model == Model::Off {
        1
    } else {
        LAYER_FIRST_CONTROL + model.controls().len()
    }
}

fn update_model_controls(context: &mut Callback<'_, Audio>, layer: usize, restoring: bool) {
    let base = layer_base(layer);
    let model = Model::from_value(context.read_parameters().value(base).unwrap_or(0));
    let Some(previous) = context.state_mut().models.get_mut(layer) else {
        return;
    };
    if !restoring && model == *previous {
        return;
    }
    *previous = model;
    for slot in 0..CONTROLS {
        let index = base + LAYER_FIRST_CONTROL + slot;
        let control = model.controls().get(slot).copied();
        let definition = control.map_or(UNUSED, models::Control::definition);
        let value = control.map_or(0, |control| {
            if restoring {
                let stored = context.read_parameters().value(index).unwrap_or(i16::MIN);
                if stored != i16::MIN {
                    return stored.max(control.range[0]).min(control.range[1]);
                }
            }
            control.initial
        });
        context.parameters().replace_definition(index, definition);
        if (!restoring || control.is_some())
            && context.read_parameters().value(index) != Some(value)
        {
            context.parameters().set(index, value);
        }
    }
    let indices = layer_page_indices(layer);
    if let (Some(names), Some(indices)) = (
        LAYER_PAGE_NAMES.get(layer),
        indices.get(..visible_fields(model)),
    ) {
        context.set_named_page(layer + 1, names[model as usize], indices);
    }
}

fn restore_model_controls(context: &mut Callback<'_, Audio>) {
    context.state_mut().parameter_setup = ParameterSetup::Restoring;
    for layer in 0..context.state().layers {
        update_model_controls(context, layer, true);
        let action = layer_base(layer) + LAYER_RANDOMIZE;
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
    state.dirty = Articulation::BOTH;
}

fn randomize_model_controls(context: &mut Callback<'_, Audio>, layer: usize, model: Model) {
    for (index, control) in model.controls().iter().enumerate() {
        let [min, max] = control.range;
        let fraction =
            random_value(&mut context.state_mut().random_seed, 0, i16::MAX) as f32 / 32768.0;
        let value = 0.6 * f32::from(control.initial)
            + 0.4 * (f32::from(min) + fraction * f32::from(max - min));
        let steps = ((value - f32::from(min)) / f32::from(control.step) + 0.5) as i16;
        context.parameters().set(
            layer_base(layer) + LAYER_FIRST_CONTROL + index,
            (min + steps * control.step).min(max),
        );
    }
}

fn randomized_stack(seed: &mut u32, layers: usize) -> [(Model, i16); MAX_LAYERS] {
    let mut stack = [(Model::Off, 100); MAX_LAYERS];
    let mut metals = Model::METALS;
    let mut pop_metal = |seed: &mut u32, count: usize| {
        let chosen = random_value(seed, 0, count as i16 - 1) as usize;
        let Some((head, tail)) = metals.split_at_mut_checked(count - 1) else {
            return Model::Metal;
        };
        let Some(last) = tail.first_mut() else {
            return Model::Metal;
        };
        if let Some(model) = head.get_mut(chosen) {
            core::mem::swap(model, last);
        }
        *last
    };
    let metal_count = match random_value(seed, 0, 99) {
        0..=29 => 1,
        30..=69 => 2,
        70..=89 => 3,
        _ => 4,
    };
    stack[0] = (pop_metal(seed, Model::METALS.len()), 85);
    let first_noise = random_value(seed, 0, Model::NOISES.len() as i16 - 1) as usize;
    let noise = Model::NOISES
        .get(first_noise)
        .copied()
        .unwrap_or(Model::White);
    stack[1] = (noise, random_value(seed, 25, 70));
    let mut extra = stack.iter_mut().take(layers).skip(2);
    for (index, model) in Model::NOISES.into_iter().enumerate() {
        if index != first_noise && random_value(seed, 0, 99) < 33 {
            let Some(layer) = extra.next() else {
                break;
            };
            *layer = (model, random_value(seed, 25, 70));
        }
    }
    for (used, layer) in (1..metal_count).zip(extra) {
        *layer = (
            pop_metal(seed, Model::METALS.len() - used),
            random_value(seed, 12, 41),
        );
    }
    stack
}

fn apply_randomization(context: &mut Callback<'_, Audio>, layer: Option<usize>) {
    let (parameter, flag) = match layer {
        Some(layer) => (layer_base(layer) + LAYER_RANDOMIZE, 1 << layer),
        None => (RANDOMIZE_LAYERS, 1 << MAX_LAYERS),
    };
    if context.state().randomizing & flag != 0
        || context.read_parameters().value(parameter) != Some(1)
    {
        return;
    }
    context.state_mut().randomizing |= flag;
    if let Some(layer) = layer {
        if let Some(&model) = context.state().models.get(layer) {
            randomize_model_controls(context, layer, model);
        }
    } else {
        let count = context.state().layers;
        let stack = randomized_stack(&mut context.state_mut().random_seed, count);
        for (layer, &(model, level)) in stack.iter().take(count).enumerate() {
            let base = layer_base(layer);
            if context.read_parameters().value(base) != Some(model as i16) {
                context.parameters().set(base, model as i16);
                // The firmware may defer the model notification.
                update_model_controls(context, layer, false);
            }
            context.parameters().set(base + LAYER_LEVEL, level);
            for field in [LAYER_SOLO, LAYER_MUTE] {
                if context.read_parameters().value(base + field) == Some(1) {
                    context.parameters().set(base + field, 0);
                }
            }
            randomize_model_controls(context, layer, model);
        }
    }
    context.state_mut().dirty = Articulation::BOTH;
    context.parameters().set(parameter, 0);
    context.state_mut().randomizing &= !flag;
}

fn handle_parameter_change(context: &mut Callback<'_, Audio>, parameter: i32) {
    if context.state().parameter_setup != ParameterSetup::Ready {
        return;
    }
    if TRIGGER_CONTROLS.parameter_changed(context, parameter) {
        return;
    }
    if parameter == RANDOMIZE_LAYERS as i32 {
        apply_randomization(context, None);
        return;
    }
    if let Some((layer, field)) = parameter_layer(parameter, context.state().layers) {
        if field == LAYER_RANDOMIZE {
            apply_randomization(context, Some(layer));
            return;
        }
        if field == 0 {
            update_model_controls(context, layer, false);
        }
        context.state_mut().dirty = Articulation::BOTH;
        return;
    }
    let dirty = match parameter as usize {
        CLOSED_DECAY => Articulation::Closed.bit(),
        OPEN_DECAY => Articulation::Open.bit(),
        MASTER_DRIVE | GAIN => Articulation::BOTH,
        _ => 0,
    };
    context.state_mut().dirty |= dirty;
}

fn job_snapshot(context: &Callback<'_, Audio>, art: Articulation) -> Job {
    let state = context.state();
    let parameters = context.read_parameters();
    let decay = match art {
        Articulation::Closed => parameters
            .value(CLOSED_DECAY)
            .unwrap_or(CLOSED_DEFAULT)
            .clamp(12, 220),
        Articulation::Open => parameters
            .value(OPEN_DECAY)
            .unwrap_or(OPEN_DEFAULT)
            .clamp(60, 500),
    };
    let mut job = Job {
        art,
        rate: state.rate,
        decay,
        output_buffers: state.output_buffers,
        layer_count: state.layers,
        gain: parameters.scaled(GAIN).unwrap_or(0.0),
        drive: parameters.scaled(MASTER_DRIVE).unwrap_or(0.0),
        ..Job::EMPTY
    };
    for (index, (&model, layer)) in state
        .models
        .iter()
        .take(state.layers)
        .zip(&mut job.layers)
        .enumerate()
    {
        let base = layer_base(index);
        layer.patch.model = model;
        layer.level = f32::from(
            parameters
                .value(base + LAYER_LEVEL)
                .unwrap_or(0)
                .clamp(0, 100),
        ) * 0.01;
        layer.solo = parameters.value(base + LAYER_SOLO) == Some(1);
        layer.mute = parameters.value(base + LAYER_MUTE) == Some(1);
        for (control_index, (control, decoded)) in model
            .controls()
            .iter()
            .zip(&mut layer.patch.controls)
            .enumerate()
        {
            let value = parameters
                .value(base + LAYER_FIRST_CONTROL + control_index)
                .unwrap_or(control.initial);
            *decoded = control.decode(value);
        }
    }
    job
}

#[inline(never)]
fn process_render(context: &mut Callback<'_, Audio>) {
    if let Some(pending) = context.state().in_flight {
        let status = context.with_shared_state(|state, work| {
            match work.status {
                Status::Pending => return Status::Pending,
                Status::Complete(length) => {
                    state.player.publish(pending.art, pending.slot, length);
                    match pending.art {
                        Articulation::Closed => state.closed_scope = work.scope,
                        Articulation::Open => state.open_scope = work.scope,
                    }
                }
                Status::Failed => state.dirty |= pending.art.bit(),
            }
            state.in_flight = None;
            work.status
        });
        match status {
            Ok(Status::Pending) => {
                // Queue rejection leaves the render intact for the next callback.
                let _ = context.submit_audio_worker(pending.slot as u32);
                return;
            }
            Err(_) => return,
            _ => {}
        }
    }
    let state = context.state();
    if state.parameter_setup != ParameterSetup::Ready || state.dirty == 0 {
        return;
    }
    let occupied = state.player.occupied(None);
    let next = [state.next, state.next.other()]
        .into_iter()
        .find_map(|art| {
            if state.dirty & art.bit() == 0 {
                return None;
            }
            let start = art as usize * state.output_buffers;
            (start..start + state.output_buffers)
                .find(|slot| occupied & (1 << slot) == 0)
                .map(|slot| Pending { art, slot })
        });
    context
        .state_mut()
        .buffer_usage
        .observe_render_slot(next.is_some());
    let Some(pending) = next else {
        return;
    };
    let job = job_snapshot(context, pending.art);
    if context
        .with_shared_resources(|work| work.start(&job))
        .is_ok()
        && context.submit_audio_worker(pending.slot as u32).is_ok()
    {
        let state = context.state_mut();
        state.in_flight = Some(pending);
        state.dirty &= !pending.art.bit();
        state.next = pending.art.other();
    }
}

#[inline(never)]
fn play_block(context: &mut Callback<'_, Audio>, buses: &mut [f32], frames: usize) {
    let parameters = context.read_parameters();
    let inputs =
        [CLOSED_TRIGGER, OPEN_TRIGGER].map(|index| parameters.value(index).and_then(bus_index));
    let output = parameters.value(OUTPUT).and_then(bus_index);
    let replace = parameters.value(OUTPUT_MODE) == Some(1);
    let trigger_gain = TRIGGER_CONTROLS.cv_gain(context);
    let state = context.state();
    let mut player = state.player;
    #[cfg(feature = "profiling")]
    let mut trace = state.meter.trace;
    #[cfg(not(feature = "profiling"))]
    let mut trace = profile::PlaybackTrace::default();
    let used = player
        .occupied(state.in_flight.map(|pending| pending.slot))
        .count_ones() as usize;
    player.play(
        context.dram_buffers(),
        buses,
        frames,
        inputs,
        trigger_gain,
        output,
        replace,
        state.output_buffers,
        &mut trace,
    );
    let state = context.state_mut();
    state.player = player;
    #[cfg(feature = "profiling")]
    {
        state.meter.trace = trace;
    }
    state.buffer_usage.observe(used, frames, state.rate);
}

struct HatLab;

impl Plugin for HatLab {
    type State = State;
    type Region = ();
    type StateMemory = Sram;
    type ExtraRegions = Resources;

    const GUID: u32 = multichar(b'A', b'T', b'h', b'l');
    const NAME: &'static CStr = c"Hat Lab";
    const DESCRIPTION: &'static CStr = c"Layered closed and open hi-hats";
    const TAGS: u32 = TAG_INSTRUMENT;
    const AUDIO_WORKER_STACK_SIZE: u32 = 2048;
    const INITIALIZATION_IN_DRAM: bool = true;
    const DRAWING_IN_DRAM: bool = true;
    const PARAMETER_TEXT: bool = true;
    const PARAMETER_PRESETS: bool = true;
    const MIDI: bool = true;
    const SERIALIZATION_IN_DRAM: bool = true;
    const SPECIFICATIONS: &'static [Specification] = &[
        Specification {
            name: c"Max Layers",
            min: MIN_LAYERS as i32,
            max: MAX_LAYERS as i32,
            default: MIN_LAYERS as i32,
            kind: TYPE_GENERIC,
        },
        OUTPUT_BUFFERS,
    ];

    fn configuration(specs: &[i32]) -> Option<Configuration> {
        let (layers, _) = specification_counts(specs)?;
        Some(Configuration {
            parameters: layer_base(layers),
            pages: layers + 1,
            page_indices: layer_base(layers),
            regions: 0,
        })
    }

    fn dram_buffer_count(specs: &[i32]) -> usize {
        specification_counts(specs).map_or(0, |(layers, versions)| 2 * versions + layers + 1)
    }

    fn dram_buffer_len_at(specs: &[i32], rate: u32, slot: usize) -> usize {
        let Some((layers, versions)) = specification_counts(specs) else {
            return 0;
        };
        if !(32_000..=192_000).contains(&rate) {
            return 0;
        }
        let closed = Articulation::Closed.frames(rate);
        let open = Articulation::Open.frames(rate);
        if slot < versions {
            closed
        } else if slot < 2 * versions {
            open
        } else if slot < 2 * versions + layers {
            closed + open
        } else if slot == 2 * versions + layers {
            voice::scratch_frames(rate)
        } else {
            0
        }
    }

    fn initialize_state(
        destination: &mut RegionInitializer<'_, State>,
        specs: &[i32],
        rate: u32,
    ) -> Option<()> {
        let (layers, versions) = specification_counts(specs)?;
        if Self::dram_buffer_len_at(specs, rate, 0) == 0 {
            return None;
        }
        let seed = distingnt_api::api::cpu_cycle_count() | 1;
        distingnt_api::initialize_region!(
            destination,
            State {
                layers: layers,
                rate: rate,
                parameter_setup: ParameterSetup::AwaitingAudio,
                dirty: Articulation::BOTH,
                randomizing: 0,
                output_buffers: versions,
                random_seed: seed,
                in_flight: None,
                next: Articulation::Closed,
            },
            arrays {
                models: |_| Model::Off
            },
            regions {
                player: |player| Player::initialize(player, rate),
                buffer_usage: BufferUsage::initialize,
                closed_scope: Scope::initialize,
                open_scope: Scope::initialize,
                meter: |meter| profile::Meter::initialize(meter, seed),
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
        RenderWork::initialize(destination);
        Some(())
    }

    fn metadata(specs: &[i32], metadata: &mut Metadata<'_>) -> Option<()> {
        let globals = [
            definition(
                c"Closed Trigger",
                0,
                LAST_BUS as i16,
                1,
                UNIT_CV_INPUT,
                SCALING_NONE,
            ),
            definition(
                c"Open Trigger",
                0,
                LAST_BUS as i16,
                2,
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
            definition(c"Master Gain", -360, 120, 29, UNIT_DB, SCALING_10),
            definition(
                c"Closed Decay",
                12,
                220,
                CLOSED_DEFAULT,
                UNIT_MS,
                SCALING_NONE,
            ),
            definition(c"Open Decay", 60, 500, OPEN_DEFAULT, UNIT_MS, SCALING_NONE),
            definition(c"Randomize Layers", 0, 1, 0, UNIT_CONFIRM, SCALING_NONE),
        ];
        for (index, item) in globals.into_iter().enumerate() {
            metadata.set_parameter(index, item)?;
        }
        let (layers, _) = specification_counts(specs)?;
        TRIGGER_CONTROLS.add_common_page(metadata, Self::NAME)?;
        for (layer, names) in LAYER_PAGE_NAMES.iter().enumerate().take(layers) {
            let base = layer_base(layer);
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
                    MODEL_NAMES.len() as i16 - 1,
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
                let initial = initial_controls.get(slot).copied().unwrap_or(i16::MIN);
                metadata.set_parameter(
                    base + LAYER_FIRST_CONTROL + slot,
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
            // Keep capacity for all model fields. Restore narrows the visible page.
            metadata.add_named_page(names[model as usize], 1, &layer_page_indices(layer))?;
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
        0
    }

    fn prefix(context: &mut Callback<'_, ReadOnly>, parameter: i32, output: &mut [c_char]) -> i32 {
        parameter_layer(parameter, context.state().layers)
            .and_then(|(layer, _)| LAYER_PREFIXES.get(layer))
            .map_or(0, |prefix| write_text(output, prefix))
    }

    fn parameter_changed(context: &mut Callback<'_, Audio>, parameter: i32) {
        #[cfg(feature = "profiling")]
        let started = distingnt_api::api::cpu_cycle_count();
        handle_parameter_change(context, parameter);
        #[cfg(feature = "profiling")]
        context.state_mut().meter.record(
            profile::PARAMETER,
            distingnt_api::api::cpu_cycle_count().wrapping_sub(started),
        );
    }

    distingnt_api::nt_dram_section! {
    fn audio_worker_with_dram(work: &mut RenderWork, slot: u32, buffers: &WaveBuffers) {
        work.advance(slot as usize, buffers);
    }
    }

    fn draw(context: &mut Callback<'_, Ui>, canvas: Canvas<'_>) -> bool {
        let state = context.state();
        let (scope, label) = match state.player.displayed() {
            Articulation::Closed => (&state.closed_scope, c"Closed 500 ms"),
            Articulation::Open => (&state.open_scope, c"Open 1000 ms"),
        };
        scope.draw(
            canvas,
            state.buffer_usage.peak(),
            state.buffer_usage.waits(),
            label,
        );
        false
    }

    fn midi_message(context: &mut Callback<'_, Audio>, status: u8, note: u8, velocity: u8) {
        if let Some((gain, open)) = TRIGGER_CONTROLS.midi_hit(context, status, note, velocity) {
            let art = if open {
                Articulation::Open
            } else {
                Articulation::Closed
            };
            let state = context.state_mut();
            #[cfg(feature = "profiling")]
            let trace = &mut state.meter.trace;
            #[cfg(not(feature = "profiling"))]
            let trace = &mut profile::PlaybackTrace::default();
            state.player.trigger(art, state.output_buffers, gain, trace);
        }
    }

    fn step(context: &mut Callback<'_, Audio>, buses: &mut [f32], frames: usize) {
        #[cfg(feature = "profiling")]
        let started = distingnt_api::api::cpu_cycle_count();
        if context.state().parameter_setup == ParameterSetup::AwaitingAudio {
            restore_model_controls(context);
        }
        process_render(context);
        play_block(context, buses, frames);
        #[cfg(feature = "profiling")]
        {
            let elapsed = distingnt_api::api::cpu_cycle_count().wrapping_sub(started);
            let state = context.state_mut();
            state.meter.record(profile::STEP, elapsed);
            state.meter.advance(
                frames as u32,
                state.rate,
                started,
                state.in_flight.is_some(),
            );
            if let Some(packet) = state.meter.packet(state.rate) {
                context.send_midi_sysex(DESTINATION_USB, packet.bytes());
            }
        }
    }
}

distingnt_api::export_plugin!(HatLab);

#[cfg(test)]
mod tests;
