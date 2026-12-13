# Disting NT safe Rust API

`distingnt-api` is the safe plugin-facing crate. Its private dependency,
`distingnt-sys`, owns raw header bindings, C++ shims and native build tooling.
Production plugins declare only the API dependency:

```toml
[dependencies]
distingnt-api = { path = "../distingnt-api" }
```

There are no public raw modules, host FFI functions or pointer-bearing ABI
struct re-exports. Scalar constants, GUID helpers and pointer-free UI event
values remain available at the crate root. Raw clients explicitly depend on
`distingnt-sys` instead.

## Framework and adapters

Implement `api::plugin::Plugin` with ordinary State/Region values, a StateMemory
policy, factory specifications, validated metadata and safe callbacks. Invoke
`export_plugin!(YourPlugin)` in a no_std crate enforcing forbid(unsafe_code).
See Window Comparator's plugin.rs and Monosynth's lib.rs for complete examples.

Every plugin must implement `Plugin::initialize_state` and
`Plugin::initialize_region`. Both receive a `RegionInitializer` pointing at the
final host allocation. Use `initialize_region!(destination, State { field: value,
... })` for structs, `destination.set(value)` for scalar/unit states, and
`destination.fill(value)` or `fill_with(|index| value)` for array states. The
macro checks that every struct field is supplied. Plugins retain
`forbid(unsafe_code)`; pointer admission and raw writes remain inside the API.
Success without completed initialization is rejected before publishing the
instance, including for preallocated regions.

`Configuration::regions` specifies the number of additional preallocated
regions, each holding one object of the plugin's `Region` type. The API lays
these objects out as a fixed-size array in the host-provided RAM and calls
`initialize_region` once per object. `Context::regions()`/`regions_mut()` and
`Processing::regions` expose that initialized array. These are memory regions,
not musical voices; a plugin needing no additional objects specifies zero.

Plugins also declare `type ExtraRegions = ();` when no second array is needed.
This opt-out has a zero-sized descriptor, so existing plugins gain no instance
RAM cost. For two independently sized element types, select
`type ExtraRegions = api::plugin::ExtraRegions<T>;`, return the second count
from `extra_region_count(specifications)`, and initialize each element in
`initialize_extra_region`. Both arrays are included in the firmware SRAM request
using checked, disjoint, aligned layouts. `Context::extra_regions()` and
`Processing::extra_regions` expose the completed second array. Include the same
policy as the sixth `Context` type argument in that plugin's callback alias.
Counts are sampled once during construction; incomplete element initialization
or overflowing requirements fail before the instance is published.

For fixed arrays of aggregate objects inside State, use
`RegionInitializer::initialize_each` with an element initializer. This initializes
each object directly at its final address rather than returning an aggregate
through `fill_with`.

Construction requires the direct `initialize_state` and `initialize_region`
hooks; value-returning constructors and generic whole-state setters are unavailable. This is a required API migration for downstream plugins.
Instance state retains its selected SRAM/DTC placement; preallocated regions
remain in SRAM. This avoids whole-state construction temporaries, but individual
field constructors and other function locals can still use stack space.

Set `Plugin::INITIALIZATION_IN_DRAM = true` to select DRAM entry points for
requirements calculation and construction. It defaults to false for other
plugins. Their implementation bodies inline into the selected entry points;
packaging with `--dram-callees` also moves exclusive construction helpers while
retaining shared runtime helpers in ITC. This places code, not instance state.

`Plugin::SERIALIZATION_IN_DRAM` works the same way for the callbacks enabled
by `PRESETS` or `PARAMETER_PRESETS`. Both placement options default to false, are selected
independently per plugin, and keep section annotations inside the API. Plugin
callback implementations remain ordinary safe Rust methods.

