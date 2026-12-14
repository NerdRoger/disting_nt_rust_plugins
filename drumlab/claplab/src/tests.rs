//! Native host fixture for the registration, metadata, and render handoff.
extern crate std;

#[path = "../../layered-drums/preset_test_host.rs"]
mod preset_test_host;

use super::*;
use core::{cell::Cell, ptr};
use distingnt_sys::{
    AudioWorker, NtAlgorithm, NtAlgorithmMemoryPtrs, NtAlgorithmRequirements, NtFactory, NtGlobals,
};
use std::{vec, vec::Vec};

std::thread_local! {
    static ACTIVE: Cell<*mut NtAlgorithm> = const { Cell::new(ptr::null_mut()) };
    static WORK: Cell<Option<(AudioWorker, u32)>> = const { Cell::new(None) };
    static ACCEPT_WORK: Cell<bool> = const { Cell::new(true) };
    static PAGE_UPDATES: Cell<usize> = const { Cell::new(0) };
    static CYCLES: Cell<u32> = const { Cell::new(u32::MAX - 7) };
    static CYCLE_INCREMENT: Cell<u32> = const { Cell::new(13) };
    static AUDIO_WRITES: Cell<usize> = const { Cell::new(0) };
    static REENTER_RANDOMIZE: Cell<Option<usize>> = const { Cell::new(None) };
    static DEFER_MODEL_NOTIFICATION: Cell<bool> = const { Cell::new(false) };
}

#[no_mangle]
extern "C" fn NT_getCpuCycleCount() -> u32 {
    CYCLES.with(|counter| {
        let value = counter.get();
        counter.set(value.wrapping_add(CYCLE_INCREMENT.with(Cell::get)));
        value
    })
}

fn factory() -> &'static NtFactory {
    unsafe { &*(pluginEntry(SELECTOR_FACTORY_INFO, 0) as *const NtFactory) }
}

#[no_mangle]
extern "C" fn rust_nt_globals() -> *const NtGlobals {
    static GLOBALS: NtGlobals = NtGlobals {
        sample_rate: 48_000,
        max_frames_per_step: 128,
        work_buffer: ptr::null_mut(),
        work_buffer_size_bytes: 0,
        stream_size_bytes: 0,
        stream_buffer_size_bytes: 0,
    };
    &GLOBALS
}

#[no_mangle]
extern "C" fn NT_algorithmIndex(_: *const NtAlgorithm) -> i32 {
    3
}

#[no_mangle]
extern "C" fn NT_parameterOffset() -> u32 {
    7
}

#[no_mangle]
unsafe extern "C" fn NT_intToString(buffer: *mut c_char, value: i32) -> i32 {
    use std::string::ToString;
    let text = value.to_string();
    ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast(), text.len());
    buffer.add(text.len()).write(0);
    text.len() as i32
}

#[no_mangle]
unsafe extern "C" fn NT_floatToString(buffer: *mut c_char, value: f32, decimals: i32) -> i32 {
    let text = std::format!("{value:.precision$}", precision = decimals as usize);
    ptr::copy_nonoverlapping(text.as_ptr(), buffer.cast(), text.len());
    buffer.add(text.len()).write(0);
    text.len() as i32
}

#[no_mangle]
extern "C" fn NT_drawText(_: i32, _: i32, _: *const c_char, _: i32, _: u8, _: u8) {}

#[no_mangle]
extern "C" fn NT_drawShapeI(_: u8, _: i32, _: i32, _: i32, _: i32, _: i32) {}

#[no_mangle]
extern "C" fn NT_setParameterFromAudio(algorithm: u32, parameter: u32, value: i16) {
    assert_eq!(algorithm, 3);
    AUDIO_WRITES.with(|writes| writes.set(writes.get() + 1));
    let base = ACTIVE.with(Cell::get);
    let local = (parameter - NT_parameterOffset()) as usize;
    let is_model = matches!(parameter_layer(local as i32, MAX_LAYERS), Some((_, 0)));
    unsafe {
        if let Some(action) = REENTER_RANDOMIZE.with(Cell::take) {
            assert_eq!((*base).v.add(action).read(), 1);
            factory().parameter_changed.unwrap()(base, action as i32);
        }
        let def = *(*base).parameters.add(local);
        (*base)
            .v
            .add(local)
            .cast_mut()
            .write(value.clamp(def.min, def.max));
        if !is_model || !DEFER_MODEL_NOTIFICATION.with(Cell::get) {
            factory().parameter_changed.unwrap()(base, local as i32);
        }
    }
}

