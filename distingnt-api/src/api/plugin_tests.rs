//! Independent framework tests; this module simulates the external C++ host.
extern crate std;
use super::super::metadata::{Definition, EnumStrings};
use super::*;
use std::{
    alloc::{alloc, dealloc},
    cell::Cell,
};

#[derive(Clone, Copy)]
enum Mode {
    Valid,
    MissingParameter,
    BadPage,
    BadState,
    BadRegion,
    TooManyParameters,
    NoParameters,
    UninitializedState,
    UninitializedRegion,
}
std::thread_local! { static MODE: Cell<Mode> = const { Cell::new(Mode::Valid) }; }
std::thread_local! {
    static STATIC_BYTES: Cell<u32> = const { Cell::new(16) };
    static STATIC_CALLS: Cell<usize> = const { Cell::new(0) };
    static STATIC_ZEROED: Cell<bool> = const { Cell::new(false) };
}

struct Example;
impl Plugin for Example {
    type State = u32;
    type Region = u32;
    type StateMemory = Sram;
    type ExtraRegions = ();
    const GUID: u32 = 1;
    const NAME: &'static CStr = c"Framework test";
    const DESCRIPTION: &'static CStr = c"";
    const TAGS: u32 = TAG_UTILITY;
    const SPECIFICATIONS: &'static [Specification] = &[];
    const INITIALIZATION_IN_DRAM: bool = true;
    const STATIC_INITIALIZATION: bool = true;
    fn calculate_static_requirements() -> StaticRequirements {
        StaticRequirements {
            dram: STATIC_BYTES.with(Cell::get),
        }
    }
    fn initialise(memory: StaticMemory<'_>) {
        STATIC_CALLS.with(|calls| calls.set(calls.get() + 1));
        STATIC_ZEROED.with(|zeroed| zeroed.set(memory.dram.iter().all(|&byte| byte == 0)));
        for (index, byte) in memory.dram.iter_mut().enumerate() {
            *byte = index as u8 ^ 0x5a;
        }
    }
    fn configuration(_: &[i32]) -> Option<Configuration> {
        if MODE.with(|mode| matches!(mode.get(), Mode::NoParameters)) {
            return Some(Configuration {
                parameters: 0,
                pages: 0,
                page_indices: 0,
                regions: 0,
            });
        }
        Some(Configuration {
            parameters: if MODE.with(|mode| matches!(mode.get(), Mode::TooManyParameters)) {
                257
            } else {
                1
            },
            pages: 1,
            page_indices: 1,
            regions: 2,
        })
    }
    fn initialize_state(
        destination: &mut RegionInitializer<'_, u32>,
        _: &[i32],
        _: u32,
    ) -> Option<()> {
        if MODE.with(|mode| matches!(mode.get(), Mode::UninitializedState)) {
            return Some(());
        }
        if MODE.with(|mode| matches!(mode.get(), Mode::BadState)) {
            return None;
        }
        destination.set(123);
        Some(())
    }
    fn initialize_region(
        destination: &mut RegionInitializer<'_, u32>,
        _: &[i32],
        index: usize,
    ) -> Option<()> {
        if MODE.with(|mode| matches!(mode.get(), Mode::UninitializedRegion)) {
            return Some(());
        }
        if index == 1 && MODE.with(|mode| matches!(mode.get(), Mode::BadRegion)) {
            return None;
        }
        destination.set(index as u32);
        Some(())
    }
    fn metadata(_: &[i32], metadata: &mut Metadata<'_>) -> Option<()> {
        if MODE.with(|mode| matches!(mode.get(), Mode::NoParameters)) {
            return Some(());
        }
        if MODE.with(|mode| matches!(mode.get(), Mode::MissingParameter)) {
            return Some(());
        }
        metadata.set_parameter(
            0,
            Definition::new(c"Value", 0, 10, 0, UNIT_NONE, SCALING_NONE, None)?,
        )?;
        metadata.add_page(
            c"Test",
            1,
            if MODE.with(|mode| matches!(mode.get(), Mode::BadPage)) {
                &[1]
            } else {
                &[0]
            },
        )
    }
}
type Bridge = Registration<Example, 0>;

std::thread_local! {
    static SYSEX_MESSAGES: std::cell::RefCell<std::vec::Vec<std::vec::Vec<u8>>> = const {
        std::cell::RefCell::new(std::vec::Vec::new())
    };
}

