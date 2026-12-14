//! Native firmware fixture for metadata, background rendering and audio playback.
extern crate std;

#[path = "../../layered-drums/preset_test_host.rs"]
mod preset_test_host;

use super::*;
use core::{cell::Cell, ptr};
use distingnt_sys::{
    AudioWorker, NtAlgorithm, NtAlgorithmMemoryPtrs, NtAlgorithmRequirements, NtFactory, NtGlobals,
};
use std::{string::String, vec, vec::Vec};

const RATE: u32 = 48_000;
const BLOCK: usize = 128;

std::thread_local! {
    static ACTIVE: Cell<*mut NtAlgorithm> = const { Cell::new(ptr::null_mut()) };
    static WORK: Cell<Option<(AudioWorker, u32)>> = const { Cell::new(None) };
    static ACCEPT_WORK: Cell<bool> = const { Cell::new(true) };
    static CYCLES: Cell<u32> = const { Cell::new(u32::MAX - 20) };
    static SLICE_TICK: Cell<u32> = const { Cell::new(13) };
    static REENTER: Cell<Option<usize>> = const { Cell::new(None) };
    static REENTRANCES: Cell<usize> = const { Cell::new(0) };
    static DRAW_LABELS: std::cell::RefCell<Vec<String>> = const { std::cell::RefCell::new(Vec::new()) };
    #[cfg(feature = "profiling")]
    static PROFILE_PACKETS: std::cell::RefCell<Vec<Vec<u8>>> = const { std::cell::RefCell::new(Vec::new()) };
}

#[cfg(feature = "profiling")]
#[no_mangle]
unsafe extern "C" fn NT_sendMidiSysEx(destination: u32, data: *const u8, count: u32, end: bool) {
    assert_eq!(destination, DESTINATION_USB);
    assert!(end);
    let message = core::slice::from_raw_parts(data, count as usize);
    PROFILE_PACKETS.with_borrow_mut(|packets| packets.push(message.to_vec()));
}

fn factory() -> &'static NtFactory {
    unsafe { &*(pluginEntry(SELECTOR_FACTORY_INFO, 0) as *const NtFactory) }
}

#[no_mangle]
extern "C" fn rust_nt_globals() -> *const NtGlobals {
    static GLOBALS: NtGlobals = NtGlobals {
        sample_rate: RATE,
        max_frames_per_step: BLOCK as u32,
        work_buffer: ptr::null_mut(),
        work_buffer_size_bytes: 0,
        stream_size_bytes: 0,
        stream_buffer_size_bytes: 0,
    };
    &GLOBALS
}