#[no_mangle]
extern "C" fn NT_updateParameterDefinition(algorithm: u32, local_parameter: u32) {
    assert_eq!(algorithm, 3);
    assert!(matches!(
        parameter_layer(local_parameter as i32, MAX_LAYERS),
        Some((_, LAYER_FIRST_CONTROL..))
    ));
    // Simulate a host that clamps the value on a definition change.
    let base = ACTIVE.with(Cell::get);
    unsafe {
        let current = (*base).v.add(local_parameter as usize).read();
        NT_setParameterFromAudio(algorithm, local_parameter + NT_parameterOffset(), current);
    }
}

#[no_mangle]
extern "C" fn NT_updateParameterPages(algorithm: u32) {
    assert_eq!(algorithm, 3);
    PAGE_UPDATES.with(|updates| updates.set(updates.get() + 1));
}

#[no_mangle]
extern "C" fn NT_audioWorkerSubmit(
    callback: Option<AudioWorker>,
    algorithm: u32,
    data: u32,
) -> bool {
    assert_eq!(algorithm, 3);
    if !ACCEPT_WORK.with(Cell::get) {
        return false;
    }
    WORK.with(|pending| {
        assert!(pending.get().is_none());
        pending.set(Some((callback.unwrap(), data)));
    });
    true
}

struct Host {
    _sram: Vec<u64>,
    dram: Vec<f32>,
    specs: [i32; 2],
    values: Vec<i16>,
    base: *mut NtAlgorithm,
}

impl Host {
    fn new(layers: i32) -> Self {
        let host = Self::uninitialized(layers);
        host.start_audio();
        host
    }

    fn uninitialized(layers: i32) -> Self {
        Self::with_specs([layers, DEFAULT_OUTPUT_BUFFERS as i32])
    }

    fn with_specs(specs: [i32; 2]) -> Self {
        let [layers, buffers] = specs;
        let mut req = NtAlgorithmRequirements {
            num_parameters: 0,
            sram: 0,
            dram: 0,
            dtc: 0,
            itc: 0,
        };
        unsafe { factory().calculate_requirements.unwrap()(&mut req, specs.as_ptr()) };
        assert_eq!(req.num_parameters as usize, model_index(layers as usize));
        assert_eq!(
            req.dram as usize,
            (((buffers + layers) as usize) * render::max_frames(48_000)) * 4 + MIX_TILE_FRAMES * 4
        );
        let mut sram = vec![0; (req.sram as usize).div_ceil(8)];
        let mut dram = vec![f32::NAN; req.dram as usize / 4];
        let mem = NtAlgorithmMemoryPtrs {
            sram: sram.as_mut_ptr().cast(),
            dram: dram.as_mut_ptr().cast(),
            dtc: ptr::null_mut(),
            itc: ptr::null_mut(),
        };
        let base = unsafe { factory().construct.unwrap()(&mem, &req, specs.as_ptr()) };
        assert!(!base.is_null());
        assert!(dram.iter().all(|&sample| sample == 0.0));
        let definitions =
            unsafe { core::slice::from_raw_parts((*base).parameters, req.num_parameters as usize) };
        let mut values: Vec<i16> = definitions.iter().map(|def| def.default).collect();
        unsafe { (*base).v = values.as_mut_ptr() };
        ACTIVE.with(|active| active.set(base));
        PAGE_UPDATES.with(|updates| updates.set(0));
        Self {
            _sram: sram,
            dram,
            specs,
            values,
            base,
        }
    }

    fn set(&mut self, parameter: usize, value: i16) {
        self.values[parameter] = value;
        self.notify(parameter);
    }

    fn start_audio(&self) {
        let mut buses = [0.0; 4 * LAST_BUS];
        unsafe { factory().step.unwrap()(self.base, buses.as_mut_ptr(), 1) };
        assert!(WORK.with(Cell::get).is_none());
    }

    fn notify(&self, parameter: usize) {
        unsafe { factory().parameter_changed.unwrap()(self.base, parameter as i32) };
    }

    fn page(&self, page: usize) -> (u8, u8, Vec<u8>) {
        unsafe {
            let page = *(*(*self.base).parameter_pages).pages.add(page);
            (
                page.group,
                page.num_params,
                core::slice::from_raw_parts(page.params, page.num_params as usize).to_vec(),
            )
        }
    }