/// Generic probe exercises every factory endpoint without plugin-specific logic.
struct AllCallbacks<const ENABLED: bool>;
impl<const ENABLED: bool> Plugin for AllCallbacks<ENABLED> {
    type State = [u8; 8];
    type Region = ();
    type StateMemory = Sram;
    type ExtraRegions = ();
    const GUID: u32 = 2;
    const NAME: &'static CStr = c"All callbacks";
    const DESCRIPTION: &'static CStr = c"";
    const TAGS: u32 = 0;
    const SPECIFICATIONS: &'static [Specification] = &[];
    const CUSTOM_UI: u32 = if ENABLED { POT_L } else { 0 };
    const PRESETS: bool = ENABLED;
    const PARAMETER_PRESETS: bool = ENABLED;
    const PARAMETER_TEXT: bool = ENABLED;
    const MIDI: bool = ENABLED;
    const MIDI_SYSEX: bool = ENABLED;
    const STRING_PARAMETERS: bool = ENABLED;
    const AUDIO_WORKER_STACK_SIZE: u32 = if ENABLED { 1024 } else { 0 };
    const STATIC_INITIALIZATION: bool = ENABLED;
    fn configuration(_: &[i32]) -> Option<Configuration> {
        Some(Configuration {
            parameters: 3,
            pages: 0,
            page_indices: 0,
            regions: 0,
        })
    }
    fn initialize_state(
        destination: &mut RegionInitializer<'_, Self::State>,
        _: &[i32],
        _: u32,
    ) -> Option<()> {
        destination.fill(0xa5);
        Some(())
    }
    fn initialize_region(
        destination: &mut RegionInitializer<'_, ()>,
        _: &[i32],
        _: usize,
    ) -> Option<()> {
        destination.set(());
        Some(())
    }
    fn metadata(_: &[i32], metadata: &mut Metadata<'_>) -> Option<()> {
        for index in 0..3 {
            metadata.set_parameter(
                index,
                Definition::new(c"Text", 0, 0, 0, UNIT_STRING, SCALING_NONE, None)?,
            )?;
        }
        Some(())
    }
    fn serialise_parameters(
        context: &mut Context<'_, Self::State, (), ParameterPreset>,
        writer: &mut JsonWriter<'_>,
    ) {
        if let Some(mut params) = context.preset_parameters() {
            assert_eq!(params.parameter_count(), 10);
            let first_plugin = params.parameter_offset();
            assert!(params.write_parameter(writer, 0));
            assert!(params.write_parameter(writer, first_plugin));
            assert!(!params.write_parameter(writer, 10));
        }
    }
    fn deserialise_parameters(
        context: &mut Context<'_, Self::State, (), ParameterPreset>,
        reader: &mut JsonReader<'_>,
    ) -> bool {
        let Some(mut params) = context.preset_parameters() else {
            return false;
        };
        let first_plugin = params.parameter_offset();
        assert!(!params.read_parameter(reader, 10));
        params.read_parameter(reader, 0) && params.read_parameter(reader, first_plugin)
    }
    fn has_custom_ui(context: &mut Context<'_, Self::State, (), ReadOnly>) -> u32 {
        if context.state()[0] == 0 {
            0
        } else {
            POT_L | POT_R
        }
    }
    fn midi_sysex(bytes: &[u8]) {
        SYSEX_MESSAGES.with(|messages| messages.borrow_mut().push(bytes.to_vec()));
    }
    fn string_parameter_buffer<'a>(
        context: &'a mut Context<'_, Self::State, (), ReadOnly>,
        p: i32,
    ) -> Option<&'a mut [u8]> {
        match p {
            0 => Some(context.state_mut()),
            1 => Some(&mut context.state_mut()[..0]),
            _ => None,
        }
    }
}
#[test]
fn all_twenty_header_endpoints_are_available_and_optional_hooks_can_be_disabled() {
    fn availability(factory: &NtFactory) -> [bool; 20] {
        [
            factory.calculate_static_requirements.is_some(),
            factory.initialise.is_some(),
            factory.calculate_requirements.is_some(),
            factory.construct.is_some(),
            factory.parameter_changed.is_some(),
            factory.step.is_some(),
            factory.draw.is_some(),
            factory.midi_realtime.is_some(),
            factory.midi_message.is_some(),
            factory.has_custom_ui.is_some(),
            factory.custom_ui.is_some(),
            factory.setup_ui.is_some(),
            factory.serialise.is_some(),
            factory.deserialise.is_some(),
            factory.midi_sysex.is_some(),
            factory.parameter_ui_prefix.is_some(),
            factory.parameter_string.is_some(),
            factory.string_parameter_buffer.is_some(),
            factory.serialise_parameters.is_some(),
            factory.deserialise_parameters.is_some(),
        ]
    }
    assert_eq!(
        availability(&Registration::<AllCallbacks<true>, 0>::FACTORY),
        [true; 20]
    );
    assert_eq!(
        availability(&Registration::<AllCallbacks<false>, 0>::FACTORY),
        [
            false, false, true, true, true, true, true, false, false, false, false, false, false,
            false, false, false, false, false, false, false
        ]
    );
}
#[derive(Default)]
struct PresetIo {
    indices: std::vec::Vec<u32>,
    fail_at: Option<u32>,
    object: bool,
    remaining: usize,
    ended: bool,
}

#[no_mangle]
extern "C" fn NT_getSlot(_: *mut NtSlot, index: u32) -> bool {
    index == 3
}

#[no_mangle]
extern "C" fn rust_nt_slot_num_parameters(_: *const NtSlot) -> u32 {
    10
}

#[no_mangle]
unsafe extern "C" fn rust_nt_slot_serialise_parameter(
    _: *const NtSlot,
    stream: *mut NtJsonStream,
    index: u32,
) {
    unsafe { &mut *stream.cast::<PresetIo>() }
        .indices
        .push(index);
}