#[no_mangle]
extern "C" fn NT_getCpuCycleCount() -> u32 {
    CYCLES.with(|cycles| {
        let current = cycles.get();
        cycles.set(current.wrapping_add(SLICE_TICK.with(Cell::get)));
        current
    })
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
    let text = std::format!("{value}");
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
unsafe extern "C" fn NT_drawText(_: i32, _: i32, text: *const c_char, _: i32, _: u8, _: u8) {
    DRAW_LABELS
        .with_borrow_mut(|labels| labels.push(CStr::from_ptr(text).to_str().unwrap().into()));
}

#[no_mangle]
extern "C" fn NT_drawShapeI(_: u8, _: i32, _: i32, _: i32, _: i32, _: i32) {}

#[no_mangle]
extern "C" fn NT_setParameterFromAudio(algorithm: u32, parameter: u32, value: i16) {
    assert_eq!(algorithm, 3);
    let base = ACTIVE.with(Cell::get);
    let local = (parameter - NT_parameterOffset()) as usize;
    unsafe {
        if let Some(action) = REENTER.with(Cell::take) {
            REENTRANCES.with(|count| count.set(count.get() + 1));
            factory().parameter_changed.unwrap()(base, action as i32);
        }
        let def = *(*base).parameters.add(local);
        (*base)
            .v
            .add(local)
            .cast_mut()
            .write(value.clamp(def.min, def.max));
        factory().parameter_changed.unwrap()(base, local as i32);
    }
}

#[no_mangle]
extern "C" fn NT_updateParameterDefinition(algorithm: u32, local: u32) {
    let base = ACTIVE.with(Cell::get);
    let value = unsafe { (*base).v.add(local as usize).read() };
    NT_setParameterFromAudio(algorithm, local + NT_parameterOffset(), value);
}

#[no_mangle]
extern "C" fn NT_updateParameterPages(algorithm: u32) {
    assert_eq!(algorithm, 3);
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
    WORK.with(|work| {
        assert!(work.get().is_none());
        work.set(Some((callback.unwrap(), data)));
    });
    true
}

struct Host {
    _sram: Vec<u64>,
    dram: Vec<f32>,
    values: Vec<i16>,
    specs: [i32; 2],
    base: *mut NtAlgorithm,
}

impl Host {
    fn new(specs: [i32; 2]) -> Self {
        let mut req = NtAlgorithmRequirements {
            num_parameters: 0,
            sram: 0,
            dram: 0,
            dtc: 0,
            itc: 0,
        };
        unsafe { factory().calculate_requirements.unwrap()(&mut req, specs.as_ptr()) };
        assert_eq!(req.num_parameters as usize, layer_base(specs[0] as usize));
        let buffer_count = HatLab::dram_buffer_count(&specs);
        let expected: usize = (0..buffer_count)
            .map(|slot| HatLab::dram_buffer_len_at(&specs, RATE, slot))
            .sum();
        assert_eq!(req.dram as usize, expected * 4);
        let mut sram = vec![0; (req.sram as usize).div_ceil(8)];
        let mut dram = vec![f32::NAN; expected];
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
        let mut values: Vec<_> = definitions.iter().map(|def| def.default).collect();
        unsafe { (*base).v = values.as_mut_ptr() };
        ACTIVE.with(|active| active.set(base));
        Self {
            _sram: sram,
            dram,
            values,
            specs,
            base,
        }
    }

    fn start_audio(&self) {
        // These tests start the render queue separately from parameter setup.
        let accept = ACCEPT_WORK.with(|flag| flag.replace(false));
        let mut buses = [0.0; 4 * LAST_BUS];
        unsafe { factory().step.unwrap()(self.base, buses.as_mut_ptr(), 1) };
        ACCEPT_WORK.with(|flag| flag.set(accept));
        assert!(WORK.with(Cell::get).is_none());
    }

    fn notify(&self, parameter: usize) {
        unsafe { factory().parameter_changed.unwrap()(self.base, parameter as i32) };
    }

    fn set(&mut self, parameter: usize, value: i16) {
        self.values[parameter] = value;
        self.notify(parameter);
    }

    fn step(&self, closed: &[usize], open: &[usize]) -> [f32; BLOCK] {
        self.step_with_closed_voltage(closed, 5.0, open)
    }

    fn step_with_closed_voltage(
        &self,
        closed: &[usize],
        voltage: f32,
        open: &[usize],
    ) -> [f32; BLOCK] {
        let mut waveform = [0.0; BLOCK];
        for &frame in closed {
            waveform[frame] = voltage;
        }
        self.step_with_closed_samples(&waveform, open)
    }

    fn step_with_closed_samples(&self, waveform: &[f32; BLOCK], open: &[usize]) -> [f32; BLOCK] {
        let mut buses = [0.0; BLOCK * LAST_BUS];
        buses[..BLOCK].copy_from_slice(waveform);
        for &frame in open {
            buses[BLOCK + frame] = 5.0;
        }
        unsafe { factory().step.unwrap()(self.base, buses.as_mut_ptr(), (BLOCK / 4) as i32) };
        core::array::from_fn(|frame| buses[12 * BLOCK + frame])
    }

    fn finish(&self) -> Vec<usize> {
        let mut slots = Vec::new();
        for _ in 0..10_000 {
            self.step(&[], &[]);
            let Some((callback, slot)) = WORK.with(Cell::take) else {
                return slots;
            };
            if slots.last() != Some(&(slot as usize)) {
                slots.push(slot as usize);
            }
            unsafe { callback(self.base, slot) };
        }
        panic!("background render did not finish");
    }

    fn page(&self, index: usize) -> (&CStr, u8, &[u8]) {
        unsafe {
            let page = &*(*(*self.base).parameter_pages).pages.add(index);
            (
                CStr::from_ptr(page.name),
                page.group,
                core::slice::from_raw_parts(page.params, page.num_params as usize),
            )
        }
    }

    fn prefix(&self, index: usize) -> String {
        let mut out = [0; 16];
        unsafe {
            factory().parameter_ui_prefix.unwrap()(self.base, index as i32, out.as_mut_ptr())
        };
        unsafe { CStr::from_ptr(out.as_ptr()) }
            .to_str()
            .unwrap()
            .into()
    }

    fn range(&self, slot: usize) -> core::ops::Range<usize> {
        let start = (0..slot)
            .map(|index| HatLab::dram_buffer_len_at(&self.specs, RATE, index))
            .sum::<usize>();
        start..start + HatLab::dram_buffer_len_at(&self.specs, RATE, slot)
    }

    fn wave(&self, slot: usize) -> &[f32] {
        &self.dram[self.range(slot)]
    }

    fn label(&self) -> String {
        DRAW_LABELS.with_borrow_mut(Vec::clear);
        unsafe { factory().draw.unwrap()(self.base) };
        DRAW_LABELS.with_borrow(|labels| labels.last().unwrap().clone())
    }
}

impl Drop for Host {
    fn drop(&mut self) {
        if let Some((callback, slot)) = WORK.with(Cell::take) {
            unsafe { callback(self.base, slot) };
        }
        ACTIVE.with(|active| active.set(ptr::null_mut()));
    }
}

#[test]
fn new_instances_match_the_captured_patch_and_keep_routing_defaults() {
    assert_eq!(factory().guid.to_le_bytes(), *b"AThl");
    assert_eq!(unsafe { CStr::from_ptr(factory().name) }, c"Hat Lab");
    assert_eq!(HatLab::SPECIFICATIONS[0].min, 2);
    assert!(HatLab::configuration(&[1, 6]).is_none());
    for layers in [2, 3, 8] {
        let host = Host::new([layers, 6]);
        host.start_audio();
        assert_eq!(host.page(0).0, c"Hat Lab");
        assert_eq!(
            &host.values[..LEGACY_GLOBALS],
            &[1, 2, 13, 1, 0, 29, 115, 500, 0]
        );
        assert_eq!(
            &host.values[layer_base(0)..layer_base(1)],
            &[3, 0, 41, 0, 0, 1950, 89, 445, 282, 7750, 126]
        );
        assert_eq!(
            &host.values[layer_base(1)..layer_base(2)],
            &[3, 0, 32, 0, 0, 1720, 244, 460, 123, 6550, 89]
        );
        assert_eq!(host.page(1).0, c"1-FM Metal");
        assert_eq!(host.page(2).0, c"2-FM Metal");
        if layers >= 3 {
            assert_eq!(
                &host.values[layer_base(2)..layer_base(2) + LAYER_FIRST_CONTROL + 3],
                &[9, 0, 28, 0, 0, 6660, 350, 99]
            );
            assert_eq!(host.page(3).0, c"3-Violet Noise");
        } else {
            assert_eq!(host.values.len(), layer_base(2));
        }
        for layer in 3..layers as usize {
            assert_eq!(host.values[layer_base(layer)], Model::Off as i16);
        }
    }
}

#[test]
fn specifications_keep_ordinals_and_layer_pages_expand_after_restore() {
    for layers in 2..=8 {
        for buffers in [2, 6, 10] {
            let mut host = Host::new([layers, buffers]);
            assert_eq!(&host.values[..3], &[1, 2, 13]);
            let model = layer_base(layers as usize - 1);
            host.values[model] = Model::Pink as i16;
            host.values[model + LAYER_FIRST_CONTROL] = 10430;
            host.values[model + LAYER_RANDOMIZE] = 1;
            host.values[RANDOMIZE_LAYERS] = 1;
            host.start_audio();
            assert_eq!(host.values[model], Model::Pink as i16);
            assert_eq!(host.values[model + LAYER_FIRST_CONTROL], 10430);
            assert_eq!(host.values[model + LAYER_RANDOMIZE], 0);
            assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
            for layer in 0..layers as usize {
                let (_, group, indices) = host.page(layer + 1);
                assert_eq!(group, 1);
                assert_eq!(indices[0] as usize, GLOBALS + layer * LAYER_FIELDS);
                assert_eq!(
                    host.prefix(indices[0] as usize),
                    std::format!("L{}: ", layer + 1)
                );
            }
            assert_eq!(host.prefix(OPEN_DECAY), "");
            host.set(model, Model::Off as i16);
            assert_eq!(host.page(layers as usize).2.len(), 1);
            host.set(model, Model::Fm as i16);
            assert_eq!(host.page(layers as usize).2.len(), LAYER_FIELDS);
            assert_eq!(host.page(layers as usize).0.to_bytes()[2..], *b"FM Metal");
        }
    }
}

#[test]
fn rendering_retries_and_keeps_each_articulation_cache_independent() {
    let mut host = Host::new([2, 2]);
    host.start_audio();
    SLICE_TICK.with(|tick| tick.set(600_000));
    ACCEPT_WORK.with(|accept| accept.set(false));
    host.step(&[], &[]);
    assert!(WORK.with(Cell::get).is_none());
    ACCEPT_WORK.with(|accept| accept.set(true));
    host.step(&[], &[]);
    let (callback, slot) = WORK.with(Cell::take).unwrap();
    assert_eq!(slot, 0);
    unsafe { callback(host.base, slot) };
    ACCEPT_WORK.with(|accept| accept.set(false));
    host.step(&[], &[]);
    assert!(WORK.with(Cell::get).is_none());
    ACCEPT_WORK.with(|accept| accept.set(true));
    assert_eq!(host.finish(), [0, 2]);
    SLICE_TICK.with(|tick| tick.set(13));
    assert_ne!(host.wave(0)[2048], host.wave(2)[2048]);

    let closed_len = Articulation::Closed.frames(RATE);
    let cache_slot = 4;
    let marker = 0.1234;
    let cache_start = host.range(cache_slot).start;
    // A marker at a known zero sample reveals any unnecessary layer synthesis.
    host.dram[cache_start] = marker;
    host.dram[cache_start + closed_len] = marker;
    host.set(layer_base(0) + LAYER_LEVEL, 67);
    assert_eq!(host.finish(), [1, 3]);
    assert_eq!(host.wave(cache_slot)[0], marker);
    assert_eq!(host.wave(cache_slot)[closed_len], marker);
    assert!(host.wave(1)[0] > 0.0 && host.wave(3)[0] > 0.0);
    host.set(OPEN_DECAY, 350);
    assert_eq!(host.finish(), [2]);
    assert_eq!(host.wave(cache_slot)[0], marker);
    assert_eq!(host.wave(cache_slot)[closed_len], 0.0);
}

#[test]
fn a_render_keeps_an_open_hit_on_its_original_mix_until_it_ends() {
    let mut host = Host::new([2, 2]);
    assert_eq!(host.finish(), [0, 2]);
    host.step(&[], &[0]);
    host.set(OPEN_DECAY, 350);

    let during = host.step(&[], &[]);
    let (callback, slot) = WORK.with(Cell::take).unwrap();
    assert_eq!(slot, 3);
    unsafe { callback(host.base, slot) };
    let after = host.step(&[], &[0]);
    assert!(WORK.with(Cell::get).is_none());

    let original = host.wave(2);
    let edited = host.wave(3);
    assert_ne!(original[1024], edited[1024]);
    let scale = playback::OUTPUT_VOLTS;
    for (i, (during, after)) in during.into_iter().zip(after).enumerate() {
        assert!((during - scale * original[i + BLOCK]).abs() < 0.00001);
        assert!((after - scale * (original[i + 2 * BLOCK] + edited[i])).abs() < 0.00001);
    }
}

#[test]
#[cfg(feature = "profiling")]
fn development_telemetry_counts_closed_edges_and_reports_callback_timing() {
    let host = Host::new([2, 2]);
    host.finish();
    for block in 0..400 {
        if (80..=120).contains(&block) {
            let mut sustained_gate = [5.0; BLOCK];
            if block == 80 {
                sustained_gate[0] = 0.0;
            }
            if block == 120 {
                sustained_gate[0] = 0.111;
            }
            host.step_with_closed_samples(&sustained_gate, &[]);
        } else {
            let pulse = if block % 40 == 0 { &[1][..] } else { &[] };
            let voltage = if block == 160 { 0.65 } else { 5.0 };
            host.step_with_closed_voltage(pulse, voltage, &[]);
        }
    }
    PROFILE_PACKETS.with_borrow(|packets| {
        assert_eq!(packets.len(), 9);
        let diagnostics = &packets[0];
        assert_eq!(diagnostics.len(), 108);
        assert_eq!(&diagnostics[..6], b"\xf0\x7dHHD\x02");
        let decode = |index: usize| {
            let start = 8 + 5 * index;
            diagnostics[start..start + 5]
                .iter()
                .enumerate()
                .fold(0, |value, (shift, digit)| {
                    value | u32::from(*digit) << (7 * shift)
                })
        };
        assert_eq!(decode(3), RATE);
        assert_eq!(decode(4), BLOCK as u32);
        assert_eq!(decode(6), 40 * BLOCK as u32);
        assert_eq!(decode(7), 80 * BLOCK as u32);
        assert_eq!(decode(10), 9);
        assert_eq!(decode(12), 9);
        assert_eq!(decode(8), 0);
        assert_eq!(decode(18), 1);
        assert_eq!(decode(19), 0);
        assert!(packets[1..8]
            .iter()
            .all(|packet| packet.starts_with(b"\xf0\x7dNTP\x01")));
        assert_eq!(
            &packets[5..8]
                .iter()
                .map(|packet| packet[6])
                .collect::<Vec<_>>(),
            &[2, 2, 2]
        );
        let voltage = &packets[8];
        assert_eq!(&voltage[..6], b"\xf0\x7dHVD\x02");
        assert_eq!(voltage.len(), 103);
        let read = |field: usize| {
            let start = 23 + 5 * field;
            voltage[start..start + 5]
                .iter()
                .enumerate()
                .fold(0, |value, (shift, digit)| {
                    value | u32::from(*digit) << (7 * shift)
                })
        };
        assert_eq!(read(4), 5000);
        assert_eq!(read(8), 80 * BLOCK as u32);
        assert_eq!(read(9), 40 * BLOCK as u32);
        assert_eq!(read(12), 650);
        assert_eq!(read(13), read(10) - 1);
        assert_eq!(read(14), 0);
        assert_eq!(read(15), 0);
    });
}

#[test]
fn closed_hits_choke_all_open_tails_and_select_the_scope() {
    let host = Host::new([2, 2]);
    assert_eq!(host.finish(), [0, 2]);
    assert_eq!(host.label(), "Closed 500 ms");
    let opened = host.step(&[], &[0, 64]);
    assert_eq!(host.label(), "Open 1000 ms");
    let open = host.wave(2);
    let closed = host.wave(0);
    let scale = playback::OUTPUT_VOLTS;
    for (i, actual) in opened.into_iter().enumerate() {
        let expected = scale * (open[i] + i.checked_sub(64).map_or(0.0, |age| open[age]));
        assert!((actual - expected).abs() < 0.00001);
    }
    let choke_frames = (RATE * 6 / 1000) as usize;
    for offset in [0, BLOCK, 2 * BLOCK] {
        // Simultaneous trigger edges play the closed hat and choke the open tails.
        let edges = if offset == 0 { &[0][..] } else { &[] };
        let played = host.step(edges, edges);
        for (i, actual) in played.into_iter().enumerate() {
            let age = offset + i;
            let fade = choke_frames.saturating_sub(age) as f32 / choke_frames as f32;
            let expected = scale * (closed[age] + fade * (open[age + BLOCK] + open[age + 64]));
            assert!(
                (actual - expected).abs() < 0.00001,
                "age {age}: {actual} vs {expected}"
            );
        }
        assert_eq!(host.label(), "Closed 500 ms");
    }
}

#[test]
fn all_models_render_finite_tapered_waves_with_the_new_duration_limit() {
    for rate in [32_000, RATE, 192_000] {
        let mut scratch = vec![0.0; voice::scratch_frames(rate)];
        for value in 1..MODEL_NAMES.len() {
            let model = Model::from_value(value as i16);
            let mut patch = LayerPatch {
                model,
                ..LayerPatch::OFF
            };
            for (control, decoded) in model.controls().iter().zip(&mut patch.controls) {
                *decoded = control.decode(control.range[1]);
            }
            for (art, decay, limit) in [
                (Articulation::Closed, 220, 434),
                (Articulation::Open, 500, 980),
            ] {
                let mut voice =
                    voice::Voice::new(patch, art, decay, rate, 7, &mut scratch).unwrap();
                assert_eq!(voice.len, (rate as usize * limit).div_ceil(1_000));
                while !voice.prepared() {}
                let mut wave = vec![f32::NAN; voice.len];
                for (index, chunk) in wave.chunks_mut(257).enumerate() {
                    voice.render(chunk, index * 257, &mut scratch);
                }
                assert!(
                    wave.iter().all(|sample| sample.is_finite()),
                    "{model:?} {art:?} at {rate}"
                );
                assert!(
                    wave.iter().any(|sample| sample.abs() > 0.001),
                    "{model:?} {art:?} at {rate}"
                );
                assert_eq!(wave[0], 0.0);
                assert_eq!(*wave.last().unwrap(), 0.0);
            }
        }
    }
}

#[test]
fn randomize_resets_once_and_keeps_the_primary_metal_and_noise_roles() {
    let mut host = Host::new([8, 2]);
    host.start_audio();
    let layer_action = layer_base(0) + LAYER_RANDOMIZE;
    let level = host.values[layer_base(0) + LAYER_LEVEL];
    let model = host.values[layer_base(0)];
    REENTER.with(|action| action.set(Some(layer_action)));
    host.set(layer_action, 1);
    assert_eq!(REENTRANCES.with(Cell::get), 1);
    assert_eq!(host.values[layer_action], 0);
    assert_eq!(host.values[layer_base(0) + LAYER_LEVEL], level);
    assert_eq!(host.values[layer_base(0)], model);
    let controls = host.values.clone();
    host.notify(layer_action);
    assert_eq!(host.values, controls);

    host.set(layer_base(1) + LAYER_SOLO, 1);
    host.set(layer_base(2) + LAYER_MUTE, 1);
    REENTER.with(|action| action.set(Some(RANDOMIZE_LAYERS)));
    host.set(RANDOMIZE_LAYERS, 1);
    assert_eq!(REENTRANCES.with(Cell::get), 2);
    assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
    assert!(Model::METALS.contains(&Model::from_value(host.values[layer_base(0)])));
    assert!(Model::NOISES.contains(&Model::from_value(host.values[layer_base(1)])));
    assert_eq!(host.values[layer_base(1) + LAYER_SOLO], 0);
    assert_eq!(host.values[layer_base(2) + LAYER_MUTE], 0);
}

#[test]
fn grouped_parameter_presets_round_trip_alongside_flat_presets() {
    preset_test_host::check_round_trip(|| Host::new([2, 2]), 2, None);
}

#[test]
fn midi_open_hat_uses_velocity_and_silent_closed_cv_still_chokes() {
    let mut host = Host::new([2, 2]);
    assert_eq!(host.finish(), [0, 2]);
    let controls = TRIGGER_CONTROLS;
    let open_note = controls.midi_open_trigger().unwrap();
    let grayed = |index| preset_test_host::gray_state(index).unwrap().1;
    assert!(grayed(open_note));
    host.set(CLOSED_TRIGGER, 0);
    assert!(!grayed(controls.cv_level()));
    host.set(OPEN_TRIGGER, 0);
    assert!(grayed(controls.cv_level()));
    host.set(CLOSED_TRIGGER, 1);
    host.set(OPEN_TRIGGER, 2);

    host.set(controls.midi_channel(), 2);
    assert!(!grayed(open_note));
    let midi = factory().midi_message.unwrap();
    let note = host.values[open_note] as u8;
    unsafe { midi(host.base, 0x90, note, 64) };
    assert_eq!(host.step(&[], &[]), [0.0; BLOCK]);
    unsafe { midi(host.base, 0x91, note, 64) };
    let open = host.wave(2);
    let scale = playback::OUTPUT_VOLTS * (64.0 / 127.0);
    assert_eq!(
        host.step(&[], &[]),
        core::array::from_fn(|frame| open[frame] * scale)
    );
    assert_eq!(host.label(), "Open 1000 ms");

    host.set(controls.cv_level(), 0);
    let choked = host.step(&[0], &[]);
    let fade_frames = RATE as usize * 6 / 1000;
    let fade_scale = (1.0 / fade_frames as f32) * scale;
    for (frame, sample) in choked.into_iter().enumerate() {
        let expected = host.wave(2)[BLOCK + frame] * (fade_frames - frame) as f32 * fade_scale;
        assert!((sample - expected).abs() < 1.0e-6);
    }
    assert_eq!(host.label(), "Closed 500 ms");
    for _ in 0..3 {
        host.step(&[], &[]);
    }
    assert_eq!(host.step(&[], &[]), [0.0; BLOCK]);

    host.set(controls.cv_level(), 50);
    assert_eq!(
        host.step(&[], &[0]),
        core::array::from_fn(|frame| host.wave(2)[frame] * (playback::OUTPUT_VOLTS * 0.5))
    );
    host.set(controls.midi_trigger(), i16::from(note));
    unsafe { midi(host.base, 0x91, note, 127) };
    assert_eq!(host.label(), "Closed 500 ms");
    assert!(WORK.with(Cell::get).is_none());
}