    fn page_name(&self, page: usize) -> &CStr {
        unsafe { CStr::from_ptr((*(*(*self.base).parameter_pages).pages.add(page)).name) }
    }

    fn step(&mut self, trigger: [f32; 4]) -> [f32; 4] {
        let writes = AUDIO_WRITES.with(Cell::get);
        let page_updates = PAGE_UPDATES.with(Cell::get);
        let mut buses = [0.0; 4 * LAST_BUS];
        let input = (self.values[TRIGGER] as usize - 1) * 4;
        let output = (self.values[OUTPUT] as usize - 1) * 4;
        buses[input..input + 4].copy_from_slice(&trigger);
        unsafe { factory().step.unwrap()(self.base, buses.as_mut_ptr(), 1) };
        assert_eq!(AUDIO_WRITES.with(Cell::get), writes);
        assert_eq!(PAGE_UPDATES.with(Cell::get), page_updates);
        core::array::from_fn(|frame| buses[output + frame])
    }

    fn run_slice(&mut self) -> usize {
        let (callback, slot) = WORK.with(Cell::take).expect("queued render");
        unsafe { callback(self.base, slot) };
        slot as usize
    }

    fn finish(&mut self) -> (usize, usize) {
        let slot = self.run_slice();
        for slices in 1..256 {
            self.step([0.0; 4]);
            if WORK.with(Cell::get).is_none() {
                return (slot, slices);
            }
            assert_eq!(self.run_slice(), slot);
        }
        panic!("render did not finish");
    }

    fn sample(&self, slot: usize, frame: usize) -> f32 {
        let start: usize = (0..slot)
            .map(|index| ClapLab::dram_buffer_len_at(&self.specs, 48_000, index))
            .sum();
        self.dram[start + frame]
    }

    fn layer_slot(&self, layer: usize) -> usize {
        layer_slot(output_buffer_count(&self.specs).unwrap(), layer)
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if WORK.with(Cell::get).is_some() {
            self.run_slice();
        }
        ACTIVE.with(|active| active.set(ptr::null_mut()));
    }
}

#[test]
fn fresh_instances_use_the_captured_patch_and_saved_instances_keep_their_settings() {
    let startup = [
        [1, 0, 93, 0, 0, 6, 150, 23, 200, 1300, 150, 51, 435, 79],
        [2, 0, 54, 0, 0, 331, 124, -33, 288, 1430, 1350, 56, 450, 71],
        [3, 0, 53, 0, 0, 80, 2700, 83, 30, 10, 0, 0, 0, 0],
        [0, 0, 100, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0],
    ];
    for layers in MIN_LAYERS..=MAX_LAYERS {
        let host = Host::new(layers as i32);
        assert_eq!(&host.values[..LEGACY_GLOBALS], &[1, 13, 1, 0, 0, 0]);
        assert_eq!(host.values.len(), model_index(layers));
        for (layer, values) in host.values[GLOBALS..model_index(layers)]
            .chunks_exact(LAYER_FIELDS)
            .enumerate()
        {
            assert_eq!(values, &startup[layer.min(3)]);
        }
    }

    let mut restored = Host::uninitialized(3);
    // Replay the captured preset with 909 in the first slot and its own routing.
    let saved = [startup[1], startup[0], startup[2]];
    for (values, saved_layer) in restored.values[GLOBALS..model_index(3)]
        .chunks_exact_mut(LAYER_FIELDS)
        .zip(saved)
    {
        values.copy_from_slice(&saved_layer);
    }
    restored.values[..LEGACY_GLOBALS].copy_from_slice(&[5, 13, 0, 0, 0, 0]);
    let saved_values = restored.values.clone();
    restored.start_audio();
    assert_eq!(restored.values, saved_values);
    assert_eq!(restored.page_name(1), c"1-909 Clap");
}