#[no_mangle]
unsafe extern "C" fn rust_nt_slot_deserialise_parameter(
    _: *mut NtSlot,
    parse: *mut NtJsonParse,
    index: u32,
) -> bool {
    let input = unsafe { &mut *parse.cast::<PresetIo>() };
    input.indices.push(index);
    input.fail_at != Some(index)
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_begin_array(parse: *mut NtJsonParse) -> bool {
    !unsafe { &*parse.cast::<PresetIo>() }.object
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_begin_object(parse: *mut NtJsonParse) -> bool {
    unsafe { &*parse.cast::<PresetIo>() }.object
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_more(parse: *mut NtJsonParse) -> bool {
    let input = unsafe { &mut *parse.cast::<PresetIo>() };
    input.ended = input.remaining == 0;
    !input.ended
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_skip_value(parse: *mut NtJsonParse) -> bool {
    let input = unsafe { &mut *parse.cast::<PresetIo>() };
    let Some(remaining) = input.remaining.checked_sub(1) else {
        return false;
    };
    input.remaining = remaining;
    true
}

#[test]
fn parameter_preset_callbacks_forward_system_and_plugin_indices_and_report_failure() {
    let _host = super::super::tests::Host::new();
    let allocation = Allocation::for_plugin::<AllCallbacks<true>>();
    let base = allocation.construct_plugin::<AllCallbacks<true>>();
    let factory = &Registration::<AllCallbacks<true>, 0>::FACTORY;
    let mut output = PresetIo::default();
    unsafe { factory.serialise_parameters.unwrap()(base, (&mut output as *mut PresetIo).cast()) };
    assert_eq!(output.indices, [0, 7]);

    for fail_at in [None, Some(7)] {
        let mut input = PresetIo {
            fail_at,
            ..PresetIo::default()
        };
        let restored = unsafe {
            factory.deserialise_parameters.unwrap()(base, (&mut input as *mut PresetIo).cast())
        };
        assert_eq!(restored, fail_at.is_none());
        assert_eq!(input.indices, [0, 7]);
    }
}

#[test]
fn json_reader_forwards_container_iteration_and_value_skipping() {
    for object in [false, true] {
        let mut input = PresetIo {
            object,
            remaining: 2,
            ..PresetIo::default()
        };
        let mut reader = unsafe { JsonReader::new((&mut input as *mut PresetIo).cast()) };
        assert_eq!(reader.begin_array(), !object);
        assert_eq!(reader.begin_object(), object);
        assert!(reader.more());
        assert!(reader.skip_value());
        assert!(reader.more());
        assert!(reader.skip_value());
        assert!(!reader.more());
        assert!(!reader.skip_value());
        assert!(input.ended);
    }
}

#[test]
fn sysex_forwards_exact_factory_wide_bytes_and_handles_empty_or_null_input() {
    SYSEX_MESSAGES.with(|messages| messages.borrow_mut().clear());
    let callback = Registration::<AllCallbacks<true>, 0>::FACTORY
        .midi_sysex
        .unwrap();
    let bytes = [0xf0, 0x7d, 0, 0x7f, 0xf7];
    unsafe {
        callback(bytes.as_ptr(), bytes.len() as u32);
        callback(ptr::null(), 0);
        callback(ptr::null(), 1);
    }
    SYSEX_MESSAGES.with(|messages| assert_eq!(*messages.borrow(), [bytes.to_vec(), std::vec![]]));
}

#[test]
fn editable_strings_are_bounded_terminated_and_host_edits_reach_plugin_state() {
    let allocation = Allocation::for_plugin::<AllCallbacks<true>>();
    let base = allocation.construct_plugin::<AllCallbacks<true>>();
    assert!(!base.is_null());
    let factory = &Registration::<AllCallbacks<true>, 0>::FACTORY;
    let callback = factory.string_parameter_buffer.unwrap();
    let mut output = ptr::null_mut();
    unsafe {
        assert_eq!(callback(base, 0, &mut output), 8);
        assert!(!output.is_null());
        assert_eq!(
            slice::from_raw_parts(output.cast::<u8>(), 8),
            &[0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0xa5, 0]
        );
        // Simulate synchronous host edits, including a byte that is invalid UTF-8.
        *output = 0xffu8 as c_char;
        *output.add(1) = 0;
    }
    {
        let context = unsafe { Context::<[u8; 8], (), ReadOnly>::admit(base) };
        assert_eq!(&context.state()[..2], &[0xff, 0]);
    }
    for parameter in [-1, 1, 2, 3, i32::MAX] {
        unsafe {
            assert_eq!(callback(base, parameter, &mut output), 0);
        }
        assert!(output.is_null());
    }
    unsafe {
        assert_eq!(callback(base, 0, ptr::null_mut()), 0);
    }
}

#[test]
fn custom_ui_mask_can_depend_on_instance_state_but_stays_within_declared_controls() {
    let allocation = Allocation::for_plugin::<AllCallbacks<true>>();
    let base = allocation.construct_plugin::<AllCallbacks<true>>();
    let callback = Registration::<AllCallbacks<true>, 0>::FACTORY
        .has_custom_ui
        .unwrap();
    unsafe {
        assert_eq!(callback(base), POT_L);
    }
    {
        let mut context = unsafe { Context::<[u8; 8], (), ReadOnly>::admit(base) };
        context.state_mut()[0] = 0;
    }
    unsafe {
        assert_eq!(callback(base), 0);
    }
}

#[test]
fn static_factory_callbacks_admit_only_the_requested_zeroed_memory() {
    STATIC_BYTES.with(|bytes| bytes.set(16));
    STATIC_CALLS.with(|calls| calls.set(0));
    let mut req = NtStaticRequirements { dram: 999 };
    let mut bytes = [0xa5; 18];
    let mut memory = NtStaticMemoryPtrs {
        dram: unsafe { bytes.as_mut_ptr().add(1) },
    };
    unsafe {
        (Bridge::FACTORY.calculate_static_requirements.unwrap())(&mut req);
        (Bridge::FACTORY.initialise.unwrap())(&mut memory, &req);
    }
    assert_eq!(req.dram, 16);
    assert_eq!(STATIC_CALLS.with(Cell::get), 1);
    assert!(STATIC_ZEROED.with(Cell::get));
    assert_eq!((bytes[0], bytes[17]), (0xa5, 0xa5));
    for index in 0..16 {
        assert_eq!(bytes[index + 1], index as u8 ^ 0x5a);
    }
}

#[test]
fn static_initialise_handles_empty_allocations_and_rejects_null_nonempty_memory() {
    STATIC_CALLS.with(|calls| calls.set(0));
    STATIC_BYTES.with(|bytes| bytes.set(0));
    let mut req = NtStaticRequirements { dram: 999 };
    let mut memory = NtStaticMemoryPtrs {
        dram: ptr::null_mut(),
    };
    unsafe {
        (Bridge::FACTORY.calculate_static_requirements.unwrap())(&mut req);
        (Bridge::FACTORY.initialise.unwrap())(&mut memory, &req);
    }
    assert_eq!(req.dram, 0);
    assert_eq!(STATIC_CALLS.with(Cell::get), 1);
    STATIC_BYTES.with(|bytes| bytes.set(16));
    unsafe {
        (Bridge::FACTORY.calculate_static_requirements.unwrap())(&mut req);
        (Bridge::FACTORY.initialise.unwrap())(&mut memory, &req);
    }
    assert_eq!(STATIC_CALLS.with(Cell::get), 1);
}

#[test]
fn zero_parameters_accept_a_null_host_value_pointer() {
    let mut allocation = Allocation::new();
    MODE.with(|mode| mode.set(Mode::NoParameters));
    unsafe {
        Bridge::calculate_requirements(&mut allocation.req, ptr::null());
    }
    let base = allocation.construct();
    assert!(!base.is_null());
    assert!(unsafe { (*base).v }.is_null());
    let mut context = unsafe { Context::<u32, u32, Audio>::admit(base) };
    let data = context.processing();
    assert!(data.parameters.is_empty() && data.regions.is_empty());
    assert_eq!(*data.state, 123);
}

#[test]
fn text_callbacks_cannot_report_out_of_buffer_lengths() {
    for bad in [-1, 16, i32::MAX] {
        let mut bytes = [1; 16];
        assert_eq!(finish_text(&mut bytes, bad), 0);
        assert_eq!(bytes[0], 0);
    }
    let mut bytes = [1; 16];
    assert_eq!(finish_text(&mut bytes, 15), 15);
    assert_eq!(bytes[15], 0);
}

#[no_mangle]
unsafe extern "C" fn rust_nt_globals() -> *const NtGlobals {
    static GLOBALS: NtGlobals = NtGlobals {
        sample_rate: 48000,
        max_frames_per_step: 128,
        work_buffer: ptr::null_mut(),
        work_buffer_size_bytes: 0,
        stream_size_bytes: 0,
        stream_buffer_size_bytes: 0,
    };
    &GLOBALS
}

struct Allocation {
    raw: *mut u8,
    layout: Layout,
    req: NtAlgorithmRequirements,
}
impl Allocation {
    fn new() -> Self {
        Self::for_plugin::<Example>()
    }
    fn for_plugin<P: Plugin>() -> Self {
        MODE.with(|mode| mode.set(Mode::Valid));
        let mut req = NtAlgorithmRequirements {
            num_parameters: 0,
            sram: 0,
            dram: 0,
            dtc: 0,
            itc: 0,
        };
        // SAFETY: this is the native host fixture, supplying the exact callback ABI.
        unsafe {
            Registration::<P, 0>::calculate_requirements(&mut req, ptr::null());
        }
        let layout = Layout::from_size_align(
            req.sram as usize + Registration::<P, 0>::alignment(&[]).unwrap(),
            Registration::<P, 0>::alignment(&[]).unwrap(),
        )
        .unwrap();
        let raw = unsafe { alloc(layout) };
        assert!(!raw.is_null());
        unsafe {
            ptr::write_bytes(raw, 0xa5, layout.size());
        }
        Self { raw, layout, req }
    }
    fn construct(&self) -> *mut NtAlgorithm {
        self.construct_plugin::<Example>()
    }
    fn construct_plugin<P: Plugin>(&self) -> *mut NtAlgorithm {
        let mem = NtAlgorithmMemoryPtrs {
            sram: self.raw,
            dram: ptr::null_mut(),
            dtc: ptr::null_mut(),
            itc: ptr::null_mut(),
        };
        unsafe { (Registration::<P, 0>::FACTORY.construct.unwrap())(&mem, &self.req, ptr::null()) }
    }
}
impl Drop for Allocation {
    fn drop(&mut self) {
        unsafe {
            dealloc(self.raw, self.layout);
        }
        MODE.with(|mode| mode.set(Mode::Valid));
    }
}

#[test]
fn poisoned_host_storage_is_initialized_and_metadata_is_owned() {
    let allocation = Allocation::new();
    let base = allocation.construct();
    assert!(!base.is_null());
    let values = [7i16];
    unsafe {
        (*base).v = values.as_ptr();
    }
    let mut context = unsafe { Context::<u32, u32, Audio>::admit(base) };
    assert_eq!(*context.state(), 123);
    assert_eq!(context.regions(), &[0, 1]);
    assert_eq!(context.read_parameters().value(0), Some(7));
    {
        let data = context.processing();
        *data.state = 321;
        data.regions[1] = 99;
        assert_eq!(data.parameters.value(0), Some(7));
        assert_eq!(data.parameters.len(), 1);
    }
    assert_eq!(*context.state(), 321);
    assert_eq!(context.regions(), &[0, 99]);
    unsafe {
        let pages = &*(*base).parameter_pages;
        assert_eq!(pages.num_pages, 1);
        assert_eq!(CStr::from_ptr((*pages.pages).name), c"Test");
        assert_eq!(*(*pages.pages).params, 0);
    }
    assert_eq!(
        (allocation.req.dram, allocation.req.dtc, allocation.req.itc),
        (0, 0, 0)
    );
}

#[test]
fn allocation_regions_are_aligned_disjoint_and_within_the_requirement() {
    let config = Example::configuration(&[]).unwrap();
    let layout = InstanceLayout::new::<u32, u32, Sram>(config).unwrap();
    let regions = [
        (
            0,
            core::mem::size_of::<Storage<u32, Sram>>(),
            core::mem::align_of::<Storage<u32, Sram>>(),
        ),
        (
            layout.parameters,
            core::mem::size_of::<NtParameter>() * config.parameters,
            core::mem::align_of::<NtParameter>(),
        ),
        (
            layout.pages,
            core::mem::size_of::<NtParameterPage>() * config.pages,
            core::mem::align_of::<NtParameterPage>(),
        ),
        (layout.indices, config.page_indices, 1),
        (
            layout.regions,
            core::mem::size_of::<u32>() * config.regions,
            core::mem::align_of::<u32>(),
        ),
    ];
    let mut end = 0;
    for (start, size, align) in regions {
        assert!(start >= end);
        assert_eq!(start % align, 0);
        end = start + size;
    }
    assert_eq!(end, layout.allocation.size());
    for config in [
        Configuration {
            parameters: 257,
            ..config
        },
        Configuration {
            regions: usize::MAX,
            ..config
        },
    ] {
        assert!(InstanceLayout::new::<u32, u32, Sram>(config).is_none());
    }
}

#[test]
fn mismatched_counts_short_and_misaligned_allocations_fail_before_writing() {
    let mut allocation = Allocation::new();
    allocation.req.num_parameters += 1;
    assert!(allocation.construct().is_null());
    allocation.req.num_parameters -= 1;
    allocation.req.sram -= 1;
    assert!(allocation.construct().is_null());
    allocation.req.sram += 1;
    let mut mem = NtAlgorithmMemoryPtrs {
        sram: unsafe { allocation.raw.add(1) },
        dram: ptr::null_mut(),
        dtc: ptr::null_mut(),
        itc: ptr::null_mut(),
    };
    assert!(unsafe { Bridge::construct(&mem, &allocation.req, ptr::null()) }.is_null());
    mem.sram = ptr::null_mut();
    assert!(unsafe { Bridge::construct(&mem, &allocation.req, ptr::null()) }.is_null());
    assert!(
        unsafe { slice::from_raw_parts(allocation.raw, allocation.layout.size()) }
            .iter()
            .all(|&byte| byte == 0xa5)
    );
}

#[test]
fn failed_safe_plugin_initialization_is_never_published() {
    for mode in [
        Mode::MissingParameter,
        Mode::BadPage,
        Mode::BadState,
        Mode::UninitializedState,
        Mode::UninitializedRegion,
        Mode::BadRegion,
        Mode::TooManyParameters,
    ] {
        let allocation = Allocation::new();
        MODE.with(|current| current.set(mode));
        assert!(allocation.construct().is_null());
    }
}

#[test]
fn metadata_rejects_holes_bad_indices_and_capacity_overruns() {
    let mut parameters = [MaybeUninit::uninit(); 2];
    let mut pages = [MaybeUninit::uninit(); 1];
    let mut indices = [MaybeUninit::uninit(); 2];
    let mut metadata = Metadata {
        parameters: &mut parameters,
        pages: &mut pages,
        indices: &mut indices,
        initialized: [0; 8],
        initialized_count: 0,
        page_count: 0,
        used: 0,
    };
    let definition = Definition::new(c"Test", 0, 1, 0, UNIT_NONE, SCALING_NONE, None).unwrap();
    assert!(metadata.set_parameter(2, definition).is_none());
    metadata.set_parameter(0, definition).unwrap();
    metadata.set_parameter(0, definition).unwrap();
    assert!(metadata.finish().is_none());
    metadata.set_parameter(1, definition).unwrap();
    assert!(metadata.add_page(c"Bad", 0, &[2]).is_none());
    assert!(metadata.add_page(c"Empty", 0, &[]).is_none());
    assert!(metadata.add_page(c"Too long", 0, &[0; 256]).is_none());
    assert!(metadata
        .add_page(c"Too many indices", 0, &[0, 1, 0])
        .is_none());
    metadata.add_page(c"Valid", 1, &[0, 1]).unwrap();
    assert_eq!(metadata.finish(), Some(1));
    assert!(metadata.add_page(c"Extra page", 1, &[0]).is_none());
}

#[test]
fn definition_construction_validates_scalar_bounds_enum_capacity_and_io_ranges() {
    static ENUMS: EnumStrings<2> = EnumStrings::new([c"No", c"Yes"]);
    assert!(Definition::new(c"Bad default", 0, 1, 2, UNIT_NONE, 0, None).is_none());
    assert!(Definition::new(c"Bad scaling", 0, 1, 0, UNIT_NONE, 4, None).is_none());
    assert!(Definition::new(c"No table", 0, 1, 0, UNIT_ENUM, 0, None).is_none());
    assert!(Definition::new(c"Short table", 0, 2, 0, UNIT_ENUM, 0, Some(ENUMS.table())).is_none());
    assert!(Definition::new(
        c"Negative enum",
        -1,
        1,
        0,
        UNIT_ENUM,
        0,
        Some(ENUMS.table())
    )
    .is_none());
    assert!(Definition::new(c"Bad bus", 0, 65, 0, UNIT_CV_OUTPUT, 0, None).is_none());
    assert!(Definition::new(c"Good table", 0, 1, 0, UNIT_ENUM, 0, Some(ENUMS.table())).is_some());
    assert_eq!(
        core::mem::size_of::<Definition>(),
        core::mem::size_of::<NtParameter>()
    );
}

#[test]
fn direct_initializer_writes_all_fields_without_touching_guards() {
    #[derive(Clone, Copy, Debug, PartialEq)]
    struct Fields {
        flag: bool,
        count: u32,
        values: [f32; 3],
    }
    #[repr(C)]
    struct Guarded {
        before: u64,
        state: MaybeUninit<Fields>,
        after: u64,
    }
    let mut memory = Guarded {
        before: 0xa5a5a5a5,
        state: MaybeUninit::uninit(),
        after: 0x5a5a5a5a,
    };
    let mut destination = unsafe { RegionInitializer::new(memory.state.as_mut_ptr()) };
    assert!(!destination.initialized);
    crate::initialize_region!(
        &mut destination,
        Fields {
            flag: true,
            count: 42,
            values: [1.0, 2.0, 3.0]
        }
    );
    assert!(destination.initialized);
    let actual = unsafe { memory.state.assume_init() };
    assert_eq!(
        actual,
        Fields {
            flag: true,
            count: 42,
            values: [1.0, 2.0, 3.0]
        }
    );
    assert_eq!((memory.before, memory.after), (0xa5a5a5a5, 0x5a5a5a5a));
}

#[test]
fn direct_initializer_supports_packed_state_fields() {
    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    struct Packed {
        first: u8,
        second: u32,
    }
    let mut memory = MaybeUninit::<Packed>::uninit();
    let mut destination = unsafe { RegionInitializer::new(memory.as_mut_ptr()) };
    crate::initialize_region!(
        &mut destination,
        Packed {
            first: 7,
            second: 123456
        }
    );
    assert!(destination.initialized);
    let state = unsafe { memory.assume_init() };
    let (first, second) = (state.first, state.second);
    assert_eq!((first, second), (7, 123456));
}

#[test]
fn array_initializers_write_final_elements_and_support_empty_arrays() {
    #[repr(C)]
    struct Guarded {
        before: u32,
        values: MaybeUninit<[u32; 4]>,
        after: u32,
    }
    let mut memory = Guarded {
        before: 0xa5a5a5a5,
        values: MaybeUninit::uninit(),
        after: 0x5a5a5a5a,
    };
    let mut destination = unsafe { RegionInitializer::new(memory.values.as_mut_ptr()) };
    destination.fill_with(|index| (index * index) as u32);
    assert!(destination.initialized);
    assert_eq!(unsafe { memory.values.assume_init() }, [0, 1, 4, 9]);
    destination.fill(7);
    assert_eq!(unsafe { memory.values.assume_init() }, [7; 4]);
    assert_eq!((memory.before, memory.after), (0xa5a5a5a5, 0x5a5a5a5a));
    let mut empty = MaybeUninit::<[u32; 0]>::uninit();
    let mut destination = unsafe { RegionInitializer::new(empty.as_mut_ptr()) };
    destination.fill_with(|_| panic!("empty array initializer called"));
    assert!(destination.initialized);
    assert_eq!(unsafe { empty.assume_init() }, []);
}

#[test]
fn struct_array_fields_initialize_in_place_with_guards_empty_and_packed_fields() {
    #[derive(Clone, Copy)]
    struct Fields {
        flag: bool,
        values: [u32; 1024],
        empty: [u8; 0],
    }
    #[repr(C)]
    struct Guarded {
        before: u64,
        state: MaybeUninit<Fields>,
        after: u64,
    }
    let mut memory = Guarded {
        before: 0xa5a5a5a5,
        state: MaybeUninit::uninit(),
        after: 0x5a5a5a5a,
    };
    let mut destination = unsafe { RegionInitializer::new(memory.state.as_mut_ptr()) };
    let mut calls = 0;
    crate::initialize_region!(
        &mut destination,
        Fields { flag: true },
        arrays {
            values: |index| {
                calls += 1;
                (index * index) as u32
            },
            empty: |_| panic!("empty initializer called"),
        }
    );
    assert!(destination.initialized);
    let state = unsafe { memory.state.assume_init() };
    assert!(state.flag);
    assert_eq!(state.empty, []);
    assert_eq!(calls, 1024);
    for (index, &value) in state.values.iter().enumerate() {
        assert_eq!(value, (index * index) as u32);
    }
    assert_eq!((memory.before, memory.after), (0xa5a5a5a5, 0x5a5a5a5a));
    #[repr(C, packed)]
    #[derive(Clone, Copy)]
    struct Packed {
        first: u8,
        values: [u32; 2],
    }
    let mut memory = MaybeUninit::<Packed>::uninit();
    let mut destination = unsafe { RegionInitializer::new(memory.as_mut_ptr()) };
    crate::initialize_region!(
        &mut destination,
        Packed { first: 7 },
        arrays {
            values: |index| 42 + index as u32
        }
    );
    let state = unsafe { memory.assume_init() };
    let (first, values) = (state.first, state.values);
    assert_eq!((first, values), (7, [42, 43]));
}

#[test]
fn array_field_panic_never_marks_partial_state_initialized() {
    #[derive(Clone, Copy)]
    struct Fields {
        values: [u32; 4],
    }
    let mut memory = MaybeUninit::<Fields>::uninit();
    let mut destination = unsafe { RegionInitializer::new(memory.as_mut_ptr()) };
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::initialize_region!(
            &mut destination,
            Fields {},
            arrays {
                values: |index| {
                    assert_ne!(index, 2);
                    index as u32
                }
            }
        );
    }));
    assert!(result.is_err());
    assert!(!destination.initialized);
}

#[test]
fn nested_regions_initialize_at_their_final_addresses_with_guards() {
    #[derive(Clone, Copy)]
    struct Child {
        values: [u32; 32],
    }
    #[derive(Clone, Copy)]
    struct Parent {
        marker: u32,
        child: Child,
    }
    #[repr(C)]
    struct Guarded {
        before: u32,
        value: MaybeUninit<Parent>,
        after: u32,
    }
    let mut memory = Guarded {
        before: 0xa5a5a5a5,
        value: MaybeUninit::uninit(),
        after: 0x5a5a5a5a,
    };
    let expected = unsafe { core::ptr::addr_of_mut!((*memory.value.as_mut_ptr()).child) };
    let mut destination = unsafe { RegionInitializer::new(memory.value.as_mut_ptr()) };
    crate::initialize_region!(
        &mut destination,
        Parent { marker: 7 },
        arrays {},
        regions {
            child: |child| {
                assert_eq!(child.__destination(), expected);
                crate::initialize_region!(
                    child,
                    Child {},
                    arrays {
                        values: |i| (i * 3) as u32
                    }
                );
            }
        }
    );
    assert!(destination.initialized);
    let value = unsafe { memory.value.assume_init() };
    assert_eq!(value.marker, 7);
    for (i, n) in value.child.values.iter().enumerate() {
        assert_eq!(*n, (i * 3) as u32);
    }
    assert_eq!((memory.before, memory.after), (0xa5a5a5a5, 0x5a5a5a5a));
}

#[test]
fn unfinished_or_panicking_nested_regions_do_not_publish_the_parent() {
    #[derive(Clone, Copy)]
    struct Parent {
        marker: u8,
        child: u32,
    }
    let mut memory = MaybeUninit::<Parent>::uninit();
    let mut destination = unsafe { RegionInitializer::new(memory.as_mut_ptr()) };
    crate::initialize_region!(
        &mut destination,
        Parent { marker: 7 },
        arrays {},
        regions { child: |_| {} }
    );
    assert!(!destination.initialized);
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        crate::initialize_region!(
            &mut destination,
            Parent { marker: 8 },
            arrays {},
            regions {
                child: |_| panic!("nested initialization failed")
            }
        );
    }));
    assert!(result.is_err());
    assert!(!destination.initialized);
}

