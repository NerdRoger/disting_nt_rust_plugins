//! Allocation-free plugin framework. All ABI and host-memory admission stays here.
//!
//! A context is neither Clone nor Copy. State/region borrows and parameter setter
//! capabilities borrow that same context, so safe code cannot keep a state borrow
//! across a setter that synchronously reenters the plugin.
use super::{
    background::{DramBufferPolicy, DramStorage},
    drawing::Canvas,
    json::{JsonReader, JsonWriter, PresetParameters},
    metadata::Definition,
    parameters::{Audio, ParameterValues, Parameters, ReadOnly, Ui},
};

#[cfg(test)]
#[path = "plugin_tests.rs"]
mod tests;
use super::state_memory::{Placement, Sram, StateMemory};
pub use super::static_dram::{SharedStaticDram, StaticDramElement, StaticDramView};
use crate::raw::*;
use core::{
    alloc::Layout,
    ffi::{c_char, CStr},
    marker::PhantomData,
    mem::MaybeUninit,
    ptr, slice,
};

/// Context for the host's custom parameter preset callbacks (API 17).
pub enum ParameterPreset {}

/// Optional second, independently sized array in firmware-allocated SRAM.
/// Use `()` to omit it without adding an instance descriptor or RAM cost.
pub struct ExtraRegions<T: Copy + 'static>(PhantomData<T>);

#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct ExtraRegionDescriptor {
    offset: usize,
    count: usize,
}

mod extra_sealed {
    pub trait Sealed {}
    impl Sealed for () {}
    impl<T: Copy + 'static> Sealed for super::ExtraRegions<T> {}
    impl<T: Copy + Send + 'static, E: super::ExtraRegionLayout, D: super::DramBufferPolicy> Sealed
        for super::SharedResources<T, E, D>
    {
    }
}

/// Sealed policies for an optional additional typed region array.
pub trait ExtraRegionLayout: extra_sealed::Sealed + 'static {
    type Element: Copy + 'static;
    type Descriptor: Copy;
    type Shared: Copy + Send + 'static;
    type SharedDescriptor: Copy;
    type Dram: DramBufferPolicy;
    #[doc(hidden)]
    const SHARED: bool;
    #[doc(hidden)]
    fn shared_descriptor(offset: usize, worker: Option<AudioWorker>) -> Self::SharedDescriptor;
    #[doc(hidden)]
    fn shared_parts(descriptor: &Self::SharedDescriptor) -> Option<(usize, Option<AudioWorker>)>;
    #[doc(hidden)]
    const ENABLED: bool;
    #[doc(hidden)]
    fn descriptor(offset: usize, count: usize) -> Self::Descriptor;
    #[doc(hidden)]
    fn span(descriptor: &Self::Descriptor) -> (usize, usize);
}
impl ExtraRegionLayout for () {
    type Element = ();
    type Descriptor = ();
    type Shared = ();
    type SharedDescriptor = ();
    type Dram = ();
    const SHARED: bool = false;
    fn shared_descriptor(_: usize, _: Option<AudioWorker>) {}
    fn shared_parts(_: &()) -> Option<(usize, Option<AudioWorker>)> {
        None
    }
    const ENABLED: bool = false;
    fn descriptor(_: usize, _: usize) {}
    fn span(_: &()) -> (usize, usize) {
        (0, 0)
    }
}
impl<T: Copy + 'static> ExtraRegionLayout for ExtraRegions<T> {
    type Element = T;
    type Descriptor = ExtraRegionDescriptor;
    type Shared = ();
    type SharedDescriptor = ();
    type Dram = ();
    const SHARED: bool = false;
    fn shared_descriptor(_: usize, _: Option<AudioWorker>) {}
    fn shared_parts(_: &()) -> Option<(usize, Option<AudioWorker>)> {
        None
    }
    const ENABLED: bool = true;
    fn descriptor(offset: usize, count: usize) -> Self::Descriptor {
        ExtraRegionDescriptor { offset, count }
    }
    fn span(descriptor: &Self::Descriptor) -> (usize, usize) {
        (descriptor.offset, descriptor.count)
    }
}

/// Opt in to one synchronized preallocated shared object. Wrap an existing
/// ExtraRegions policy in E to retain its independently sized array.
/// Select a DramBuffers policy as D to add independently borrowed DRAM.
/// Access is closure-scoped; queued workers and SysEx transfers reserve the
/// object, and normal callbacks receive Busy instead of waiting.
///
/// Shared references cannot escape a reservation:
/// ```compile_fail
/// use distingnt_api::api::{plugin::{Context,SharedResources}, parameters::Audio,
///     state_memory::Sram};
/// fn escape(c: &mut Context<'_,(),(),Audio,Sram,SharedResources<u32>>) -> &mut u32 {
///     c.with_shared_resources(|data| data).unwrap()
/// }
/// ```
/// Payloads must support safe transfer to the worker:
/// ```compile_fail
/// use distingnt_api::api::plugin::{SharedResources,ExtraRegionLayout};
/// fn require_policy<T: ExtraRegionLayout>() {}
/// require_policy::<SharedResources<*mut u32>>();
/// ```
pub struct SharedResources<
    T: Copy + Send + 'static,
    E: ExtraRegionLayout = (),
    D: DramBufferPolicy = (),
>(PhantomData<(T, E, D)>);
#[doc(hidden)]
#[derive(Clone, Copy)]
pub struct SharedDescriptor {
    offset: usize,
    worker: Option<AudioWorker>,
}
impl<T: Copy + Send + 'static, E: ExtraRegionLayout, D: DramBufferPolicy> ExtraRegionLayout
    for SharedResources<T, E, D>
{
    type Element = E::Element;
    type Descriptor = E::Descriptor;
    type Shared = T;
    type SharedDescriptor = SharedDescriptor;
    type Dram = D;
    const ENABLED: bool = E::ENABLED;
    const SHARED: bool = true;
    fn descriptor(offset: usize, count: usize) -> Self::Descriptor {
        E::descriptor(offset, count)
    }
    fn span(descriptor: &Self::Descriptor) -> (usize, usize) {
        E::span(descriptor)
    }
    fn shared_descriptor(offset: usize, worker: Option<AudioWorker>) -> SharedDescriptor {
        SharedDescriptor { offset, worker }
    }
    fn shared_parts(descriptor: &SharedDescriptor) -> Option<(usize, Option<AudioWorker>)> {
        Some((descriptor.offset, descriptor.worker))
    }
}

#[derive(Clone, Copy)]
pub struct Configuration {
    pub parameters: usize,
    pub pages: usize,
    pub page_indices: usize,
    pub regions: usize,
}

/// Factory-wide DRAM requested during scan/loading, shared by all instances.
#[derive(Clone, Copy, Default)]
pub struct StaticRequirements {
    pub dram: u32,
}

/// Zero-initialized host allocation, borrowed only during initialise.
/// The host owns its lifetime; this view cannot be retained by safe plugin code.
/// ```compile_fail
/// use distingnt_api::api::plugin::StaticMemory;
/// fn retain(memory: StaticMemory<'_>) -> &'static mut [u8] {
///     memory.dram
/// }
/// ```
pub struct StaticMemory<'a> {
    pub dram: &'a mut [u8],
}

impl StaticMemory<'_> {
    /// Borrow the allocation as numeric elements with checked alignment and length.
    pub fn dram_elements_mut<T: StaticDramElement>(&mut self) -> Option<&mut [T]> {
        super::static_dram::elements_mut(self.dram)
    }
}

pub struct Specification {
    pub name: &'static CStr,
    pub min: i32,
    pub max: i32,
    pub default: i32,
    pub kind: i32,
}

/// Exclusive initializer for a preallocated region of RAM holding an object.
/// Use [`crate::initialize_region!`] to write struct fields without a whole-state
/// temporary. Scalars use `set`; arrays use `fill` or `fill_with`. Success without
/// initializing the destination makes construction fail safely.
///
/// Whole-struct setters are deliberately unavailable:
/// ```compile_fail
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct State { data: [u32; 1024] }
/// fn aggregate_setter(destination: &mut RegionInitializer<'_, State>) {
///     destination.set(State { data: [0; 1024] });
/// }
/// ```
pub struct RegionInitializer<'a, S: Copy> {
    destination: *mut S,
    pub(crate) initialized: bool,
    lifetime: PhantomData<&'a mut MaybeUninit<S>>,
}

impl<S: Copy> RegionInitializer<'_, S> {
    // SAFETY: caller supplies exclusive aligned storage for S for this lifetime.
    pub(crate) unsafe fn new(destination: *mut S) -> Self {
        Self {
            destination,
            initialized: false,
            lifetime: PhantomData,
        }
    }

    fn write_value(&mut self, value: S) {
        // SAFETY: the framework owns the destination; S has no Drop resources.
        unsafe {
            self.destination.write(value);
        }
        self.initialized = true;
    }

    #[doc(hidden)]
    pub fn __destination(&mut self) -> *mut S {
        self.destination
    }

    /// # Safety
    /// Every field of the destination must have been initialized with a valid
    /// value. Used by initialize_region! after its exhaustive field writes.
    #[doc(hidden)]
    pub unsafe fn __finish(&mut self) {
        self.initialized = true;
    }
}

// Only scalar values expose a value-taking setter; aggregates must use the
// exhaustive field macro or element-by-element array initializer below.
macro_rules! scalar_initializers {
    ($($scalar:ty),* $(,)?) => {$(
        impl RegionInitializer<'_, $scalar> {
            pub fn set(&mut self, value: $scalar) { self.write_value(value); }
        }
    )*};
}
scalar_initializers!(
    (),
    bool,
    char,
    u8,
    u16,
    u32,
    u64,
    u128,
    usize,
    i8,
    i16,
    i32,
    i64,
    i128,
    isize,
    f32,
    f64
);