#[test]
fn parameter_ordinals_survive_every_respecification() {
    let mut layouts = Vec::new();
    for layers in MIN_LAYERS..=MAX_LAYERS {
        for buffers in 2..=MAX_OUTPUT_BUFFERS {
            let mut host = Host::with_specs([layers as i32, buffers as i32]);
            for layer in 0..layers {
                host.values[model_index(layer)] = Model::Machine909 as i16;
                host.values[control_index(layer, 0)] = 411 + layer as i16;
                host.values[control_index(layer, 1)] = 81 + layer as i16;
                host.values[model_index(layer) + LAYER_RANDOMIZE] = 1;
            }
            host.values[RANDOMIZE_LAYERS] = 1;
            host.start_audio();
            assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
            assert_eq!(host.page_name(1), c"1-909 Clap");
            let mut slots = Vec::new();
            for layer in 0..layers {
                let base = model_index(layer);
                assert_eq!(host.values[base + LAYER_RANDOMIZE], 0);
                assert_eq!(host.values[control_index(layer, 0)], 411 + layer as i16);
                assert_eq!(host.values[control_index(layer, 1)], 81 + layer as i16);
                let (group, count, indices) = host.page(layer + 1);
                assert_eq!((group, count as usize), (1, LAYER_FIELDS));
                for (field, param) in indices.into_iter().enumerate() {
                    assert_eq!(
                        parameter_layer(i32::from(param), layers),
                        Some((layer, field))
                    );
                    slots.push((layer, field, param));
                }
                let mut prefix = [0; 8];
                let write_prefix = factory().parameter_ui_prefix.unwrap();
                assert_eq!(
                    unsafe {
                        write_prefix(
                            host.base,
                            control_index(layer, 0) as i32,
                            prefix.as_mut_ptr(),
                        )
                    },
                    4
                );
                assert_eq!(
                    unsafe { CStr::from_ptr(prefix.as_ptr()) }.to_bytes(),
                    LAYER_PREFIXES[layer]
                );
            }
            for prior in &layouts {
                let prior: &Vec<_> = prior;
                let common = prior.len().min(slots.len());
                assert_eq!(&prior[..common], &slots[..common]);
            }
            layouts.push(slots);
            let mut value_text = [0; 32];
            let parameter_string = factory().parameter_string.unwrap();
            assert_eq!(
                unsafe {
                    parameter_string(
                        host.base,
                        control_index(0, 0) as i32,
                        480,
                        value_text.as_mut_ptr(),
                    )
                },
                8
            );
            assert_eq!(unsafe { CStr::from_ptr(value_text.as_ptr()) }, c"48000 Hz");
        }
    }
}

#[test]
fn stack_randomization_resets_actions_and_constrains_reflections() {
    for layers in [1, 3, 6] {
        let mut host = Host::new(layers);
        let mut saw_reflection = false;
        let mut saw_full_stack = false;
        for run in 0..80 {
            REENTER_RANDOMIZE.with(|action| action.set(Some(RANDOMIZE_LAYERS)));
            DEFER_MODEL_NOTIFICATION.with(|defer| defer.set(run % 2 == 0));
            host.set(RANDOMIZE_LAYERS, 1);
            DEFER_MODEL_NOTIFICATION.with(|defer| defer.set(false));
            assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
            let writes = AUDIO_WRITES.with(Cell::get);
            host.notify(RANDOMIZE_LAYERS);
            assert_eq!(AUDIO_WRITES.with(Cell::get), writes);

            let mut claps = 0;
            let mut reflections = 0;
            let mut latest_end = 0.0_f32;
            let mut dominant = (0, i16::MAX);
            let mut previous = Model::Off;
            for layer in 0..layers as usize {
                let base = model_index(layer);
                let model = Model::from_value(host.values[base]);
                let level = host.values[base + LAYER_LEVEL];
                let raw = |slot| host.values[control_index(layer, slot)];
                assert_eq!(host.values[base + LAYER_SOLO], 0);
                assert_eq!(host.values[base + LAYER_MUTE], 0);
                if model.is_clap() {
                    assert_eq!(claps, layer);
                    if layer == 1 {
                        assert_ne!(model, previous);
                    }
                    assert!((45..=100).contains(&level));
                    let (last, decay_scale) = if model == Model::Analog {
                        (f32::from(raw(0) - 1), 1.0)
                    } else {
                        (3.0, 1.3)
                    };
                    latest_end = latest_end.max(
                        last * f32::from(raw(1)) / 10.0
                            + f32::from(raw(3)) / 10.0 * decay_scale * 0.375,
                    );
                    if level > dominant.0 || (level == dominant.0 && raw(4) < dominant.1) {
                        dominant = (level, raw(4));
                    }
                    claps += 1;
                } else if model == Model::Reflection {
                    assert_eq!(claps + reflections, layer);
                    assert!((10..=55).contains(&level));
                    assert!(f32::from(raw(0)) >= latest_end + 2.0);
                    assert!(raw(1) < dominant.1);
                    reflections += 1;
                }
                previous = model;
            }
            assert!((1..=4).contains(&claps));
            assert!(reflections <= 2);
            saw_reflection |= reflections > 0;
            saw_full_stack |= claps + reflections == 6;
        }
        assert_eq!(saw_reflection, layers > 1);
        assert_eq!(saw_full_stack, layers == 6);

        let base = model_index(0);
        let before = host.values[base..base + LAYER_FIRST_CONTROL].to_vec();
        REENTER_RANDOMIZE.with(|action| action.set(Some(base + LAYER_RANDOMIZE)));
        host.set(base + LAYER_RANDOMIZE, 1);
        assert_eq!(host.values[base..base + LAYER_FIRST_CONTROL], before);
    }
}