#[test]
fn unaligned_nested_regions_are_rejected_without_calling_the_initializer() {
    #[derive(Clone, Copy)]
    #[repr(C, packed)]
    struct Parent {
        marker: u8,
        child: u32,
    }
    #[repr(C, align(16))]
    struct Aligned {
        value: MaybeUninit<Parent>,
    }
    let mut memory = Aligned {
        value: MaybeUninit::uninit(),
    };
    let mut destination = unsafe { RegionInitializer::new(memory.value.as_mut_ptr()) };
    crate::initialize_region!(
        &mut destination,
        Parent { marker: 7 },
        arrays {},
        regions {
            child: |_| panic!("unaligned nested initializer must not be admitted")
        }
    );
    assert!(!destination.initialized);
}

#[test]
fn aggregate_array_elements_initialize_in_place_and_reject_unfinished_entries() {
    #[derive(Clone, Copy)]
    struct Entry {
        index: u32,
        samples: [u32; 128],
    }
    #[repr(C)]
    struct Guarded {
        before: u32,
        entries: MaybeUninit<[Entry; 3]>,
        after: u32,
    }
    let mut memory = Guarded {
        before: 0xa5a5a5a5,
        entries: MaybeUninit::uninit(),
        after: 0x5a5a5a5a,
    };
    let base = memory.entries.as_mut_ptr().cast::<Entry>();
    let mut destination = unsafe { RegionInitializer::new(memory.entries.as_mut_ptr()) };
    destination.initialize_each(|entry, index| {
        assert_eq!(entry.__destination(), unsafe { base.add(index) });
        crate::initialize_region!(
            entry,
            Entry {
                index: index as u32
            },
            arrays {
                samples: |i| (index * 128 + i) as u32
            }
        );
    });
    assert!(destination.initialized);
    let entries = unsafe { &*memory.entries.as_ptr() };
    for (index, entry) in entries.iter().enumerate() {
        assert_eq!(entry.index, index as u32);
        assert_eq!(entry.samples[127], (index * 128 + 127) as u32);
    }
    assert_eq!((memory.before, memory.after), (0xa5a5a5a5, 0x5a5a5a5a));
    let mut unfinished = MaybeUninit::<[u32; 3]>::uninit();
    let mut destination = unsafe { RegionInitializer::new(unfinished.as_mut_ptr()) };
    destination.initialize_each(|entry, index| {
        if index != 1 {
            entry.set(index as u32);
        }
    });
    assert!(!destination.initialized);
    let mut empty = MaybeUninit::<[u32; 0]>::uninit();
    let mut destination = unsafe { RegionInitializer::new(empty.as_mut_ptr()) };
    destination.initialize_each(|_, _| panic!("empty array has no elements"));
    assert!(destination.initialized);
}