impl<T: Copy, const N: usize> RegionInitializer<'_, [T; N]> {
    /// Initialize aggregate elements in their final locations. Unlike fill_with,
    /// the callback never returns an element by value. Any unfinished element
    /// leaves the entire array unpublished.
    pub fn initialize_each(
        &mut self,
        mut initialize: impl FnMut(&mut RegionInitializer<'_, T>, usize),
    ) {
        for index in 0..N {
            // SAFETY: the owned array contains N exclusive, aligned T slots.
            let mut element =
                unsafe { RegionInitializer::new(self.destination.cast::<T>().add(index)) };
            initialize(&mut element, index);
            if !element.initialized {
                return;
            }
        }
        self.initialized = true;
    }

    /// Initialize array elements directly, without creating a temporary array.
    pub fn fill(&mut self, value: T) {
        self.fill_with(|_| value);
    }
    pub fn fill_with(&mut self, mut value: impl FnMut(usize) -> T) {
        for index in 0..N {
            // SAFETY: framework owns an aligned allocation for all N elements.
            unsafe {
                self.destination.cast::<T>().add(index).write(value(index));
            }
        }
        self.initialized = true;
    }
}

/// Initialize a struct directly in a preallocated region of RAM. All fields
/// must be listed exactly once, as in an ordinary struct literal. The API owns
/// the raw writes; callers can continue to forbid unsafe code.
///
/// ```
/// #![forbid(unsafe_code)]
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct State { a: u32, b: bool }
/// fn initialize(destination: &mut RegionInitializer<'_, State>) {
///     distingnt_api::initialize_region!(destination, State { a: 42, b: true });
/// }
/// ```
///
/// ```compile_fail
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct State { a: u32, b: u32 }
/// fn incomplete(destination: &mut RegionInitializer<'_, State>) {
///     distingnt_api::initialize_region!(destination, State { a: 1 });
/// }
/// ```
///
/// ```compile_fail
/// #![forbid(unsafe_code)]
/// #[derive(Clone, Copy)]
/// struct State { a: u32 }
/// struct Fake;
/// impl Fake {
///     fn __destination(&mut self) -> *mut State { core::ptr::null_mut() }
///     fn __finish(&mut self) {}
/// }
/// fn forged_destination(fake: &mut Fake) {
///     distingnt_api::initialize_region!(fake, State { a: 1 });
/// }
/// ```
/// Array fields can be filled element by element without a temporary array:
/// ```
/// #![forbid(unsafe_code)]
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct State { flag: bool, samples: [u32; 1024] }
/// fn initialize(destination: &mut RegionInitializer<'_, State>) {
///     distingnt_api::initialize_region!(destination, State { flag: true },
///         arrays { samples: |index| index as u32 });
/// }
/// ```
/// Missing fields are still rejected across both groups:
/// ```compile_fail
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct State { flag: bool, missing: u8, samples: [u32; 4] }
/// fn initialize(destination: &mut RegionInitializer<'_, State>) {
///     distingnt_api::initialize_region!(destination, State { flag: true },
///         arrays { samples: |_| 0 });
/// }
/// ```
/// Nested aligned fields can use their own initializer rather than return an
/// aggregate by value. A nested initializer that does not finish leaves the
/// parent incomplete, so construction cannot publish it. Unaligned nested
/// fields in packed structs are rejected before their initializer is called.
/// ```
/// #![forbid(unsafe_code)]
/// use distingnt_api::api::plugin::RegionInitializer;
/// #[derive(Clone, Copy)]
/// struct Child { values: [u32; 32] }
/// #[derive(Clone, Copy)]
/// struct Parent { child: Child, flag: bool }
/// fn initialize(destination: &mut RegionInitializer<'_, Parent>) {
///     distingnt_api::initialize_region!(destination, Parent { flag: true }, arrays {},
///         regions { child: |child| {
///             distingnt_api::initialize_region!(child, Child {},
///                 arrays { values: |index| index as u32 });
///         }});
/// }
/// ```
#[macro_export]
macro_rules! initialize_region {
    ($destination:expr, $state:ident { $($field:ident: $value:expr),* $(,)? }) => {
        $crate::initialize_region!($destination, $state { $($field: $value),* }, arrays {}, regions {})
    };
    ($destination:expr, $state:ident { $($field:ident: $value:expr),* $(,)? },
        arrays { $($array:ident: $element:expr),* $(,)? }) => {
        $crate::initialize_region!($destination, $state { $($field: $value),* },
            arrays { $($array: $element),* }, regions {})
    };
    ($destination:expr, $state:ident { $($field:ident: $value:expr),* $(,)? },
        arrays { $($array:ident: $element:expr),* $(,)? },
        regions { $($region:ident: $initialize:expr),* $(,)? }) => {{
        // Check omissions/duplicates across all groups without building S.
        let _ = |value: $state| { let $state { $($field: _,)* $($array: _,)* $($region: _,)* } = value; };
        let initializer: &mut $crate::api::plugin::RegionInitializer<'_, $state> = &mut *$destination;
        let pointer: *mut $state = initializer.__destination();
        // SAFETY: typed exclusive destination, every field checked above, each
        // expression yields that field's type. Failure/panic never publishes it.
        $(unsafe { ::core::ptr::addr_of_mut!((*pointer).$field).write_unaligned($value); })*
        $(unsafe { $crate::api::plugin::__initialize_array_field(
            ::core::ptr::addr_of_mut!((*pointer).$array), $element); })*
        let complete = true $(& {
            let destination = unsafe { ::core::ptr::addr_of_mut!((*pointer).$region) };
            let initialize = $crate::api::plugin::__nested_initializer(destination, $initialize);
            unsafe { $crate::api::plugin::__initialize_nested_region(destination, initialize) }
        })*;
        if complete {
            unsafe { initializer.__finish(); }
        }
    }};
}

// Give closures their higher-ranked callback type outside the unsafe block.
#[doc(hidden)]
#[inline(always)]
pub fn __nested_initializer<T: Copy, F: FnOnce(&mut RegionInitializer<'_, T>)>(
    _: *mut T,
    initialize: F,
) -> F {
    initialize
}

/// # Safety
/// The destination is exclusive writable storage for T. Alignment is checked
/// before admitting the nested initializer; unaligned packed fields fail safely.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __initialize_nested_region<T: Copy>(
    destination: *mut T,
    initialize: impl FnOnce(&mut RegionInitializer<'_, T>),
) -> bool {
    if !(destination as usize).is_multiple_of(core::mem::align_of::<T>()) {
        return false;
    }
    // SAFETY: exclusive writable destination supplied by the macro, now aligned.
    let mut nested = unsafe { RegionInitializer::new(destination) };
    initialize(&mut nested);
    nested.initialized
}

/// # Safety
/// The destination must be exclusively writable storage for the array. It may
/// be unaligned (a packed field). Called only by the exhaustive initializer macro.
#[doc(hidden)]
#[inline(always)]
pub unsafe fn __initialize_array_field<T: Copy, const N: usize>(
    destination: *mut [T; N],
    mut element: impl FnMut(usize) -> T,
) {
    for index in 0..N {
        // SAFETY: the caller owns all N elements; index is within that allocation.
        // No reference is formed, so a packed field need not be aligned for T.
        unsafe {
            destination
                .cast::<T>()
                .add(index)
                .write_unaligned(element(index));
        }
    }
}