#[test]
fn worker_renders_the_three_prototype_voices_and_playback() {
    // Samples produced by renderVoice in ClapLab.html at 48 kHz with browser layer ID 1.
    let frames = [8, 147, 529, 930, 1345, 1403, 1610, 2200, 5361, 10000];
    let cases = [
        (
            Model::Analog,
            17160,
            [
                0.459753, 0.064524, 0.152593, -0.301066, -0.228808, -0.186999, -0.184842, 0.031457,
                0.024991, 0.000804,
            ],
        ),
        (
            Model::Machine909,
            12188,
            [
                0.013967, 0.017557, 0.478304, -0.098404, -0.435999, 0.538065, -0.005415, -0.169980,
                -0.000850, -0.001412,
            ],
        ),
        (
            Model::Reflection,
            3792,
            [
                0.0, 0.0, 0.0, 0.0, 0.000030, 0.103576, 0.172770, -0.041046, 0.0, 0.0,
            ],
        ),
    ];
    for (model, length, expected) in cases {
        let mut host = Host::new(1);
        host.set(model_index(0), Model::Off as i16);
        host.set(model_index(0), model as i16);
        assert_eq!(
            host.values[model_index(0) + LAYER_LEVEL],
            model.default_level()
        );
        ACCEPT_WORK.with(|accept| accept.set(false));
        assert_eq!(host.step([0.0; 4]), [0.0; 4]);
        assert!(WORK.with(Cell::get).is_none());
        ACCEPT_WORK.with(|accept| accept.set(true));
        host.step([0.0; 4]);
        let (slot, slices) = host.finish();
        assert!(slices > 1);
        let cached = host.layer_slot(0);
        for (frame, expected) in frames.into_iter().zip(expected) {
            let actual = host.sample(cached, frame);
            assert!(
                (actual - expected).abs() < 0.001,
                "{model:?}, frame {frame}: {actual} vs {expected}"
            );
        }
        assert_eq!(host.sample(cached, length - 1), 0.0);
        let initial = host.step([0.0, 0.0, 5.0, 5.0]);
        assert_eq!(
            initial,
            [
                0.0,
                0.0,
                host.sample(slot, 0) * playback::OUTPUT_VOLTS,
                host.sample(slot, 1) * playback::OUTPUT_VOLTS,
            ]
        );
        let held = host.step([5.0; 4]);
        for (frame, sample) in held.into_iter().enumerate() {
            assert_eq!(
                sample,
                host.sample(slot, frame + 2) * playback::OUTPUT_VOLTS
            );
        }
    }
}

#[test]
fn rendering_an_edit_keeps_the_old_hit_and_trims_the_new_mix() {
    let mut host = Host::new(3);
    host.step([0.0; 4]);
    let (old_slot, _) = host.finish();
    host.step([5.0; 4]);
    let old_sound = host.sample(old_slot, 5);
    host.set(model_index(1), Model::Machine909 as i16);
    host.set(model_index(2), Model::Analog as i16);
    host.set(GAIN, 120);

    let sounding = host.step([5.0; 4]);
    assert_eq!(sounding[1], old_sound * playback::OUTPUT_VOLTS);
    let (new_slot, _) = host.finish();
    assert_ne!(new_slot, old_slot);
    assert_eq!(host.sample(old_slot, 5), old_sound);
    let length = voice::natural_frames(
        &LayerPatch {
            model: Model::Analog,
            controls: core::array::from_fn(|slot| {
                let control = Model::Analog.controls()[slot];
                control.decode(control.initial)
            }),
        },
        48_000,
    );
    let peak = (0..length)
        .map(|frame| host.sample(new_slot, frame).abs())
        .fold(0.0_f32, f32::max);
    assert!((peak - 1.0).abs() < 0.00001);
}

#[test]
fn grouped_parameter_presets_round_trip_alongside_flat_presets() {
    preset_test_host::check_round_trip(|| Host::uninitialized(2), 2, None);
}