#[derive(Clone, Copy)]
#[repr(C, align(16))]
struct ExtraValue {
    index: u32,
    payload: [u32; 3],
}
struct ExtraExample;
std::thread_local! {
    static EXTRA_COUNT: Cell<usize> = const { Cell::new(3) };
    static EXTRA_CALLS: Cell<usize> = const { Cell::new(0) };
    static EXTRA_FINISH: Cell<bool> = const { Cell::new(true) };
}
impl Plugin for ExtraExample {
    type State = u32;
    type Region = u32;
    type StateMemory = Sram;
    type ExtraRegions = ExtraRegions<ExtraValue>;
    const GUID: u32 = 2;
    const NAME: &'static CStr = c"Extra array test";
    const DESCRIPTION: &'static CStr = c"";
    const TAGS: u32 = TAG_UTILITY;
    const SPECIFICATIONS: &'static [Specification] = &[];
    fn configuration(specs: &[i32]) -> Option<Configuration> {
        Example::configuration(specs)
    }
    fn initialize_state(p: &mut RegionInitializer<'_, u32>, _: &[i32], _: u32) -> Option<()> {
        p.set(123);
        Some(())
    }
    fn initialize_region(p: &mut RegionInitializer<'_, u32>, _: &[i32], i: usize) -> Option<()> {
        p.set(i as u32);
        Some(())
    }
    fn metadata(specs: &[i32], m: &mut Metadata<'_>) -> Option<()> {
        Example::metadata(specs, m)
    }
    fn extra_region_count(_: &[i32]) -> usize {
        EXTRA_CALLS.with(|c| c.set(c.get() + 1));
        EXTRA_COUNT.with(Cell::get)
    }
    fn initialize_extra_region(
        p: &mut RegionInitializer<'_, ExtraValue>,
        _: &[i32],
        index: usize,
    ) -> Option<()> {
        if EXTRA_FINISH.with(Cell::get) {
            crate::initialize_region!(
                p,
                ExtraValue {
                    index: index as u32
                },
                arrays {
                    payload: |i| (index * 3 + i) as u32
                }
            );
        }
        Some(())
    }
}