/// Callback state contains values only: no destructor is silently lost when the
/// C++ host reclaims SRAM. Copy is a constraint, not a per-callback copying policy.
/// Both direct-initialization hooks are mandatory. A plugin cannot rely on
/// a value-returning construction fallback:
/// ```compile_fail
/// use distingnt_api::api::plugin::{Plugin, Configuration, Metadata, Specification};
/// use distingnt_api::api::state_memory::Sram;
/// struct MissingInitializers;
/// impl Plugin for MissingInitializers {
///     type State = ();
///     type Region = ();
///     type StateMemory = Sram;
///     type ExtraRegions = ();
///     const GUID: u32 = 1;
///     const NAME: &'static core::ffi::CStr = c"Missing initializers";
///     const DESCRIPTION: &'static core::ffi::CStr = c"";
///     const TAGS: u32 = 0;
///     const SPECIFICATIONS: &'static [Specification] = &[];
///     fn configuration(_: &[i32]) -> Option<Configuration> { None }
///     fn metadata(_: &[i32], _: &mut Metadata<'_>) -> Option<()> { Some(()) }
/// }
/// ```
pub trait Plugin: Sized + 'static {
    type State: Copy + 'static;
    type Region: Copy + 'static;
    type StateMemory: StateMemory<Self::State>;
    type ExtraRegions: ExtraRegionLayout;
    fn extra_region_count(_: &[i32]) -> usize {
        0
    }
    fn initialize_extra_region(
        _: &mut RegionInitializer<'_, <Self::ExtraRegions as ExtraRegionLayout>::Element>,
        _: &[i32],
        _: usize,
    ) -> Option<()> {
        None
    }
    /// Initialize the optional shared object directly in firmware-owned SRAM.
    fn initialize_shared_resources(
        _: &mut RegionInitializer<'_, <Self::ExtraRegions as ExtraRegionLayout>::Shared>,
        _: &[i32],
    ) -> Option<()> {
        None
    }
    /// Runs with exclusive access to the shared object; no unrestricted access
    /// to ordinary state, parameter setters, or live audio buffers is provided.
    fn audio_worker(_: &mut <Self::ExtraRegions as ExtraRegionLayout>::Shared, _: u32) {}
    /// Number of elements in each buffer of the selected DRAM policy.
    fn dram_buffer_len(_: &[i32], _: u32) -> usize {
        0
    }
    /// Length of one DRAM buffer. The default uses the common buffer length.
    /// Return the same layout during requirements calculation and construction.
    fn dram_buffer_len_at(specifications: &[i32], rate: u32, _: usize) -> usize {
        Self::dram_buffer_len(specifications, rate)
    }
    /// Number of DRAM buffers for these specifications, up to the policy maximum.
    fn dram_buffer_count(_: &[i32]) -> usize {
        <Self::ExtraRegions as ExtraRegionLayout>::Dram::MAX_COUNT
    }
    /// Worker entry point for plugins using the optional DRAM buffers.
    fn audio_worker_with_dram(
        shared: &mut <Self::ExtraRegions as ExtraRegionLayout>::Shared,
        data: u32,
        _: &<Self::ExtraRegions as ExtraRegionLayout>::Dram,
    ) {
        Self::audio_worker(shared, data);
    }
    /// Worker access to immutable factory-wide DRAM published after initialise.
    /// Enabled by SHARED_STATIC_DRAM. The view is scoped to the worker call.
    fn audio_worker_with_static_dram(
        shared: &mut <Self::ExtraRegions as ExtraRegionLayout>::Shared,
        data: u32,
        buffers: &<Self::ExtraRegions as ExtraRegionLayout>::Dram,
        _: StaticDramView<'_>,
    ) {
        Self::audio_worker_with_dram(shared, data, buffers);
    }
    /// Return the next chunk. Firmware consumes it before asking for another;
    /// the shared object stays reserved until completion, even after the last fetch.
    fn large_sysex_chunk(
        _: &mut <Self::ExtraRegions as ExtraRegionLayout>::Shared,
    ) -> super::background::SysExChunk<'_> {
        super::background::SysExChunk {
            bytes: &[],
            end: true,
        }
    }
    const GUID: u32;
    const NAME: &'static CStr;
    const DESCRIPTION: &'static CStr;
    const TAGS: u32;
    const SPECIFICATIONS: &'static [Specification];
    /// Host API version advertised by this factory. Defaults to the current SDK
    /// version. A lower version requires a compatible factory ABI and host symbols.
    const API_VERSION: usize = API_VERSION_CURRENT;
    /// Bytes reserved by firmware for background callbacks; zero disables jobs.
    /// Do not add this stack to configuration/state memory requirements.
    const AUDIO_WORKER_STACK_SIZE: u32 = 0;
    const CUSTOM_UI: u32 = 0;
    const PRESETS: bool = false;
    /// Opt into API 17 parameter preset callbacks. Implement both hooks to
    /// handle all parameters, including firmware-defined parameters.
    const PARAMETER_PRESETS: bool = false;
    const PARAMETER_TEXT: bool = false;
    const MIDI: bool = false;
    /// Factory-wide SysEx reception, independent of per-instance MIDI callbacks.
    const MIDI_SYSEX: bool = false;
    /// Expose plugin-owned editable buffers for UNIT_STRING parameters.
    const STRING_PARAMETERS: bool = false;
    /// Enable the optional factory-wide requirements and initialise callbacks.
    const STATIC_INITIALIZATION: bool = false;
    /// Opt in to read-only access from the worker after factory initialization.
    /// Firmware must retain the allocation until all callbacks have finished.
    const SHARED_STATIC_DRAM: Option<&'static SharedStaticDram<Self>> = None;
    /// Place requirements calculation and instance construction in DRAM.
    /// Exclusive callees follow when packaging with --dram-callees.
    const INITIALIZATION_IN_DRAM: bool = false;
    /// Place drawing and its exclusive callees in DRAM when packaging with --dram-callees.
    const DRAWING_IN_DRAM: bool = false;
    /// Place the asynchronous worker callback and its exclusive callees in DRAM.
    const AUDIO_WORKER_IN_DRAM: bool = false;
    /// Place preset serialization/deserialization callbacks in DRAM.
    /// Exclusive callees follow when packaging with --dram-callees.
    const SERIALIZATION_IN_DRAM: bool = false;

    fn calculate_static_requirements() -> StaticRequirements {
        StaticRequirements::default()
    }
    fn initialise(_: StaticMemory<'_>) {}

    fn configuration(specifications: &[i32]) -> Option<Configuration>;
    /// Initialize state directly in its final allocation. Required for every
    /// plugin; use initialize_region! for structs, set for scalars, fill for arrays.
    fn initialize_state(
        destination: &mut RegionInitializer<'_, Self::State>,
        specifications: &[i32],
        sample_rate: u32,
    ) -> Option<()>;
    /// Initialize one preallocated region in its final SRAM allocation.
    fn initialize_region(
        destination: &mut RegionInitializer<'_, Self::Region>,
        specifications: &[i32],
        index: usize,
    ) -> Option<()>;
    fn metadata(specifications: &[i32], metadata: &mut Metadata<'_>) -> Option<()>;
    fn parameter_changed(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            Audio,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: i32,
    ) {
    }
    fn step(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            Audio,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: &mut [f32],
        _: usize,
    ) {
    }
    fn draw(
        _: &mut Context<'_, Self::State, Self::Region, Ui, Self::StateMemory, Self::ExtraRegions>,
        _: Canvas<'_>,
    ) -> bool {
        false
    }
    fn custom_ui(
        _: &mut Context<'_, Self::State, Self::Region, Ui, Self::StateMemory, Self::ExtraRegions>,
        _: &NtUiData,
    ) {
    }
    /// Return the currently overridden controls, within the CUSTOM_UI mask.
    fn has_custom_ui(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
    ) -> u32 {
        Self::CUSTOM_UI
    }
    fn setup_ui(
        _: &mut Context<'_, Self::State, Self::Region, Ui, Self::StateMemory, Self::ExtraRegions>,
    ) -> NtFloat3 {
        [0.5; 3]
    }
    fn serialise(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: &mut JsonWriter<'_>,
    ) {
    }
    fn deserialise(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: &mut JsonReader<'_>,
    ) -> bool {
        true
    }
    /// Write the complete parameter preset in the plugin's chosen format.
    fn serialise_parameters(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ParameterPreset,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: &mut JsonWriter<'_>,
    ) {
    }

    /// Restore the complete parameter preset. Implementations for previously
    /// released plugins must also handle the firmware's default preset format.
    fn deserialise_parameters(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ParameterPreset,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: &mut JsonReader<'_>,
    ) -> bool {
        false
    }

    fn prefix(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: i32,
        _: &mut [c_char],
    ) -> i32 {
        0
    }
    fn parameter_string(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: i32,
        _: i32,
        _: &mut [c_char],
    ) -> i32 {
        0
    }
    fn midi_realtime(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            Audio,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: u8,
    ) {
    }
    fn midi_message(
        _: &mut Context<
            '_,
            Self::State,
            Self::Region,
            Audio,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: u8,
        _: u8,
        _: u8,
    ) {
    }
    /// The C++ host supplies no instance for this factory-wide callback.
    fn midi_sysex(_: &[u8]) {}

    /// Return a persistent, initialized byte buffer, including space for NUL.
    /// The host accesses it synchronously and never retains its pointer.
    /// Return None for unsupported parameters; empty buffers are also rejected.
    /// The API terminates the final byte before handing the buffer to the host.
    /// Bytes need not be UTF-8, so host edits cannot invalidate a Rust string.
    /// ```compile_fail
    /// use distingnt_api::api::{plugin::{Plugin, Context}, parameters::ReadOnly};
    /// fn retain<P: Plugin>(
    ///     context: &mut Context<'_, P::State, P::Region, ReadOnly, P::StateMemory, P::ExtraRegions>,
    /// ) -> &'static mut [u8] {
    ///     P::string_parameter_buffer(context, 0).unwrap()
    /// }
    /// ```
    fn string_parameter_buffer<'a>(
        _: &'a mut Context<
            '_,
            Self::State,
            Self::Region,
            ReadOnly,
            Self::StateMemory,
            Self::ExtraRegions,
        >,
        _: i32,
    ) -> Option<&'a mut [u8]> {
        None
    }
}

/// The fields are private: plugin code cannot forge callback state or counts.
#[repr(C)]
struct Storage<S: Copy, M: StateMemory<S>, E: ExtraRegionLayout = ()> {
    base: NtAlgorithm,
    pages: NtParameterPages,
    page_indices_end: *const u8,
    dram: E::Dram,
    parameter_count: usize,
    region_count: usize,
    region_offset: usize,
    state: M::Slot,
    extra: E::Descriptor,
    shared: E::SharedDescriptor,
}

pub struct Context<
    'callback,
    S: Copy,
    V: Copy,
    Mode,
    M: StateMemory<S> = Sram,
    E: ExtraRegionLayout = (),