Enable `STATIC_INITIALIZATION` to supply the optional factory-wide
`calculate_static_requirements() -> StaticRequirements` and
`initialise(StaticMemory<'_>)` hooks. Both follow `INITIALIZATION_IN_DRAM`,
including their exclusive callees. Requirements are measured in DRAM bytes.
The initializer receives a zeroed, writable slice covering exactly that
allocation; zero bytes permit a null host allocation. These hooks run during
scan/loading, separately from per-instance construction. Disabled hooks remain
None and compile away, as in the existing comparator and synth.

The initialization slice is callback-scoped. To read initialized DRAM in a
worker, opt in with a factory-owned `SharedStaticDram<Self>` descriptor in
`SHARED_STATIC_DRAM`. The registration publishes the allocation only after
`initialise` returns. `audio_worker_with_static_dram` receives an immutable
view scoped to that call. Both views support checked numeric element access.
The firmware must keep the allocation live and immutable through all callbacks
for that loaded factory and drain workers before reinitialization or teardown.

Every one of the current C++ factory's 20 callback endpoints is available through
`Plugin`. Required framework callbacks are registered automatically; optional
ones are enabled as follows:

| C++ callbacks | Rust hooks | Enable with |
| --- | --- | --- |
| calculateStaticRequirements, initialise | calculate_static_requirements, initialise | STATIC_INITIALIZATION |
| calculateRequirements, construct | configuration, initialize_state, initialize_region, metadata | Always supplied by the framework |
| parameterChanged, step, draw | parameter_changed, step, draw | Always supplied |
| midiRealtime, midiMessage | midi_realtime, midi_message | MIDI |
| hasCustomUi, customUi, setupUi | has_custom_ui, custom_ui, setup_ui | Nonzero CUSTOM_UI mask |
| serialise, deserialise | serialise, deserialise | PRESETS |
| serialiseParameters, deserialiseParameters | serialise_parameters, deserialise_parameters | PARAMETER_PRESETS (API 17) |
| midiSysEx | midi_sysex | MIDI_SYSEX |
| parameterUiPrefix, parameterString | prefix, parameter_string | PARAMETER_TEXT |
| stringParameterBuffer | string_parameter_buffer | STRING_PARAMETERS |

In the parameter preset callbacks, call `context.preset_parameters()` to
borrow the current algorithm's slot. Use `write_parameter` and `read_parameter`
to save and restore individual values inside a JSON structure of your choice.
The slot's `parameter_count()` includes firmware-defined parameters.
`parameter_offset()` is the slot index of the plugin's first parameter.
Handle all parameters when opting in. Plugins with existing presets should
also accept the firmware's default format on load.

`JsonReader::begin_array`, `begin_object`, `more`, and `skip_value` require
API 16. `more` advances past the container when it returns false.

`has_custom_ui` can inspect instance state to vary the overridden controls;
its result is limited to the declared `CUSTOM_UI` mask. Its default returns
the entire mask, preserving existing plugins' behavior.

`midi_sysex(&[u8])` receives the exact message bytes. This callback is
factory-wide: the C++ signature supplies no instance pointer. It is independent
of the per-instance channel/realtime `MIDI` option.

For editable text, use `UNIT_STRING` metadata and implement
`string_parameter_buffer` to return `Some(&mut context.state_mut().buffer)`
for the requested parameter, with a Copy byte-array field such as `[u8; 32]`.
The returned length includes space for NUL. The API terminates the last byte;
the host can read/edit the initialized bytes synchronously and does not retain
the pointer. Empty/unsupported buffers return zero and null. Byte storage avoids
assuming host edits produce valid UTF-8. The borrow prevents setters or other
state access while the buffer is borrowed. The host must not reenter the plugin
or access the buffer concurrently while consuming the returned pointer.

SysEx and string-buffer callbacks remain in ITC, including when initialization
or serialization is selected for DRAM. Disabled callbacks remain null and their
implementations compile away; no new storage is added to existing instances.

- `plugin::{Context, Configuration, Metadata}` handles registration, checked
  allocation, initialization and publication through internal ABI callbacks.