#[test]
fn extra_regions_are_sized_aligned_disjoint_and_initialized_before_publication() {
    MODE.with(|m| m.set(Mode::Valid));
    EXTRA_FINISH.with(|v| v.set(true));
    for count in [0, 1, 3, 512] {
        EXTRA_COUNT.with(|v| v.set(count));
        let allocation = Allocation::for_plugin::<ExtraExample>();
        // Allocation includes at least one alignment unit after the request.
        unsafe {
            ptr::write_bytes(allocation.raw.add(allocation.req.sram as usize), 0xa5, 16);
        }
        EXTRA_CALLS.with(|v| v.set(0));
        let base = allocation.construct_plugin::<ExtraExample>();
        assert!(!base.is_null());
        assert_eq!(
            EXTRA_CALLS.with(Cell::get),
            1,
            "construction must not recompute the array count"
        );
        let values = [7i16];
        unsafe {
            (*base).v = values.as_ptr();
        }
        let mut context =
            unsafe { Context::<u32, u32, Audio, Sram, ExtraRegions<ExtraValue>>::admit(base) };
        assert_eq!(context.extra_regions().len(), count);
        {
            let data = context.processing();
            *data.state = 456;
            data.regions[1] = 99;
            for (i, extra) in data.extra_regions.iter_mut().enumerate() {
                assert_eq!(extra as *const ExtraValue as usize % 16, 0);
                assert_eq!(extra.index, i as u32);
                assert_eq!(
                    extra.payload,
                    [(i * 3) as u32, (i * 3 + 1) as u32, (i * 3 + 2) as u32]
                );
                extra.index = 77;
            }
        }
        assert_eq!(*context.state(), 456);
        assert_eq!(context.regions(), &[0, 99]);
        assert!(context.extra_regions().iter().all(|v| v.index == 77));
        let guard =
            unsafe { slice::from_raw_parts(allocation.raw.add(allocation.req.sram as usize), 16) };
        assert!(guard.iter().all(|&v| v == 0xa5));
    }
    EXTRA_COUNT.with(|v| v.set(3));
    EXTRA_FINISH.with(|v| v.set(false));
    let allocation = Allocation::for_plugin::<ExtraExample>();
    assert!(allocation.construct_plugin::<ExtraExample>().is_null());
    EXTRA_FINISH.with(|v| v.set(true));
}

