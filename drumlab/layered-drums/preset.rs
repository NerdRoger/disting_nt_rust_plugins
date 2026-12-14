use crate::{layer_page::layer_base, Callback};
use core::ops::Range;
use distingnt_api::api::{
    json::{JsonReader, JsonWriter, PresetParameters},
    plugin::ParameterPreset,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ParameterSetup {
    AwaitingAudio,
    Restoring,
    Ready,
}

struct Layout {
    offset: u32,
}

impl Layout {
    fn common(&self) -> Range<u32> {
        0..self.offset + layer_base(0) as u32
    }

    fn layer(&self, layer: usize) -> Range<u32> {
        self.offset + layer_base(layer) as u32..self.offset + layer_base(layer + 1) as u32
    }
}

fn write_group(
    parameters: &mut PresetParameters<'_>,
    writer: &mut JsonWriter<'_>,
    indices: Range<u32>,
) {
    writer.open_array();
    for index in indices {
        parameters.write_parameter(writer, index);
    }
    writer.close_array();
}

// The caller has entered the array. Consume its closing bracket too.
fn read_group(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    mut indices: impl Iterator<Item = Option<u32>>,
) -> bool {
    while reader.more() {
        if let Some(index) = indices.next().flatten() {
            if !parameters.read_parameter(reader, index) {
                return false;
            }
        } else if !reader.skip_value() {
            return false;
        }
    }
    true
}

pub(crate) fn serialise(context: &mut Callback<'_, ParameterPreset>, writer: &mut JsonWriter<'_>) {
    let layers = context.state().layers;
    let Some(mut parameters) = context.preset_parameters() else {
        return;
    };
    let layout = Layout {
        offset: parameters.parameter_offset(),
    };
    write_group(&mut parameters, writer, layout.common());
    for layer in 0..layers {
        write_group(&mut parameters, writer, layout.layer(layer));
    }
}

// Map a legacy plugin-local ordinal to the current ordinal. None skips the value.
type FlatParameterIndex = fn(usize, usize) -> Option<usize>;

fn read_flat_parameters(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    layers: usize,
    flat_parameter_index: FlatParameterIndex,
) -> bool {
    let offset = parameters.parameter_offset();
    let plugin_indices = (0..)
        .map(|index| flat_parameter_index(index, layers).map(|current| offset + current as u32));
    read_group(
        parameters,
        reader,
        (0..offset).map(Some).chain(plugin_indices),
    )
}

// The caller has entered the common array.
fn read_grouped_parameters(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    layers: usize,
) -> bool {
    let layout = Layout {
        offset: parameters.parameter_offset(),
    };
    if !read_group(parameters, reader, layout.common().map(Some)) {
        return false;
    }
    let mut layer = 0;
    while reader.more() {
        if layer < layers {
            if !reader.begin_array()
                || !read_group(parameters, reader, layout.layer(layer).map(Some))
            {
                return false;
            }
            layer += 1;
        } else if !reader.skip_value() {
            return false;
        }
    }
    true
}

pub(crate) fn deserialise(
    context: &mut Callback<'_, ParameterPreset>,
    reader: &mut JsonReader<'_>,
    flat_parameter_index: FlatParameterIndex,
) -> bool {
    if !reader.begin_array() {
        return false;
    }
    if !reader.more() {
        return true;
    }

    let layers = context.state().layers;
    let previous = context.state().parameter_setup;
    // Leave the initial ranges open until audio starts. Default notifications
    // can arrive before this callback, and the firmware may not notify again.
    context.state_mut().parameter_setup = ParameterSetup::Restoring;
    let restored = context.preset_parameters().is_some_and(|mut parameters| {
        // A grouped preset begins with the common array. Probing a flat
        // preset leaves its first value available for the flat reader.
        if reader.begin_array() {
            read_grouped_parameters(&mut parameters, reader, layers)
        } else {
            read_flat_parameters(&mut parameters, reader, layers, flat_parameter_index)
        }
    });
    context.state_mut().parameter_setup = if restored {
        ParameterSetup::AwaitingAudio
    } else {
        previous
    };
    restored
}