- `parameters::{Parameters, ParameterValues, ParameterInfo, Bounds}` exposes
  checked values, borrowed CStr names, scalar metadata and numeric updates.
  Raw definitions and foreign pointers remain private.
- `drawing::{Canvas, Shape, Alignment, TextSize}` and JSON reader/writer adapters
  are provided by callback contexts; raw constructors are crate-internal.
- `audio::AudioBuses`, checked text formatting, `math::exp2`, enum string tables,
  and sample-rate access provide reusable, allocation-free host operations.
- `text::TextBuffer<N>` owns bounded formatted text and exposes a borrowed CStr
  without rescanning on every draw. It handles malformed reported lengths.
- `metadata::Name` stores static C names compactly; `Definition::with_name` and
  `Metadata::add_named_page` accept these without exposing pointers to plugins.
- `ParameterValues::group::<N>` validates a fixed parameter range once; local
  constant indices can then compile without repeated full-instance checks.
- Sealed `state_memory::{Sram, Dtc}` policies select storage statically.
  Window Comparator retains SRAM state; Monosynth retains its 16-byte DTC DSP
  state. Monosynth now uses framework-owned per-instance metadata in SRAM.

State/regions must be Copy because the host has no destruction callback. This
constraint does not cause whole-state copies on each callback. Rust borrowing
prevents state references from spanning reentrant setters. Small wrappers use
ordinary inline hints; there is no allocation or dynamic dispatch.

The framework covers numeric/enum/I/O metadata, audio, parameter changes,
UI/drawing, presets, text and editable-string buffers, MIDI channel/realtime and
factory-wide SysEx messages, and value state in SRAM/DTC, plus bounded
factory-wide static initialization. Optional shared resources support background
workers and large SysEx (see the host contract below). Heap-owned Drop state and
other memory regions require further framework support.
The raw sys crate remains available for advanced clients.

The host must honor allocation/buffer lifetimes and prevent incompatible
concurrent callbacks. No IRQ masking is added, and firmware scheduling is not
proved by native tests. See Window Comparator's SAFETY.md for the contract.

## Tests and builds

`make test` checks the sys ABI against C++, validates dependency separation,
runs framework/adapter/plugin tests and C++ reference comparisons, and runs
compile-fail checks for facade privacy and callback borrowing.

Only simulated-host tests have a direct sys dev-dependency. The API's
`host-test` feature enables an unsafe admission hook for those native harnesses;
production dependencies do not enable it.

`make all` uses Cargo static libraries and the sys-owned object packager, then
checks loader symbols/relocations. Plugins do not compile/link native shims
themselves. Code placement is unchanged; no functions move to DRAM implicitly.


## Safe-plugin requirement for every header adaptation

Production plugin code must remain compatible with `#![forbid(unsafe_code)]`.
New headers are first represented faithfully in `distingnt-sys`; the safe facade
must then enforce buffer bounds, initialization, ownership and callback lifetime
requirements internally. Do not shift raw pointers or unsafe admission calls into
plugin code. Add positive examples compiled with forbid(unsafe_code), negative
borrow/visibility tests, native adapter tests and ARM ABI/loader checks.

A safe facade relies on an explicit firmware contract; native tests cannot prove
host scheduling or teardown. In particular, Pin and Rust guards cannot stop
firmware freeing plugin memory or unloading callback code. The background APIs
below adopt the agreed host lifetime assumption. Raw bindings remain unsafe in
the sys crate for explicitly low-level integrations.

## API v15: firmware FFT and background boundaries

The raw adaptation covers the factory worker-stack field, worker submission,
large SysEx requests and all of `dsp.h`. Existing plugin DSP implementations
are unchanged. Rebuilt plugins advertise API v15 by default and require
compatible firmware; updating headers does not install firmware functions.

`api::fft::Fft::construct` safely borrows caller storage, checks size and
eight-byte alignment, and initializes the firmware plan. Its checked forward
and inverse methods use separate slices without copying their contents.
There is no public unchecked admission of an arbitrary initialized plan.