#[test]
fn extra_region_overflow_is_rejected_and_disabled_policy_has_no_descriptor_storage() {
    MODE.with(|m| m.set(Mode::Valid));
    EXTRA_COUNT.with(|v| v.set(usize::MAX));
    let mut req = NtAlgorithmRequirements {
        num_parameters: 0,
        sram: 1,
        dram: 1,
        dtc: 1,
        itc: 1,
    };
    unsafe {
        Registration::<ExtraExample, 0>::calculate_requirements(&mut req, ptr::null());
    }
    assert_eq!(
        (req.num_parameters, req.sram, req.dram, req.dtc, req.itc),
        (0, 0, 0, 0, 0)
    );
    EXTRA_COUNT.with(|v| v.set(3));
    assert_eq!(
        core::mem::size_of::<<() as ExtraRegionLayout>::Descriptor>(),
        0
    );
    assert_eq!(
        core::mem::size_of::<<SharedResources<u32> as ExtraRegionLayout>::Dram>(),
        0
    );
    let allocation = Allocation::new();
    assert_eq!(allocation.req.dram, 0);
    let config = Example::configuration(&[]).unwrap();
    assert!(InstanceLayout::with_extra::<u32, u32, Sram, ()>(config, 1).is_none());
}

#[test]
fn background_disabled_policy_has_no_storage_or_submission() {
    let allocation = Allocation::for_plugin::<AllCallbacks<true>>();
    let base = allocation.construct_plugin::<AllCallbacks<true>>();
    let mut context = unsafe { Context::<[u8; 8], (), Audio>::admit(base) };
    assert_eq!(
        context.submit_audio_worker(123),
        Err(crate::api::background::Error::Disabled)
    );
    assert_eq!(
        context.send_large_sysex(1),
        Err(crate::api::background::Error::Disabled)
    );
    assert_eq!(
        core::mem::size_of::<<() as ExtraRegionLayout>::SharedDescriptor>(),
        0
    );
}

#[derive(Clone, Copy)]
#[repr(align(64))]
struct SharedData {
    counter: u32,
    cursor: usize,
    bytes: [u8; 16],
}
struct BackgroundExample<const STACK: bool = true>;
std::thread_local! {
    static ACCEPT_WORK: Cell<bool> = const { Cell::new(true) };
    static PENDING_WORK: Cell<Option<(AudioWorker,u32,u32)>> = const { Cell::new(None) };
    static PENDING_SYSEX: Cell<*mut NtSendLargeSysExRequest> = const { Cell::new(ptr::null_mut()) };
    static SHARED_FINISH: Cell<bool> = const { Cell::new(true) };
}
impl<const STACK: bool> Plugin for BackgroundExample<STACK> {
    type State = u32;
    type Region = u32;
    type StateMemory = Sram;
    type ExtraRegions = SharedResources<SharedData, ExtraRegions<u32>>;
    const GUID: u32 = 3;
    const NAME: &'static CStr = c"Background test";
    const DESCRIPTION: &'static CStr = c"";
    const TAGS: u32 = TAG_UTILITY;
    const SPECIFICATIONS: &'static [Specification] = &[];
    const AUDIO_WORKER_STACK_SIZE: u32 = if STACK { 1024 } else { 0 };
    fn configuration(s: &[i32]) -> Option<Configuration> {
        Example::configuration(s)
    }
    fn initialize_state(p: &mut RegionInitializer<'_, u32>, _: &[i32], _: u32) -> Option<()> {
        p.set(12);
        Some(())
    }
    fn initialize_region(p: &mut RegionInitializer<'_, u32>, _: &[i32], i: usize) -> Option<()> {
        p.set(i as u32);
        Some(())
    }
    fn metadata(s: &[i32], m: &mut Metadata<'_>) -> Option<()> {
        Example::metadata(s, m)
    }
    fn extra_region_count(_: &[i32]) -> usize {
        3
    }
    fn initialize_extra_region(
        p: &mut RegionInitializer<'_, u32>,
        _: &[i32],
        i: usize,
    ) -> Option<()> {
        p.set(100 + i as u32);
        Some(())
    }
    fn initialize_shared_resources(
        p: &mut RegionInitializer<'_, SharedData>,
        _: &[i32],
    ) -> Option<()> {
        if SHARED_FINISH.with(Cell::get) {
            crate::initialize_region!(
                p,
                SharedData {
                    counter: 17,
                    cursor: 0
                },
                arrays { bytes: |i| i as u8 }
            );
        }
        Some(())
    }
    fn audio_worker(data: &mut SharedData, tag: u32) {
        data.counter += tag;
    }
    fn large_sysex_chunk(data: &mut SharedData) -> crate::api::background::SysExChunk<'_> {
        let start = data.cursor;
        data.cursor = (start + 8).min(16);
        crate::api::background::SysExChunk {
            bytes: &data.bytes[start..data.cursor],
            end: data.cursor == 16,
        }
    }
}
#[no_mangle]
unsafe extern "C" fn NT_audioWorkerSubmit(
    worker: Option<AudioWorker>,
    index: u32,
    data: u32,
) -> bool {
    if !ACCEPT_WORK.with(Cell::get) {
        return false;
    }
    PENDING_WORK.with(|q| {
        assert!(q.get().is_none());
        q.set(Some((worker.unwrap(), index, data)));
    });
    true
}
#[no_mangle]
unsafe extern "C" fn NT_sendLargeMidiSysEx(request: *mut NtSendLargeSysExRequest) {
    PENDING_SYSEX.with(|q| {
        assert!(q.get().is_null());
        q.set(request);
    });
}
type BackgroundPolicy = SharedResources<SharedData, ExtraRegions<u32>>;