> {
    raw: *mut Storage<S, M, E>,
    _lifetime: PhantomData<&'callback mut (S, V, Mode)>,
}
pub struct Processing<'a, S, V, E = ()> {
    pub state: &'a mut S,
    pub regions: &'a mut [V],
    pub extra_regions: &'a mut [E],
    pub parameters: ParameterValues<'a>,
}
impl<S: Copy, V: Copy, Mode, M: StateMemory<S>, E: ExtraRegionLayout>
    Context<'_, S, V, Mode, M, E>
{
    /// Access the DRAM policy configured by this plugin.
    pub fn dram_buffers(&self) -> &E::Dram {
        // SAFETY: construction initialized the policy before publishing Storage.
        unsafe { &*ptr::addr_of!((*self.raw).dram) }
    }
    fn shared_slot(
        &self,
    ) -> Result<&super::background::SharedSlot<E::Shared>, super::background::Error> {
        let (offset, _) = E::shared_parts(unsafe { &(*self.raw).shared })
            .ok_or(super::background::Error::Disabled)?;
        // Descriptor is immutable, published after initialization, in checked SRAM.
        Ok(unsafe { &*self.raw.cast::<u8>().add(offset).cast() })
    }
    /// Try exclusive shared-object access without blocking the audio thread.
    /// The reference cannot escape this closure or overlap a background job.
    pub fn with_shared_resources<R>(
        &mut self,
        f: impl FnOnce(&mut E::Shared) -> R,
    ) -> Result<R, super::background::Error> {
        self.shared_slot()?.with(f)
    }
    /// Borrow ordinary state and the disjoint shared object together. No host
    /// calls or context capabilities are admitted until this closure returns.
    /// Neither reference can escape the reservation:
    /// ```compile_fail
    /// use distingnt_api::api::{plugin::{Context,SharedResources}, parameters::Audio,
    ///     state_memory::Sram};
    /// fn escape<'a>(c: &'a mut Context<'_,u32,(),Audio,Sram,SharedResources<u32>>)
    ///     -> &'a mut u32 {
    ///     c.with_shared_state(|state,_| state).unwrap()
    /// }
    /// ```
    pub fn with_shared_state<R>(
        &mut self,
        f: impl FnOnce(&mut S, &mut E::Shared) -> R,
    ) -> Result<R, super::background::Error> {
        let slot = self.shared_slot()?;
        // The checked layout gives state and shared storage disjoint addresses.
        // Reserving the shared slot excludes worker/transfer access to its value.
        slot.with(|shared| {
            f(
                unsafe { &mut *M::pointer(ptr::addr_of_mut!((*self.raw).state)) },
                shared,
            )
        })
    }
    /// Reserve the shared object before queuing. Queue rejection releases it.
    pub fn submit_audio_worker(&mut self, data: u32) -> Result<(), super::background::Error> {
        let (_, worker) = E::shared_parts(unsafe { &(*self.raw).shared })
            .ok_or(super::background::Error::Disabled)?;
        let worker = worker.ok_or(super::background::Error::Disabled)?;
        let index = self
            .algorithm_index()
            .ok_or(super::background::Error::NoAlgorithm)?;
        let slot = self.shared_slot()?;
        slot.reserve()?;
        // Host contract: false means no callback; accepted jobs are drained or
        // stopped before instance memory or plugin code can be unloaded.
        if unsafe { NT_audioWorkerSubmit(Some(worker), index, data) } {
            Ok(())
        } else {
            slot.release();
            Err(super::background::Error::QueueFull)
        }
    }
    /// Stream chunks from the shared object, reserved through completion.
    pub fn send_large_sysex(&mut self, destination: u32) -> Result<(), super::background::Error> {
        self.shared_slot()?.send(destination)
    }

    /// ABI admission for external host harnesses. Normal plugins receive contexts
    /// from Registration and never call this constructor.
    /// # Safety
    /// base is a live instance constructed by the matching Registration with
    /// these exact S/V types and state-memory policy M. Its v array and all
    /// selected state-memory regions remain initialized and live. The
    /// context remains inside the callback, and no incompatible borrow coexists.
    pub(crate) unsafe fn admit(base: *mut NtAlgorithm) -> Self {
        Self {
            raw: base.cast(),
            _lifetime: PhantomData,
        }
    }
    /// Native host-test admission; excluded from the production facade.
    /// # Safety
    /// The pointer is a matching live framework instance; all host obligations
    /// from the framework safety contract apply.
    #[cfg(feature = "host-test")]
    pub unsafe fn from_raw(base: *mut NtAlgorithm) -> Self {
        unsafe { Self::admit(base) }
    }
    /// Current zero-based host algorithm index, if this instance is in a slot.
    pub fn algorithm_index(&self) -> Option<u32> {
        // SAFETY: this callback capability admits a live matching host instance.
        u32::try_from(unsafe { NT_algorithmIndex(self.raw.cast()) }).ok()
    }
    #[inline]
    pub fn state(&self) -> &S {
        // SAFETY: registration initializes state; this borrow freezes the context.
        unsafe { &*M::pointer(ptr::addr_of_mut!((*self.raw).state)) }
    }
    #[inline]
    pub fn state_mut(&mut self) -> &mut S {
        // SAFETY: this exclusive context borrow excludes other safe state access.
        unsafe { &mut *M::pointer(ptr::addr_of_mut!((*self.raw).state)) }
    }
    fn region_pointer(&self) -> *mut V {
        // SAFETY: the checked layout stores an aligned in-allocation region offset.
        unsafe { self.raw.cast::<u8>().add((*self.raw).region_offset).cast() }
    }
    #[inline]
    pub fn regions(&self) -> &[V] {
        // SAFETY: registration initializes exactly region_count elements.
        unsafe { slice::from_raw_parts(self.region_pointer(), (*self.raw).region_count) }
    }
    #[inline]
    pub fn regions_mut(&mut self) -> &mut [V] {
        // SAFETY: the exclusive context borrow excludes all aliases to this region.
        unsafe { slice::from_raw_parts_mut(self.region_pointer(), (*self.raw).region_count) }
    }
    fn extra_region_parts(&self) -> (*mut E::Element, usize) {
        // SAFETY: the descriptor is published only after all extra elements are
        // initialized in a checked, disjoint layout.
        let (offset, count) = E::span(unsafe { &(*self.raw).extra });
        let pointer = if count == 0 {
            core::ptr::NonNull::<E::Element>::dangling().as_ptr()
        } else {
            unsafe { self.raw.cast::<u8>().add(offset).cast() }
        };
        (pointer, count)
    }
    /// Read-only access to the optional additional initialized region array.
    pub fn extra_regions(&self) -> &[E::Element] {
        let (pointer, count) = self.extra_region_parts();
        unsafe { slice::from_raw_parts(pointer, count) }
    }
    /// Borrows state and regions together without calling or borrowing the host.
    #[inline]
    pub fn processing(&mut self) -> Processing<'_, S, V, E::Element> {
        // SAFETY: state, region storage, definitions and host v are disjoint.
        // The exclusive context borrow prevents creating a setter until these
        // references have expired; these references cannot escape the callback.
        unsafe {
            Processing {
                state: &mut *M::pointer(ptr::addr_of_mut!((*self.raw).state)),
                regions: slice::from_raw_parts_mut(self.region_pointer(), (*self.raw).region_count),
                extra_regions: {
                    let (pointer, count) = self.extra_region_parts();
                    slice::from_raw_parts_mut(pointer, count)
                },
                parameters: ParameterValues::new(
                    if (*self.raw).parameter_count == 0 {
                        &[]
                    } else {
                        slice::from_raw_parts((*self.raw).base.v, (*self.raw).parameter_count)
                    },
                    if (*self.raw).parameter_count == 0 {
                        &[]
                    } else {
                        slice::from_raw_parts(
                            (*self.raw).base.parameters,
                            (*self.raw).parameter_count,
                        )
                    },
                ),
            }
        }
    }
    #[inline]
    pub fn read_parameters(&self) -> Parameters<'_, ReadOnly> {
        // SAFETY: matching initialized instance; the returned handle borrows self.
        unsafe {
            Parameters::from_raw(
                self.raw.cast(),
                (*self.raw).base.parameters.cast_mut(),
                (*self.raw).parameter_count,
            )
        }
    }
    /// The handle's lifetime borrows this context exclusively, preventing state
    /// references from spanning a reentrant setter/notification.
    /// ```compile_fail
    /// use distingnt_api::api::{plugin::Context, parameters::Audio};
    /// fn invalid(context: &mut Context<'_, u32, (), Audio>) {
    ///     let state = context.state_mut();
    ///     context.parameters().set(0, 1);
    ///     *state = 2;
    /// }
    /// ```
    #[inline]
    pub fn parameters(&mut self) -> Parameters<'_, Mode> {
        // SAFETY: the ABI bridge established Mode for this callback. Exclusive
        // borrowing of self prevents any instance references across host calls.
        unsafe {
            Parameters::from_raw(
                self.raw.cast(),
                (*self.raw).base.parameters.cast_mut(),
                (*self.raw).parameter_count,
            )
        }
    }
}

impl<S: Copy, V: Copy, M: StateMemory<S>, E: ExtraRegionLayout>
    Context<'_, S, V, ParameterPreset, M, E>
{
    /// Borrow the current slot for parameter preset I/O. The exclusive context
    /// borrow prevents references into the plugin from spanning host reentry.
    // Inherit callback placement without a separate, long generic section name.
    #[inline(always)]
    pub fn preset_parameters(&mut self) -> Option<PresetParameters<'_>> {
        let index = self.algorithm_index()?;
        let mut slot = NtSlot::EMPTY;
        // SAFETY: the callback's algorithm index is live and slot has the SDK layout.
        if !unsafe { NT_getSlot(&mut slot, index) } {
            return None;
        }
        // SAFETY: the host initialized this callback's slot and the returned
        // capability holds the exclusive borrow of this context.
        unsafe {
            let count = distingnt_sys::slot::rust_nt_slot_num_parameters(&slot);
            Some(PresetParameters::new(slot, count, NT_parameterOffset()))
        }
    }
}

