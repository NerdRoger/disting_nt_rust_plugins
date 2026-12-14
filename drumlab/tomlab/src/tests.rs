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
            (((buffers + layers) as usize) * render::max_frames(48_000)) * 4
                + MIX_TILE_FRAMES.max(voice::delay_scratch_frames(48_000)) * 4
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
        let randomizing = self.values[RANDOMIZE_LAYERS] == 1
            || (0..self.specs[0] as usize)
                .any(|layer| self.values[model_index(layer) + LAYER_RANDOMIZE] == 1);
        let writes = AUDIO_WRITES.with(Cell::get);
        let page_updates = PAGE_UPDATES.with(Cell::get);
        let mut buses = [0.0; 4 * LAST_BUS];
        let input = (self.values[TRIGGER] as usize - 1) * 4;
        let output = (self.values[OUTPUT] as usize - 1) * 4;
        buses[input..input + 4].copy_from_slice(&trigger);
        unsafe { factory().step.unwrap()(self.base, buses.as_mut_ptr(), 1) };
        if !randomizing {
            assert_eq!(AUDIO_WRITES.with(Cell::get), writes);
            assert_eq!(PAGE_UPDATES.with(Cell::get), page_updates);
        }
        core::array::from_fn(|frame| buses[output + frame])
    }

    fn run_slice(&mut self) -> usize {
        let (callback, slot) = WORK.with(Cell::take).expect("queued render");
        let writes = AUDIO_WRITES.with(Cell::get);
        let page_updates = PAGE_UPDATES.with(Cell::get);
        unsafe { callback(self.base, slot) };
        assert_eq!(AUDIO_WRITES.with(Cell::get), writes);
        assert_eq!(PAGE_UPDATES.with(Cell::get), page_updates);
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
            .map(|index| TomLab::dram_buffer_len_at(&self.specs, 48_000, index))
            .sum();
        self.dram[start + frame]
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
fn factory_layers_and_ordinals_follow_the_configured_count() {
    for count in 1..=6 {
        for buffers in [2, 6, 10] {
            let host = Host::with_specs([count, buffers]);
            host.start_audio();
            assert_eq!(
                &host.values[..LEGACY_GLOBALS],
                &[1, 13, 1, 0, CUTOFF_OFF, 0, -41, 0]
            );
            let (_, _, globals) = host.page(0);
            let names = [
                c"Trigger",
                c"CV Level",
                c"MIDI Channel",
                c"MIDI Trigger",
                c"MIDI Velocity",
                c"Output",
                c"Output Mode",
                c"Tune",
                c"Low Pass",
                c"Master Drive",
                c"Master Gain",
                c"Randomize Layers",
            ];
            assert_eq!(globals.len(), names.len());
            for (index, name) in globals.into_iter().zip(names) {
                let parameter = unsafe { &*(*host.base).parameters.add(usize::from(index)) };
                assert_eq!(unsafe { CStr::from_ptr(parameter.name) }, name);
            }
            assert_eq!(host.values.len(), model_index(count as usize));
            for layer in 0..count as usize {
                let (model, level, controls) =
                    INITIAL_LAYERS
                        .get(layer)
                        .copied()
                        .unwrap_or((Model::Off, 100, &[]));
                let base = model_index(layer);
                assert_eq!(host.values[base], model as i16);
                assert_eq!(host.values[base + LAYER_LEVEL], level);
                assert_eq!(
                    &host.values[control_index(layer, 0)..][..controls.len()],
                    controls
                );
                let (group, _, indices) = host.page(layer + 1);
                assert_eq!(group, 1);
                let visible = if model == Model::Off {
                    1
                } else {
                    LAYER_FIRST_CONTROL + controls.len()
                };
                assert_eq!(indices, &layer_page_indices(layer)[..visible]);
                assert_eq!(
                    host.page_name(layer + 1),
                    CStr::from_bytes_until_nul(&LAYER_PAGE_NAME_STORAGE[layer][model as usize])
                        .unwrap()
                );
                let prefix_callback = factory().parameter_ui_prefix.unwrap();
                let mut prefix = [0; 8];
                assert_eq!(
                    unsafe { prefix_callback(host.base, base as i32, prefix.as_mut_ptr()) },
                    4
                );
                assert_eq!(
                    unsafe { CStr::from_ptr(prefix.as_ptr()) }.to_bytes(),
                    LAYER_PREFIXES[layer]
                );
            }
            let mut prefix = [0; 8];
            let prefix_callback = factory().parameter_ui_prefix.unwrap();
            for parameter in [TUNE, host.values.len()] {
                assert_eq!(
                    unsafe { prefix_callback(host.base, parameter as i32, prefix.as_mut_ptr()) },
                    0
                );
            }
        }
    }
}

#[test]
fn respecification_preserves_restored_values_and_clears_stale_actions() {
    let mut values = {
        let mut host = Host::new(2);
        host.set(model_index(0), Model::TwoHead as i16);
        host.set(control_index(0, 4), -35);
        host.set(TUNE, 5);
        host.set(TRIGGER_CONTROLS.midi_channel(), 7);
        host.set(TRIGGER_CONTROLS.midi_trigger(), 43);
        host.set(TRIGGER_CONTROLS.cv_level(), 61);
        host.set(TRIGGER_CONTROLS.midi_velocity(), 0);
        host.values[..model_index(2)].to_vec()
    };
    values[RANDOMIZE_LAYERS] = 1;
    values[model_index(0) + LAYER_RANDOMIZE] = 1;
    let mut larger = Host::uninitialized(6);
    larger.values[..values.len()].copy_from_slice(&values);
    larger.start_audio();
    assert_eq!(larger.values[RANDOMIZE_LAYERS], 0);
    assert_eq!(larger.values[model_index(0) + LAYER_RANDOMIZE], 0);
    assert_eq!(larger.values[control_index(0, 4)], -35);
    assert_eq!(larger.values[TUNE], 5);
    assert_eq!(&larger.values[8..12], &[43, 7, 61, 0]);
    assert_eq!(larger.values[model_index(1)], Model::ModalDrum as i16);
}

#[test]
fn feeling_lucky_limits_models_levels_and_tuned_pitch() {
    for layers in 1..=MAX_LAYERS {
        let mut seed = 0x65f4_96d2;
        let mut counts = [false; MAX_LAYERS];
        for _ in 0..160 {
            let (stack, count) = roll_stack(&mut seed, layers);
            counts[count - 1] = true;
            assert!((1..=layers).contains(&count));
            let mut seen = 0u16;
            let mut previous_level = 100;
            for &(model, level) in &stack[..count] {
                assert_ne!(model, Model::Off);
                let mask = 1 << model as u16;
                assert_eq!(seen & mask, 0);
                seen |= mask;
                assert!(level <= previous_level);
                assert!((if model.quiet_layer() {
                    10..=30
                } else {
                    0..=100
                })
                .contains(&level));
                previous_level = level;
            }
            assert!(stack[count..].iter().all(|&(model, _)| model == Model::Off));
        }
        assert!(counts[..layers].iter().all(|&seen| seen));
    }

    for tune in [-12.0, 0.0, 12.0] {
        let scale = pitch_scale(tune);
        let mut seed = 0x3bd5_773a;
        let mut high_rolls = 0;
        for _ in 0..500 {
            let mut controls = [0; CONTROLS];
            models::roll_controls(Model::TwoHead, scale, &mut seed, &mut controls);
            let batter = controls[0] as f32 * 0.1 * scale;
            let bottom = batter * pitch_scale(controls[4] as f32 * 0.1);
            let limit = if batter > 220.001 {
                high_rolls += 1;
                300.001
            } else {
                220.001
            };
            assert!(batter <= limit && bottom <= limit);
            assert!(controls[2] <= 7);
            assert!((-70..=70).contains(&controls[4]));
            assert!(controls[10] <= 40);
        }
        if tune == -12.0 {
            assert_eq!(high_rolls, 0);
        } else {
            assert!((25..=75).contains(&high_rolls));
        }
    }
}

#[test]
fn randomize_actions_reset_and_ignore_nested_notifications() {
    let mut host = Host::new(6);
    host.set(TUNE, 7);
    host.set(model_index(0) + LAYER_MUTE, 1);
    host.set(model_index(1) + LAYER_SOLO, 1);
    let original = host.values.clone();
    host.set(RANDOMIZE_LAYERS, 1);
    host.notify(RANDOMIZE_LAYERS);
    assert_eq!(host.values[RANDOMIZE_LAYERS], 1);
    assert_eq!(&host.values[GLOBALS..], &original[GLOBALS..]);
    assert!(WORK.with(Cell::get).is_none());
    ACCEPT_WORK.with(|flag| flag.set(false));
    host.step([0.0; 4]);
    assert_eq!(host.values[RANDOMIZE_LAYERS], 1);
    assert!(WORK.with(Cell::get).is_none());
    ACCEPT_WORK.with(|flag| flag.set(true));
    host.step([0.0; 4]);
    host.set(model_index(0) + LAYER_RANDOMIZE, 1);
    assert_eq!(host.values[model_index(0) + LAYER_RANDOMIZE], 0);
    DEFER_MODEL_NOTIFICATION.with(|flag| flag.set(true));
    REENTER_RANDOMIZE.with(|reenter| reenter.set(Some(RANDOMIZE_LAYERS)));
    host.finish();
    DEFER_MODEL_NOTIFICATION.with(|flag| flag.set(false));
    assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
    assert_eq!(host.values[TUNE], 7);
    assert_ne!(host.values[model_index(0)], Model::Off as i16);
    for layer in 0..6 {
        assert_eq!(host.values[model_index(layer) + LAYER_SOLO], 0);
        assert_eq!(host.values[model_index(layer) + LAYER_MUTE], 0);
    }
    let previous = host.values.clone();
    host.notify(RANDOMIZE_LAYERS);
    assert_eq!(host.values, previous);
    host.set(model_index(0) + LAYER_RANDOMIZE, 1);
    assert_eq!(host.values[model_index(0) + LAYER_RANDOMIZE], 1);
    host.step([0.0; 4]);
    host.finish();
    assert_eq!(host.values[model_index(0) + LAYER_RANDOMIZE], 0);
    assert_eq!(host.values[model_index(0)], previous[model_index(0)]);
    assert_eq!(
        host.values[model_index(0) + LAYER_LEVEL],
        previous[model_index(0) + LAYER_LEVEL]
    );
}

#[test]
fn randomize_retries_a_stale_render_and_publishes_the_committed_patch() {
    let mut host = Host::new(2);
    host.step([0.0; 4]);
    let (original_slot, _) = host.finish();
    let original_sample = host.sample(original_slot, 1000);

    host.set(RANDOMIZE_LAYERS, 1);
    host.step([0.0; 4]);
    host.run_slice();
    assert_eq!(host.values[model_index(0)], Model::Wavefold as i16);
    host.set(TUNE, 12);
    host.step([0.0; 4]);
    let (randomized_slot, _) = host.finish();
    assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
    assert_eq!(host.values[TUNE], 12);
    assert_eq!(host.sample(original_slot, 1000), original_sample);
    assert_ne!(original_slot, randomized_slot);
    let rendered = vec![32, 101, 1000, 5000]
        .into_iter()
        .map(|frame| host.sample(randomized_slot, frame))
        .collect::<Vec<_>>();

    // Trigger an ordinary rebuild with the same final settings. The random worker's
    // output must be the waveform for the values committed to the host.
    host.notify(TUNE);
    host.step([0.0; 4]);
    let (rebuilt_slot, _) = host.finish();
    for (frame, from_random_worker) in [32, 101, 1000, 5000].into_iter().zip(rendered) {
        assert_eq!(host.sample(rebuilt_slot, frame), from_random_worker);
    }
}

#[test]
fn capped_mix_fades_to_zero_even_with_the_output_filter_on() {
    let mut host = Host::new(2);
    host.set(CUTOFF, 0);
    host.step([0.0; 4]);
    let (slot, slices) = host.finish();
    assert!(slices > 1);
    assert!(host.sample(slot, 24_000).abs() > 0.001);
    assert!(host.sample(slot, 47_998).abs() < 0.000001);
    assert_eq!(host.sample(slot, 47_999), 0.0);
    assert_eq!(host.step([0.0, 5.0, 0.0, 0.0])[0], 0.0);
    let old = host.sample(slot, 1000);
    host.set(TUNE, 12);
    host.step([0.0; 4]);
    let (second, _) = host.finish();
    assert_ne!(slot, second);
    assert!((host.sample(second, 1000) - old).abs() > 0.001);
    assert_eq!(host.sample(slot, 1000), old);
    assert_eq!(host.sample(second, 47_999), 0.0);
}

#[test]
fn model_defaults_match_browser_reference_samples() {
    let frames = [24, 99, 377, 1090, 4100, 7350];
    // Rendered by MusicLab's TomLab.html at 48 kHz before mix processing.
    let expected = [
        (
            Model::TwoHead,
            [
                0.3613145, 0.7149518, 0.7223361, -0.2683618, -0.0148967, -0.1749543,
            ],
        ),
        (
            Model::PitchSweep,
            [
                0.4468927, 0.5588722, 0.5977514, 0.0105874, -0.3292074, -0.1418461,
            ],
        ),
        (
            Model::Resonator,
            [
                -1.7597666, 0.6088633, -0.7994783, -0.1235005, 0.6776486, 0.3708438,
            ],
        ),
        (
            Model::Fm,
            [
                0.6540135, 0.7116083, 0.5875937, 0.7670691, -0.1003191, 0.0319019,
            ],
        ),
        (
            Model::HardSync,
            [
                0.6677779, 0.744885, -0.0420186, 0.626832, -0.0343827, 0.0535134,
            ],
        ),
        (
            Model::Wavefold,
            [
                0.3235936, 0.3916135, 0.4275977, 0.5835777, -0.1227433, 0.0047839,
            ],
        ),
        (
            Model::BitLogic,
            [
                -0.1465643, 0.3367256, 0.6479484, 0.2223623, 0.2425873, -0.0760349,
            ],
        ),
        (
            Model::SpectralPulse,
            [
                0.281143, 0.8575502, 0.2229135, -0.0150934, 0.6511526, 0.329351,
            ],
        ),
        (
            Model::ModalDrum,
            [
                0.5980089, 0.7402608, 0.0949549, -0.2359882, 0.3595231, 0.211344,
            ],
        ),
        (
            Model::NoiseSweep,
            [-0.6202453, -0.789974, 0.3485697, 0.1155075, 0.0006435, 0.0],
        ),
        (
            Model::DelayDrum,
            [
                -0.417788, -0.4915342, -0.1654282, 0.017921, -0.1061357, 0.0089829,
            ],
        ),
        (
            Model::RingMod,
            [
                0.7224138, -0.6149552, 0.5012133, 0.3578163, -0.3587458, -0.1233336,
            ],
        ),
    ];
    let mut scratch = vec![0.0; voice::delay_scratch_frames(48_000)];
    for (model, reference) in expected {
        let mut patch = LayerPatch::OFF;
        patch.model = model;
        for (value, control) in patch.controls.iter_mut().zip(model.controls()) {
            *value = control.decode(control.initial);
        }
        let length = voice::natural_frames(&patch, 48_000).min(48_000);
        let mut samples = vec![0.0; length];
        let mut voice = voice::Voice::new(&patch, 48_000, length, &mut scratch).unwrap();
        for chunk in samples.chunks_mut(256) {
            voice.render(&patch, chunk, &mut scratch);
        }
        for (frame, target) in frames.into_iter().zip(reference) {
            if let Some(&sample) = samples.get(frame) {
                assert!(
                    (sample - target).abs() < 0.012,
                    "{model:?} frame {frame}: {sample} != {target}"
                );
            }
        }
        assert_eq!(samples[length - 1], 0.0);
    }
}

#[test]
fn longest_delay_loop_fits_preallocated_scratch_at_every_sample_rate() {
    let model = Model::DelayDrum;
    let mut patch = LayerPatch::OFF;
    patch.model = model;
    for (value, control) in patch.controls.iter_mut().zip(model.controls()) {
        *value = control.decode(control.initial);
    }
    patch.controls[0] = 32.5;
    patch.controls[1] = 1000.0;
    patch.controls[2] = 250.0;
    for rate in [32_000, 44_100, 48_000, 96_000, 192_000] {
        let mut scratch = vec![f32::NAN; voice::delay_scratch_frames(rate)];
        let mut samples = vec![0.0; rate as usize];
        let mut voice = voice::Voice::new(&patch, rate, samples.len(), &mut scratch).unwrap();
        for chunk in samples.chunks_mut(256) {
            voice.render(&patch, chunk, &mut scratch);
        }
        assert!(samples.iter().all(|value| value.is_finite()));
        assert!(samples[rate as usize / 10..rate as usize / 2]
            .iter()
            .any(|&value| value.abs() > 0.00001));
        assert_eq!(samples.last(), Some(&0.0));
    }
}

#[test]
fn grouped_parameter_presets_round_trip_alongside_flat_presets() {
    preset_test_host::check_round_trip(|| Host::uninitialized(3), 3, None);
}