#[test]
fn queued_worker_reserves_shared_data_and_rejection_releases_it() {
    use crate::api::background::Error;
    let _host = super::super::tests::Host::new();
    let allocation = Allocation::for_plugin::<BackgroundExample>();
    let base = allocation.construct_plugin::<BackgroundExample>();
    assert!(!base.is_null());
    let mut context = unsafe { Context::<u32, u32, Audio, Sram, BackgroundPolicy>::admit(base) };
    assert_eq!(context.extra_regions(), &[100, 101, 102]);
    assert_eq!(
        context.with_shared_resources(|d| {
            assert_eq!(d as *mut _ as usize % 64, 0);
            d.counter
        }),
        Ok(17)
    );
    ACCEPT_WORK.with(|a| a.set(false));
    assert_eq!(context.submit_audio_worker(5), Err(Error::QueueFull));
    assert_eq!(context.with_shared_resources(|d| d.counter), Ok(17));
    ACCEPT_WORK.with(|a| a.set(true));
    assert_eq!(context.submit_audio_worker(5), Ok(()));
    assert_eq!(context.with_shared_resources(|_| ()), Err(Error::Busy));
    assert_eq!(context.submit_audio_worker(6), Err(Error::Busy));
    assert_eq!(context.send_large_sysex(1), Err(Error::Busy));
    // Unrelated ordinary state/array memory remains available.
    *context.state_mut() = 77;
    context.regions_mut()[0] = 55;
    let (worker, index, tag) = PENDING_WORK.with(|q| q.take()).unwrap();
    assert_eq!((index, tag), (3, 5));
    unsafe {
        worker(base, tag);
    }
    assert_eq!(context.with_shared_resources(|d| d.counter), Ok(22));
    assert_eq!(
        context.with_shared_state(|state, shared| {
            *state += 1;
            shared.counter += 1;
            (*state, shared.counter)
        }),
        Ok((78, 23))
    );
    assert_eq!(*context.state(), 78);
    assert_eq!(context.regions()[0], 55);
    assert_eq!(context.submit_audio_worker(8), Ok(()));
    let (worker, _, tag) = PENDING_WORK.with(|q| q.take()).unwrap();
    unsafe {
        worker(base, tag);
    }
    assert_eq!(context.with_shared_resources(|d| d.counter), Ok(31));
}
#[test]
fn sysex_retains_chunks_and_request_until_completion_and_can_be_reused() {
    use crate::api::background::Error;
    let allocation = Allocation::for_plugin::<BackgroundExample>();
    let base = allocation.construct_plugin::<BackgroundExample>();
    let mut context = unsafe { Context::<u32, u32, Ui, Sram, BackgroundPolicy>::admit(base) };
    for _ in 0..2 {
        context.with_shared_resources(|d| d.cursor = 0).unwrap();
        assert_eq!(context.send_large_sysex(DESTINATION_USB), Ok(()));
        assert_eq!(context.with_shared_resources(|_| ()), Err(Error::Busy));
        let request = PENDING_SYSEX.with(Cell::get);
        assert!(!request.is_null());
        for start in [0, 8] {
            let mut bytes = ptr::null();
            let mut count = 0;
            let mut end = false;
            unsafe {
                ((*request).fetch_callback.unwrap())(
                    (*request).callback_data,
                    &mut bytes,
                    &mut count,
                    &mut end,
                );
            }
            assert_eq!(count, 8);
            assert_eq!(
                unsafe { slice::from_raw_parts(bytes, 8) },
                &(start..start + 8).collect::<std::vec::Vec<u8>>()[..]
            );
            assert_eq!(end, start == 8);
            assert_eq!(context.with_shared_resources(|_| ()), Err(Error::Busy));
        }
        // Even the final borrowed chunk remains protected until sent.
        unsafe {
            ((*request).complete_callback.unwrap())((*request).callback_data);
        }
        PENDING_SYSEX.with(|q| q.set(ptr::null_mut()));
        assert_eq!(context.with_shared_resources(|d| d.cursor), Ok(16));
    }
}
#[test]
fn incomplete_shared_initialization_fails_and_zero_stack_disables_only_workers() {
    SHARED_FINISH.with(|f| f.set(false));
    let bad = Allocation::for_plugin::<BackgroundExample>();
    assert!(bad.construct_plugin::<BackgroundExample>().is_null());
    SHARED_FINISH.with(|f| f.set(true));
    let allocation = Allocation::for_plugin::<BackgroundExample<false>>();
    let base = allocation.construct_plugin::<BackgroundExample<false>>();
    assert!(!base.is_null());
    let mut context = unsafe { Context::<u32, u32, Audio, Sram, BackgroundPolicy>::admit(base) };
    assert_eq!(
        context.submit_audio_worker(0),
        Err(crate::api::background::Error::Disabled)
    );
    assert_eq!(context.with_shared_resources(|d| d.counter), Ok(17));
}