impl<S: Copy, V: Copy, M: StateMemory<S>, E: ExtraRegionLayout> Context<'_, S, V, Ui, M, E> {
    /// Request setup_ui for the displayed algorithm to synchronize host takeover.
    pub fn request_setup_ui(&mut self) {
        // SAFETY: restricted to a UI callback; no state borrow spans the host call.
        unsafe {
            NT_requestSetupUi();
        }
    }
}

impl<S: Copy, V: Copy, M: StateMemory<S>, E: ExtraRegionLayout> Context<'_, S, V, Audio, M, E> {
    /// Show a prefix of the indices stored in the page's backing allocation.
    /// This changes only how many indices are visible.
    pub fn set_page_parameter_count(&mut self, page: usize, count: u8) -> Option<()> {
        let algorithm = self.algorithm_index()?;
        let (target, capacity) = self.page_span(page)?;
        if count == 0 || count as usize > capacity {
            return None;
        }
        // SAFETY: page_span found a live page and the count fits its storage.
        unsafe {
            if (*target).num_params != count {
                (*target).num_params = count;
                NT_updateParameterPages(algorithm);
            }
        }
        Some(())
    }

    /// Replace a page's visible indices within its original metadata allocation.
    /// The page's name, group, and backing address stay fixed.
    pub fn set_page_parameter_indices(&mut self, page: usize, indices: &[u8]) -> Option<()> {
        self.update_page(page, None, indices)
    }

    /// Replace a page's title and visible indices with a single host refresh.
    /// The page's group and backing address stay fixed.
    pub fn set_named_page(
        &mut self,
        page: usize,
        name: super::metadata::Name,
        indices: &[u8],
    ) -> Option<()> {
        self.update_page(page, Some(name), indices)
    }

    fn update_page(
        &mut self,
        page: usize,
        name: Option<super::metadata::Name>,
        indices: &[u8],
    ) -> Option<()> {
        let algorithm = self.algorithm_index()?;
        let (target, capacity) = self.page_span(page)?;
        let count = u8::try_from(indices.len()).ok()?;
        let parameters = unsafe { (*self.raw).parameter_count };
        if count == 0
            || indices.len() > capacity
            || indices.iter().any(|&index| index as usize >= parameters)
        {
            return None;
        }
        // SAFETY: the builder reserved and initialized the entire span. The
        // indices are instance-owned and unavailable to callers as references.
        // Publish all changes before notifying the host, which may reenter.
        unsafe {
            let destination = (*target).params.cast_mut();
            let name = name.map_or((*target).name, super::metadata::Name::as_ptr);
            if (*target).name != name
                || (*target).num_params != count
                || slice::from_raw_parts(destination, indices.len()) != indices
            {
                ptr::copy_nonoverlapping(indices.as_ptr(), destination, indices.len());
                (*target).name = name;
                (*target).num_params = count;
                NT_updateParameterPages(algorithm);
            }
        }
        Some(())
    }

    fn page_span(&self, page: usize) -> Option<(*mut NtParameterPage, usize)> {
        // SAFETY: Context is admitted for a live instance. The metadata builder
        // reserves nonempty page spans consecutively in the same allocation.
        unsafe {
            let total = (*self.raw).pages.num_pages as usize;
            if page >= total {
                return None;
            }
            let pages = (*self.raw).pages.pages.cast_mut();
            let target = pages.add(page);
            let end = if page + 1 == total {
                (*self.raw).page_indices_end
            } else {
                (*pages.add(page + 1)).params
            };
            Some((target, end.offset_from((*target).params) as usize))
        }
    }

    /// Send a complete SysEx message from an audio callback. Include F0 and
    /// seven-bit payload bytes; the host appends F7 synchronously.
    pub fn send_midi_sysex(&mut self, destination: u32, message: &[u8]) -> bool {
        if destination == 0
            || destination & !(DESTINATION_INTERNAL | DESTINATION_BREAKOUT | DESTINATION_USB) != 0
            || message.first() != Some(&0xf0)
            || message[1..].iter().any(|&byte| byte >= 0x80)
        {
            return false;
        }
        let Ok(count) = u32::try_from(message.len()) else {
            return false;
        };
        // SAFETY: audio callback capability, validated MIDI data and synchronous
        // host consumption of this borrowed byte buffer.
        unsafe {
            NT_sendMidiSysEx(destination, message.as_ptr(), count, true);
        }
        true
    }
}

/// Construction-only builder; only the framework can create it. Safe plugins
/// cannot replace its buffers or publish uninitialized/raw pointer metadata.
pub struct Metadata<'a> {
    parameters: &'a mut [MaybeUninit<NtParameter>],
    pages: &'a mut [MaybeUninit<NtParameterPage>],
    indices: &'a mut [MaybeUninit<u8>],
    initialized: [u32; 8],
    initialized_count: usize,
    page_count: usize,
    used: usize,
}
impl Metadata<'_> {
    pub fn parameter_count(&self) -> usize {
        self.parameters.len()
    }
    pub fn set_parameter(&mut self, index: usize, definition: Definition) -> Option<()> {
        let raw = definition.raw();
        self.parameters.get_mut(index)?.write(raw);
        let word = self.initialized.get_mut(index / 32)?;
        let mask = 1u32 << (index % 32);
        if *word & mask == 0 {
            *word |= mask;
            self.initialized_count += 1;
        }
        Some(())
    }
    pub fn add_page(&mut self, name: &'static CStr, group: u8, indices: &[u8]) -> Option<()> {
        self.add_named_page(super::metadata::Name::new(name), group, indices)
    }
    /// Add a page using a compact name from a static name table.
    pub fn add_named_page(
        &mut self,
        name: super::metadata::Name,
        group: u8,
        indices: &[u8],
    ) -> Option<()> {
        if indices.is_empty()
            || indices.len() > u8::MAX as usize
            || indices
                .iter()
                .any(|&index| index as usize >= self.parameters.len())
        {
            return None;
        }
        let end = self.used.checked_add(indices.len())?;
        let destination = self.indices.get_mut(self.used..end)?;
        for (slot, &index) in destination.iter_mut().zip(indices) {
            slot.write(index);
        }
        self.pages.get_mut(self.page_count)?.write(NtParameterPage {
            name: name.as_ptr(),
            num_params: indices.len() as u8,
            group,
            unused: [0; 2],
            params: destination.as_mut_ptr().cast(),
        });
        self.page_count += 1;
        self.used = end;
        Some(())
    }
    fn finish(&self) -> Option<usize> {
        if self.initialized_count != self.parameters.len() {
            return None;
        }
        Some(self.page_count)
    }
}

struct InstanceLayout {
    allocation: Layout,
    parameters: usize,
    pages: usize,
    indices: usize,
    regions: usize,
    extra_regions: usize,
    shared: usize,
}
impl InstanceLayout {
    #[cfg(test)]
    fn new<S: Copy, V: Copy, M: StateMemory<S>>(config: Configuration) -> Option<Self> {
        Self::with_extra::<S, V, M, ()>(config, 0)
    }
    #[inline(always)]
    fn with_extra<S: Copy, V: Copy, M: StateMemory<S>, E: ExtraRegionLayout>(
        config: Configuration,
        extra_count: usize,
    ) -> Option<Self> {
        if !E::ENABLED && extra_count != 0 {
            return None;
        }
        if config.parameters > 256 || config.pages > u32::MAX as usize {
            return None;
        }
        let (layout, parameters) = Layout::new::<Storage<S, M, E>>()
            .extend(Layout::array::<NtParameter>(config.parameters).ok()?)
            .ok()?;
        let (layout, pages) = layout
            .extend(Layout::array::<NtParameterPage>(config.pages).ok()?)
            .ok()?;
        let (layout, indices) = layout
            .extend(Layout::array::<u8>(config.page_indices).ok()?)
            .ok()?;
        let (layout, regions) = layout
            .extend(Layout::array::<V>(config.regions).ok()?)
            .ok()?;
        let (layout, extra_regions) = layout
            .extend(Layout::array::<E::Element>(extra_count).ok()?)
            .ok()?;
        let (allocation, shared) = if E::SHARED {
            layout
                .extend(Layout::new::<super::background::SharedSlot<E::Shared>>())
                .ok()?
        } else {
            (layout, 0)
        };
        if allocation.size() > u32::MAX as usize || M::dtc_size() > u32::MAX as usize {
            return None;
        }
        Some(Self {
            allocation,
            parameters,
            pages,
            indices,
            regions,
            extra_regions,
            shared,
        })
    }
}

pub struct Registration<P: Plugin, const N: usize>(PhantomData<P>);
impl<P: Plugin, const N: usize> Registration<P, N> {
    // Keep address-taken callbacks in a relocation-friendly constant table.
    // Volatile reads avoid LLVM lowering direct function-address materialization
    // to GOT_PREL, which the NT object loader does not support.
    const BACKGROUND_CALLBACKS: (AudioWorker, LargeSysExFetch, LargeSysExComplete) = (
        if P::AUDIO_WORKER_IN_DRAM {
            Self::audio_worker_in_dram
        } else {
            Self::audio_worker
        },
        Self::sysex_fetch,
        Self::sysex_complete,
    );
    const STATIC_DRAM_DESCRIPTOR: Option<&'static SharedStaticDram<P>> = P::SHARED_STATIC_DRAM;