`FftPlan<WORDS>` is directly initialized through RegionInitializer and can
reside in ordinary firmware-preallocated state. Its private storage is aligned,
and its private address marker ensures moved/copied opaque plans are reconstructed
before use. It is initialized lazily on first use at the final address, and
reused thereafter. This avoids retaining self-referential borrowed handles in
plugin state. Use `object_size(log2).div_ceil(4)` to choose the word count.
A 256-sample transform requires 2,568 bytes of opaque storage, plus metadata and
the caller's input/output buffers. Non-FFT plugins allocate no FFT resources.

### Background ownership and firmware contract

**Required host assumption:** before freeing instance memory, replacing a preset,
respecifying an algorithm, or unloading plugin code, firmware completes or stops
all queued/running jobs and large-SysEx transfers. Stopping must prevent any later
callback or access to retained request/chunk pointers. Queue handoff must publish
prior writes to the background execution context. This is an assumed contract,
not a guarantee established by the headers or our native tests. Firmware that
does not honor it cannot safely use these asynchronous wrappers.

Opt in with `type ExtraRegions = SharedResources<MyData>` or
`SharedResources<MyData, ExtraRegions<MyOtherElement>>` when also using the
optional array. `MyData` must be Copy + Send + 'static; initialize it directly
through `Plugin::initialize_shared_resources` and `RegionInitializer`. The
framework requests one aligned SRAM slot with an atomic ownership flag and
persistent SysEx request. It does not put a large object on the stack or allocate
from a heap. Ordinary state/region allocations remain separate and accessible.
The shared object and its descriptor are allocated only for plugins that opt in.

`Context::with_shared_resources` grants closure-scoped exclusive access and
returns Busy instead of waiting when another execution context owns the slot.
`Context::submit_audio_worker(tag)` reserves it **before** queueing, and
`Plugin::audio_worker(&mut MyData, tag)` receives the same object. Queued jobs
reserve it too, so edits cannot race even before work begins. Queue rejection
releases the reservation and reports QueueFull. A zero AUDIO_WORKER_STACK_SIZE
reports Disabled without submission; firmware allocates a nonzero worker stack
separately. One job or transfer may be pending per instance. Keep the worker
payload general: no waveform, voice, or particular buffering model is imposed.
Worker callbacks cannot access unsynchronized ordinary state, live parameters,
setters or host audio buffers.

For independently shared DRAM, use
`SharedResources<MyData, (), DramBuffers<MyElement, COUNT>>`. The plugin
chooses the element type and maximum buffer count. The actual count defaults to
that maximum and can be set per instance via `dram_buffer_count`. Buffers
default to the common length from `dram_buffer_len`. Override
`dram_buffer_len_at` to request variable lengths.
Elements are initialized to `MyElement::default()`. Normal callbacks use
`Context::dram_buffers()`, and the worker receives the same buffers through
`Plugin::audio_worker_with_dram`. Each buffer has its own closure-scoped
reservation. Plugins without a DRAM policy allocate no buffer memory or
descriptor. The plugin decides what each buffer holds and when to publish it.

`Context::send_large_sysex(destination)` reserves that same object through
completion. `Plugin::large_sysex_chunk(&mut MyData)` returns a `SysExChunk` whose
bytes may borrow the reserved object's buffer. Firmware must consume each chunk
before its next fetch, invoke fetch callbacks sequentially, and invoke completion
only after the final bytes are consumed, with no later request access. The slot
is released at completion, **not** when the final chunk is fetched. It cannot be
reused or modified through the safe API during transmission. Empty final chunks
are allowed; lengths that exceed the ABI's u32 terminate with an empty chunk.

The optional reservation uses acquire/release atomics and never spins or masks
interrupts. Normal callbacks can keep using previously published results when
Busy. Safe plugin code never handles raw callback pointers, casts or locks.
`Context::with_shared_state` also admits the disjoint ordinary state and the
reserved shared object into one closure for bounded publication/copying. Neither
reference can escape, and no host/context capability is passed to that closure.
