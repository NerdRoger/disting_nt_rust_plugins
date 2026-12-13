use crate::{Callback, GLOBALS, LAYER_FIELDS};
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
    layers: u32,
    reserved_layers: u32,
}

impl Layout {
    fn new(offset: u32, layers: usize, reserved_layers: Option<usize>) -> Self {
        Self {
            offset,
            layers: layers as u32,
            reserved_layers: reserved_layers.unwrap_or(layers) as u32,
        }
    }

    fn common(&self) -> core::ops::Range<u32> {
        0..self.offset + GLOBALS as u32
    }

    fn layer(&self, layer: u32, has_control_bank: bool) -> impl Iterator<Item = u32> {
        let common_end = self.common().end;
        let width = LAYER_FIELDS as u32;
        let first = common_end + layer * width;
        // SnareLab allocates each legacy layer block even if it is inactive,
        // with one extra control per configured layer after those blocks.
        let extra = (has_control_bank && layer < self.layers)
            .then_some(common_end + self.reserved_layers * width + layer);
        (first..first + width).chain(extra)
    }
}

fn write_group(
    parameters: &mut PresetParameters<'_>,
    writer: &mut JsonWriter<'_>,
    indices: impl Iterator<Item = u32>,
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
    mut indices: impl Iterator<Item = u32>,
) -> bool {
    while reader.more() {
        if let Some(index) = indices.next() {
            if !parameters.read_parameter(reader, index) {
                return false;
            }
        } else if !reader.skip_value() {
            return false;
        }
    }
    true
}

pub(crate) fn serialise(
    context: &mut Callback<'_, ParameterPreset>,
    writer: &mut JsonWriter<'_>,
    reserved_layers: Option<usize>,
) {
    let layers = context.state().layers;
    let Some(mut parameters) = context.preset_parameters() else {
        return;
    };
    let layout = Layout::new(parameters.parameter_offset(), layers, reserved_layers);
    write_group(&mut parameters, writer, layout.common());
    for layer in 0..layout.reserved_layers {
        write_group(
            &mut parameters,
            writer,
            layout.layer(layer, reserved_layers.is_some()),
        );
    }
}

fn read_parameters(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    layers: usize,
    reserved_layers: Option<usize>,
) -> bool {
    if !reader.begin_array() {
        return read_group(parameters, reader, 0..parameters.parameter_count());
    }

    let layout = Layout::new(parameters.parameter_offset(), layers, reserved_layers);
    if !read_group(parameters, reader, layout.common()) {
        return false;
    }
    let mut layer = 0;
    while reader.more() {
        if layer < layout.reserved_layers {
            if !reader.begin_array()
                || !read_group(
                    parameters,
                    reader,
                    layout.layer(layer, reserved_layers.is_some()),
                )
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
    reserved_layers: Option<usize>,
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
        read_parameters(&mut parameters, reader, layers, reserved_layers)
    });
    context.state_mut().parameter_setup = if restored {
        ParameterSetup::AwaitingAudio
    } else {
        previous
    };
    restored
}