    #[inline(always)]
    fn static_dram_descriptor() -> Option<&'static SharedStaticDram<P>> {
        if P::SHARED_STATIC_DRAM.is_some() {
            // Like BACKGROUND_CALLBACKS, retain the relocation in a constant
            // table instead of materializing the address with GOT_PREL.
            unsafe { ptr::read_volatile(&Self::STATIC_DRAM_DESCRIPTOR) }
        } else {
            None
        }
    }
    const SPECS: [NtSpecification; N] = {
        assert!(N == P::SPECIFICATIONS.len());
        let mut result = [NtSpecification {
            name: ptr::null(),
            min: 0,
            max: 0,
            default: 0,
            kind: 0,
        }; N];
        let mut i = 0;
        while i < N {
            let spec = &P::SPECIFICATIONS[i];
            assert!(spec.min <= spec.default && spec.default <= spec.max);
            assert!(spec.kind >= TYPE_GENERIC && spec.kind <= TYPE_BOOLEAN);
            result[i] = NtSpecification {
                name: spec.name.as_ptr(),
                min: spec.min,
                max: spec.max,
                default: spec.default,
                kind: spec.kind,
            };
            i += 1;
        }
        result
    };
    pub(crate) const FACTORY: NtFactory = NtFactory {
        audio_worker_stack_size: P::AUDIO_WORKER_STACK_SIZE,
        serialise_parameters: if P::PARAMETER_PRESETS {
            assert!(
                P::API_VERSION >= API_VERSION_17,
                "custom parameter presets require API 17"
            );
            Some(if P::SERIALIZATION_IN_DRAM {
                Self::serialise_parameters_in_dram
            } else {
                Self::serialise_parameters
            })
        } else {
            None
        },
        deserialise_parameters: if P::PARAMETER_PRESETS {
            Some(if P::SERIALIZATION_IN_DRAM {
                Self::deserialise_parameters_in_dram
            } else {
                Self::deserialise_parameters
            })
        } else {
            None
        },
        guid: P::GUID,
        name: P::NAME.as_ptr(),
        description: P::DESCRIPTION.as_ptr(),
        tags: P::TAGS,
        num_specifications: N as u32,
        specifications: Self::SPECS.as_ptr(),
        calculate_static_requirements: if P::STATIC_INITIALIZATION {
            Some(if P::INITIALIZATION_IN_DRAM {
                Self::calculate_static_requirements_in_dram
            } else {
                Self::calculate_static_requirements
            })
        } else {
            None
        },
        initialise: if P::STATIC_INITIALIZATION {
            Some(if P::INITIALIZATION_IN_DRAM {
                Self::initialise_in_dram
            } else {
                Self::initialise
            })
        } else {
            None
        },
        calculate_requirements: Some(if P::INITIALIZATION_IN_DRAM {
            Self::calculate_requirements_in_dram
        } else {
            Self::calculate_requirements
        }),
        construct: Some(if P::INITIALIZATION_IN_DRAM {
            Self::construct_in_dram
        } else {
            Self::construct
        }),
        parameter_changed: Some(Self::parameter_changed),
        step: Some(Self::step),
        draw: Some(if P::DRAWING_IN_DRAM {
            Self::draw_in_dram
        } else {
            Self::draw
        }),
        midi_realtime: if P::MIDI {
            Some(Self::midi_realtime)
        } else {
            None
        },
        midi_message: if P::MIDI {
            Some(Self::midi_message)
        } else {
            None
        },
        has_custom_ui: if P::CUSTOM_UI != 0 {
            Some(Self::has_custom_ui)
        } else {
            None
        },
        custom_ui: if P::CUSTOM_UI != 0 {
            Some(Self::custom_ui)
        } else {
            None
        },
        setup_ui: if P::CUSTOM_UI != 0 {
            Some(Self::setup_ui)
        } else {
            None
        },
        serialise: if P::PRESETS {
            Some(if P::SERIALIZATION_IN_DRAM {
                Self::serialise_in_dram
            } else {
                Self::serialise
            })
        } else {
            None
        },
        deserialise: if P::PRESETS {
            Some(if P::SERIALIZATION_IN_DRAM {
                Self::deserialise_in_dram
            } else {
                Self::deserialise
            })
        } else {
            None
        },
        midi_sysex: if P::MIDI_SYSEX {
            Some(Self::midi_sysex)
        } else {
            None
        },
        parameter_ui_prefix: if P::PARAMETER_TEXT {
            Some(Self::prefix)
        } else {
            None
        },
        parameter_string: if P::PARAMETER_TEXT {
            Some(Self::parameter_string)
        } else {
            None
        },
        string_parameter_buffer: if P::STRING_PARAMETERS {
            Some(Self::string_parameter_buffer)
        } else {
            None
        },
    };
    pub fn entry(selector: u8, data: u32) -> usize {
        match selector {
            SELECTOR_VERSION => P::API_VERSION,
            SELECTOR_NUM_FACTORIES => 1,
            SELECTOR_FACTORY_INFO if data == 0 => &Self::FACTORY as *const NtFactory as usize,
            _ => 0,
        }
    }
    unsafe fn specs<'a>(raw: *const i32) -> Option<&'a [i32]> {
        let specs = if N == 0 {
            &[]
        } else {
            // SAFETY: the host supplies N readable specifications, per the factory.
            unsafe { slice::from_raw_parts(raw, N) }
        };
        if specs
            .iter()
            .zip(P::SPECIFICATIONS)
            .any(|(&value, spec)| value < spec.min || value > spec.max)
        {
            return None;
        }
        Some(specs)
    }
    pub fn alignment(specs: &[i32]) -> Option<usize> {
        Some(
            InstanceLayout::with_extra::<P::State, P::Region, P::StateMemory, P::ExtraRegions>(
                P::configuration(specs)?,
                P::extra_region_count(specs),
            )?
            .allocation
            .align(),
        )
    }
    crate::nt_dram_section! {
        /// # Safety
        /// Same live algorithm pointer requirements as draw.
        unsafe extern "C" fn draw_in_dram(base: *mut NtAlgorithm) -> bool {
            unsafe { Self::draw(base) }
        }
    }
    crate::nt_dram_section! {
        /// # Safety
        /// Same writable requirements argument as calculate_static_requirements.
        unsafe extern "C" fn calculate_static_requirements_in_dram(req: *mut NtStaticRequirements) {
            unsafe { Self::calculate_static_requirements(req); }
        }

        /// # Safety
        /// Same exclusive host allocation requirements as initialise.
        unsafe extern "C" fn initialise_in_dram(mem: *mut NtStaticMemoryPtrs, req: *const NtStaticRequirements) {
            unsafe { Self::initialise(mem, req); }
        }

        /// # Safety
        /// Same host argument requirements as calculate_requirements.
        unsafe extern "C" fn calculate_requirements_in_dram(
            req: *mut NtAlgorithmRequirements,
            specs: *const i32,
        ) {
            unsafe { Self::calculate_requirements(req, specs); }
        }

        /// # Safety
        /// Same host memory and argument requirements as construct.
        unsafe extern "C" fn construct_in_dram(
            mem: *const NtAlgorithmMemoryPtrs,
            req: *const NtAlgorithmRequirements,
            specs: *const i32,
        ) -> *mut NtAlgorithm {
            unsafe { Self::construct(mem, req, specs) }
        }

        /// # Safety
        /// Same live-instance and host-stream requirements as serialise.
        unsafe extern "C" fn serialise_in_dram(base: *mut NtAlgorithm, stream: *mut NtJsonStream) {
            unsafe { Self::serialise(base, stream); }
        }

        /// # Safety
        /// Same live-instance and host-parser requirements as deserialise.
        unsafe extern "C" fn deserialise_in_dram(base: *mut NtAlgorithm, parse: *mut NtJsonParse) -> bool {
            unsafe { Self::deserialise(base, parse) }
        }

        /// # Safety
        /// Same live-instance and host-stream requirements as serialise_parameters.
        unsafe extern "C" fn serialise_parameters_in_dram(base: *mut NtAlgorithm, stream: *mut NtJsonStream) {
            unsafe { Self::serialise_parameters(base, stream); }
        }

        /// # Safety
        /// Same live-instance and host-parser requirements as deserialise_parameters.
        unsafe extern "C" fn deserialise_parameters_in_dram(base: *mut NtAlgorithm, parse: *mut NtJsonParse) -> bool {
            unsafe { Self::deserialise_parameters(base, parse) }
        }

    }

    /// # Safety
    /// The host provides a writable requirements record during scan/loading.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn calculate_static_requirements(req: *mut NtStaticRequirements) {
        let requirements = P::calculate_static_requirements();
        unsafe {
            ptr::write(
                req,
                NtStaticRequirements {
                    dram: requirements.dram,
                },
            );
        }
    }

    /// # Safety
    /// mem/req are valid records; dram identifies an exclusive writable allocation
    /// of req.dram bytes. For shared static DRAM, the host serializes initialise
    /// with all callbacks and keeps the allocation live until they finish.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn initialise(
        mem: *mut NtStaticMemoryPtrs,
        req: *const NtStaticRequirements,
    ) {
        let resource = Self::static_dram_descriptor();
        if let Some(resource) = resource {
            resource.clear();
        }
        let bytes = unsafe { (*req).dram as usize };
        if bytes > isize::MAX as usize {
            return;
        }
        let dram = if bytes == 0 {
            &mut []
        } else {
            let pointer = unsafe { (*mem).dram };
            if pointer.is_null() {
                return;
            }
            // Initialize every byte before exposing a readable safe slice.
            unsafe {
                ptr::write_bytes(pointer, 0, bytes);
                slice::from_raw_parts_mut(pointer, bytes)
            }
        };
        let pointer = dram.as_mut_ptr();
        P::initialise(StaticMemory { dram });
        if bytes != 0 {
            if let Some(resource) = resource {
                // SAFETY: the plugin's exclusive initialization has finished.
                // The host retains the allocation across all worker callbacks.
                unsafe { resource.publish(pointer, bytes) };
            }
        }
    }

    /// # Safety
    /// Called only by the C++ host with the factory's valid callback arguments.
    // Inline into the optional DRAM entry point so its body has that placement.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn calculate_requirements(
        req: *mut NtAlgorithmRequirements,
        specs: *const i32,
    ) {
        let mut result = NtAlgorithmRequirements {
            num_parameters: 0,
            sram: 0,
            dram: 0,
            dtc: 0,
            itc: 0,
        };
        // SAFETY: host callback supplies readable specs and a writable result.
        if let Some((config, layout, dram)) = unsafe { Self::specs(specs) }.and_then(|specs| {
            let config = P::configuration(specs)?;
            let layout =
                InstanceLayout::with_extra::<P::State, P::Region, P::StateMemory, P::ExtraRegions>(
                    config,
                    P::extra_region_count(specs),
                )?;
            let rate = if <P::ExtraRegions as ExtraRegionLayout>::Dram::ENABLED {
                super::sample_rate()
            } else {
                0
            };
            Some((
                config,
                layout,
                <P::ExtraRegions as ExtraRegionLayout>::Dram::bytes(
                    P::dram_buffer_count(specs),
                    |index| P::dram_buffer_len_at(specs, rate, index),
                )?,
            ))
        }) {
            result.num_parameters = config.parameters as u32;
            result.sram = layout.allocation.size() as u32;
            result.dram = dram;
            result.dtc = P::StateMemory::dtc_size() as u32;
        }
        unsafe {
            ptr::write(req, result);
        }
    }
    /// # Safety
    /// The host supplies valid request structures and exclusive construction RAM.
    // Only the optional DRAM entry point calls this directly in production;
    // default factories retain this function as their ordinary C ABI entry.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn construct(
        mem: *const NtAlgorithmMemoryPtrs,
        req: *const NtAlgorithmRequirements,
        specs: *const i32,
    ) -> *mut NtAlgorithm {
        // SAFETY: callback pointer arguments are supplied by the host.
        let Some(specs) = (unsafe { Self::specs(specs) }) else {
            return ptr::null_mut();
        };
        let Some(config) = P::configuration(specs) else {
            return ptr::null_mut();
        };
        let extra_count = P::extra_region_count(specs);
        let Some(layout) =
            InstanceLayout::with_extra::<P::State, P::Region, P::StateMemory, P::ExtraRegions>(
                config,
                extra_count,
            )
        else {
            return ptr::null_mut();
        };
        let (ram, bytes, parameter_count) = unsafe {
            (
                (*mem).sram,
                (*req).sram as usize,
                (*req).num_parameters as usize,
            )
        };
        if parameter_count != config.parameters {
            return ptr::null_mut();
        }
        if ram.is_null()
            || bytes < layout.allocation.size()
            || ram as usize % layout.allocation.align() != 0
        {
            return ptr::null_mut();
        }
        let raw = ram.cast::<Storage<P::State, P::StateMemory, P::ExtraRegions>>();
        // SAFETY: checked aligned allocation layout, exclusively available here.
        let (parameters, pages, indices, regions) = unsafe {
            (
                ram.add(layout.parameters).cast::<NtParameter>(),
                ram.add(layout.pages).cast::<NtParameterPage>(),
                ram.add(layout.indices),
                ram.add(layout.regions).cast::<P::Region>(),
            )
        };
        for index in 0..config.regions {
            // SAFETY: each disjoint aligned region slot is initialized in place.
            let mut destination = unsafe { RegionInitializer::new(regions.add(index)) };
            if P::initialize_region(&mut destination, specs, index).is_none()
                || !destination.initialized
            {
                return ptr::null_mut();
            }
        }
        let extra = unsafe {
            ram.add(layout.extra_regions)
                .cast::<<P::ExtraRegions as ExtraRegionLayout>::Element>()
        };
        for index in 0..extra_count {
            // SAFETY: layout checked the full array's size/alignment and its
            // disjointness from state, primary regions and metadata.
            let mut destination = unsafe { RegionInitializer::new(extra.add(index)) };
            if P::initialize_extra_region(&mut destination, specs, index).is_none()
                || !destination.initialized
            {
                return ptr::null_mut();
            }
        }
        let callbacks = if P::ExtraRegions::SHARED {
            Some(unsafe { ptr::read_volatile(&Self::BACKGROUND_CALLBACKS) })
        } else {
            None
        };
        if let Some((_, fetch, complete)) = callbacks {
            let shared = unsafe {
                ram.add(layout.shared).cast::<super::background::SharedSlot<
                <P::ExtraRegions as ExtraRegionLayout>::Shared>>()
            };
            // Initialize only the value through the safe plugin initializer, then
            // the atomic and request fields directly; no aggregate stack copy.
            if unsafe {
                super::background::SharedSlot::initialize(
                    shared,
                    |destination| P::initialize_shared_resources(destination, specs),
                    fetch,
                    complete,
                )
            }
            .is_none()
            {
                return ptr::null_mut();
            }
        }
        let mut metadata = Metadata {
            // SAFETY: these checked layout regions are disjoint and uninitialized.
            parameters: unsafe { slice::from_raw_parts_mut(parameters.cast(), config.parameters) },
            pages: unsafe { slice::from_raw_parts_mut(pages.cast(), config.pages) },
            indices: unsafe { slice::from_raw_parts_mut(indices.cast(), config.page_indices) },
            initialized: [0; 8],
            initialized_count: 0,
            page_count: 0,
            used: 0,
        };
        if P::metadata(specs, &mut metadata).is_none() {
            return ptr::null_mut();
        }
        let Some(page_count) = metadata.finish() else {
            return ptr::null_mut();
        };
        let used_indices = metadata.used;
        let sample_rate = super::sample_rate();
        // SAFETY: the host supplies exclusive instance DRAM; the bank checks
        // the requested length/alignment before initializing or exposing it.
        let Some(dram) = (unsafe {
            <P::ExtraRegions as ExtraRegionLayout>::Dram::initialize(
                (*mem).dram,
                (*req).dram,
                P::dram_buffer_count(specs),
                |index| P::dram_buffer_len_at(specs, sample_rate, index),
            )
        }) else {
            return ptr::null_mut();
        };
        // SAFETY: checked exclusive construction allocation. The initializer
        // never exposes uninitialized S and success requires every field written.
        let initialized = unsafe {
            P::StateMemory::initialize_at(
                ptr::addr_of_mut!((*raw).state),
                (*mem).dtc,
                (*req).dtc as usize,
                |destination| {
                    let mut writer = RegionInitializer::new(destination);
                    P::initialize_state(&mut writer, specs, sample_rate)?;
                    writer.initialized.then_some(())
                },
            )
        };
        if initialized.is_none() {
            return ptr::null_mut();
        }
        // SAFETY: disjoint checked fields; publish only after state and metadata
        // initialization succeed. No whole-Storage value is placed on the stack.
        unsafe {
            ptr::write(
                ptr::addr_of_mut!((*raw).base),
                NtAlgorithm {
                    parameters,
                    parameter_pages: ptr::addr_of!((*raw).pages),
                    v: ptr::null(),
                    v_including_common: ptr::null(),
                },
            );
            ptr::write(
                ptr::addr_of_mut!((*raw).pages),
                NtParameterPages {
                    num_pages: page_count as u32,
                    pages,
                },
            );
            ptr::write(ptr::addr_of_mut!((*raw).parameter_count), config.parameters);
            ptr::write(
                ptr::addr_of_mut!((*raw).page_indices_end),
                indices.add(used_indices),
            );
            ptr::write(ptr::addr_of_mut!((*raw).dram), dram);
            ptr::write(ptr::addr_of_mut!((*raw).region_count), config.regions);
            ptr::write(ptr::addr_of_mut!((*raw).region_offset), layout.regions);
            ptr::write(
                ptr::addr_of_mut!((*raw).extra),
                P::ExtraRegions::descriptor(layout.extra_regions, extra_count),
            );
            ptr::write(
                ptr::addr_of_mut!((*raw).shared),
                P::ExtraRegions::shared_descriptor(
                    layout.shared,
                    if P::AUDIO_WORKER_STACK_SIZE == 0 {
                        None
                    } else {
                        callbacks.map(|value| value.0)
                    },
                ),
            );
        }
        raw.cast()
    }
    crate::nt_dram_section! {
        unsafe extern "C" fn audio_worker_in_dram(base: *mut NtAlgorithm, data: u32) {
            unsafe { Self::audio_worker(base, data); }
        }
    }
    unsafe extern "C" fn audio_worker(base: *mut NtAlgorithm, data: u32) {
        let raw = base.cast::<Storage<P::State, P::StateMemory, P::ExtraRegions>>();
        let (offset, _) = P::ExtraRegions::shared_parts(unsafe { &(*raw).shared }).unwrap();
        let slot = unsafe {
            &*raw.cast::<u8>().add(offset)
            .cast::<super::background::SharedSlot<<P::ExtraRegions as ExtraRegionLayout>::Shared>>()
        };
        // Reservation owns this value from successful submission through return.
        unsafe {
            let buffers = &*ptr::addr_of!((*raw).dram);
            slot.run(|value| {
                if let Some(resource) = Self::static_dram_descriptor() {
                    // The live worker belongs to the same factory that published
                    // the allocation. It cannot retain the callback-scoped view.
                    resource.with_view(|view| {
                        P::audio_worker_with_static_dram(value, data, buffers, view)
                    });
                } else {
                    P::audio_worker_with_dram(value, data, buffers);
                }
            });
        }
    }
    unsafe extern "C" fn sysex_fetch(
        data: *mut core::ffi::c_void,
        bytes: *mut *const u8,
        count: *mut u32,
        end: *mut bool,
    ) {
        let slot = unsafe {
            &*data.cast::<super::background::SharedSlot<
            <P::ExtraRegions as ExtraRegionLayout>::Shared>>()
        };
        let chunk = P::large_sysex_chunk(unsafe { slot.reserved_value() });
        // Check the ABI length; invalid oversized chunks terminate the message.
        let length = u32::try_from(chunk.bytes.len());
        unsafe {
            *bytes = chunk.bytes.as_ptr();
            *count = length.unwrap_or(0);
            *end = chunk.end || length.is_err();
        }
    }
    unsafe extern "C" fn sysex_complete(data: *mut core::ffi::c_void) {
        let slot = unsafe {
            &*data.cast::<super::background::SharedSlot<
            <P::ExtraRegions as ExtraRegionLayout>::Shared>>()
        };
        slot.release();
    }
    /// # Safety
    /// base is this registration's live host instance; v/metadata are initialized.
    pub(crate) unsafe extern "C" fn parameter_changed(base: *mut NtAlgorithm, p: i32) {
        let mut context = unsafe { Context::admit(base) };
        P::parameter_changed(&mut context, p);
    }
    /// # Safety
    /// The host supplies a live instance and disjoint contiguous LAST_BUS audio buffers.
    pub(crate) unsafe extern "C" fn step(
        base: *mut NtAlgorithm,
        buses: *mut f32,
        frames_by_4: i32,
    ) {
        let Some(frames) = usize::try_from(frames_by_4)
            .ok()
            .and_then(|n| n.checked_mul(4))
        else {
            return;
        };
        let Some(length) = frames.checked_mul(LAST_BUS) else {
            return;
        };
        if frames == 0
            || buses.is_null()
            || length > isize::MAX as usize / core::mem::size_of::<f32>()
        {
            return;
        }
        // SAFETY: checked representable length; actual allocation is a host contract.
        let (mut context, samples) = unsafe {
            (
                Context::admit(base),
                slice::from_raw_parts_mut(buses, length),
            )
        };
        P::step(&mut context, samples, frames);
    }
    /// # Safety
    /// Active host drawing callback with a live matching instance.
    pub(crate) unsafe extern "C" fn draw(base: *mut NtAlgorithm) -> bool {
        let (mut context, canvas) = unsafe { (Context::admit(base), Canvas::new()) };
        P::draw(&mut context, canvas)
    }
    unsafe extern "C" fn has_custom_ui(base: *mut NtAlgorithm) -> u32 {
        let mut context = unsafe { Context::admit(base) };
        P::has_custom_ui(&mut context) & P::CUSTOM_UI
    }
    /// # Safety
    /// Live matching instance and readable host event.
    pub(crate) unsafe extern "C" fn custom_ui(base: *mut NtAlgorithm, data: *const NtUiData) {
        let (mut context, event) = unsafe { (Context::admit(base), ptr::read(data)) };
        P::custom_ui(&mut context, &event);
    }
    /// # Safety
    /// Live matching instance and writable storage for three pot values.
    pub(crate) unsafe extern "C" fn setup_ui(base: *mut NtAlgorithm, pots: *mut NtFloat3) {
        let mut context = unsafe { Context::admit(base) };
        let values = P::setup_ui(&mut context).map(|value| {
            if value.is_finite() {
                value.clamp(0.0, 1.0)
            } else {
                0.5
            }
        });
        unsafe {
            ptr::write(pots, values);
        }
    }
    /// # Safety
    /// Live matching instance and exclusive host JSON stream for this callback.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn serialise(base: *mut NtAlgorithm, stream: *mut NtJsonStream) {
        let (mut context, mut writer) = unsafe { (Context::admit(base), JsonWriter::new(stream)) };
        P::serialise(&mut context, &mut writer);
    }
    /// # Safety
    /// Live matching instance and exclusive host JSON parser for this callback.
    #[inline(always)]
    pub(crate) unsafe extern "C" fn deserialise(
        base: *mut NtAlgorithm,
        parse: *mut NtJsonParse,
    ) -> bool {
        let (mut context, mut reader) = unsafe { (Context::admit(base), JsonReader::new(parse)) };
        P::deserialise(&mut context, &mut reader)
    }
    /// # Safety
    /// Called by firmware for a live matching instance with an exclusive parameter preset stream.
    #[inline(always)]
    unsafe extern "C" fn serialise_parameters(base: *mut NtAlgorithm, stream: *mut NtJsonStream) {
        let (mut context, mut writer) = unsafe { (Context::admit(base), JsonWriter::new(stream)) };
        P::serialise_parameters(&mut context, &mut writer);
    }

    /// # Safety
    /// Called by firmware for a live matching instance with an exclusive parameter preset parser.
    #[inline(always)]
    unsafe extern "C" fn deserialise_parameters(
        base: *mut NtAlgorithm,
        parse: *mut NtJsonParse,
    ) -> bool {
        let (mut context, mut reader) = unsafe { (Context::admit(base), JsonReader::new(parse)) };
        P::deserialise_parameters(&mut context, &mut reader)
    }

    /// # Safety
    /// Live matching instance and host prefix buffer of at least the API's minimum size.
    pub(crate) unsafe extern "C" fn prefix(
        base: *mut NtAlgorithm,
        p: i32,
        buffer: *mut c_char,
    ) -> i32 {
        let (mut context, buffer) = unsafe {
            (
                Context::admit(base),
                slice::from_raw_parts_mut(buffer, PARAMETER_UI_PREFIX_SIZE),
            )
        };
        let length = P::prefix(&mut context, p, buffer);
        finish_text(buffer, length)
    }
    /// # Safety
    /// Live matching instance and host string buffer of at least the API's minimum size.
    pub(crate) unsafe extern "C" fn parameter_string(
        base: *mut NtAlgorithm,
        p: i32,
        v: i32,
        buffer: *mut c_char,
    ) -> i32 {
        let (mut context, buffer) = unsafe {
            (
                Context::admit(base),
                slice::from_raw_parts_mut(buffer, PARAMETER_STRING_SIZE),
            )
        };
        let length = P::parameter_string(&mut context, p, v, buffer);
        finish_text(buffer, length)
    }
    unsafe extern "C" fn midi_realtime(base: *mut NtAlgorithm, byte: u8) {
        let mut context = unsafe { Context::admit(base) };
        P::midi_realtime(&mut context, byte);
    }
    unsafe extern "C" fn midi_message(base: *mut NtAlgorithm, status: u8, data1: u8, data2: u8) {
        let mut context = unsafe { Context::admit(base) };
        P::midi_message(&mut context, status, data1, data2);
    }
    /// # Safety
    /// The host supplies count readable bytes for the duration of the callback.
    unsafe extern "C" fn midi_sysex(message: *const u8, count: u32) {
        let count = count as usize;
        if count > isize::MAX as usize || (count != 0 && message.is_null()) {
            return;
        }
        let bytes = if count == 0 {
            &[]
        } else {
            // SAFETY: checked representable nonempty length and host lifetime.
            unsafe { slice::from_raw_parts(message, count) }
        };
        P::midi_sysex(bytes);
    }
    /// # Safety
    /// Live matching instance and writable pointer output. The host consumes
    /// the returned initialized buffer synchronously, without retaining it or
    /// reentering the plugin while accessing its borrowed state.
    unsafe extern "C" fn string_parameter_buffer(
        base: *mut NtAlgorithm,
        p: i32,
        output: *mut *mut c_char,
    ) -> i32 {
        if output.is_null() {
            return 0;
        }
        unsafe { *output = ptr::null_mut() };
        let mut context = unsafe { Context::admit(base) };
        if p < 0 || p as usize >= unsafe { (*context.raw).parameter_count } {
            return 0;
        }
        let Some(buffer) = P::string_parameter_buffer(&mut context, p) else {
            return 0;
        };
        let Ok(length) = i32::try_from(buffer.len()) else {
            return 0;
        };
        let Some(last) = buffer.last_mut() else {
            return 0;
        };
        *last = 0;
        // SAFETY: the trait borrow ties this initialized allocation to the
        // live context; the host's documented non-retention contract applies.
        unsafe { *output = buffer.as_mut_ptr().cast() };
        length
    }
}

/// All export and panic-handler attributes are emitted by the API crate's macro,
/// so a plugin can enforce forbid(unsafe_code), including its registration source.
#[macro_export]
macro_rules! export_plugin {
    ($plugin:ty) => {
        #[no_mangle]
        pub extern "C" fn pluginEntry(selector: u8, data: u32) -> usize {
            $crate::api::plugin::Registration::<
                $plugin,
                { <$plugin as $crate::api::plugin::Plugin>::SPECIFICATIONS.len() },
            >::entry(selector, data)
        }
        #[cfg(not(test))]
        #[panic_handler]
        fn plugin_panic(_: &core::panic::PanicInfo) -> ! {
            loop {}
        }
    };
}
#[inline(always)]
fn finish_text(buffer: &mut [c_char], length: i32) -> i32 {
    if let Ok(index) = usize::try_from(length) {
        if let Some(terminator) = buffer.get_mut(index) {
            *terminator = 0;
            return length;
        }
    }
    if let Some(first) = buffer.first_mut() {
        *first = 0;
    }
    0
}
