use crate::{
    midi_attack_parameter, voice_pitch_parameter, voice_start, Callback, GLOBALS, SHAPE_TRIGGERS,
    VOICE_PARAMETERS, WAVEFORM_START,
};
use core::ops::Range;
use distingnt_api::api::{
    json::{JsonReader, JsonWriter, PresetParameters},
    plugin::ParameterPreset,
};

// Saved groups have their own order: firmware and global controls (including the
// envelope), waveform controls in boundary/curve pairs, then one group per voice.
fn common_indices(offset: u32, segments: usize) -> impl Iterator<Item = u32> {
    (0..offset + GLOBALS as u32).chain(
        offset + midi_attack_parameter(segments) as u32..offset + voice_start(segments) as u32,
    )
}

fn waveform_and_voice_groups(
    offset: u32,
    segments: usize,
    voices: usize,
) -> impl Iterator<Item = Range<u32>> {
    core::iter::once(
        offset + WAVEFORM_START as u32..offset + midi_attack_parameter(segments) as u32,
    )
    .chain((0..voices).map(move |voice| {
        let start = offset + voice_pitch_parameter(segments, voice) as u32;
        start..start + VOICE_PARAMETERS as u32
    }))
}

// The default flat format contained all 64 waveform slots even if some segments
// were inactive. The envelope and voice ordinals followed that fixed bank.
fn legacy_index(index: usize, segments: usize, voices: usize) -> Option<usize> {
    const LEGACY_ATTACK: usize = 83;
    const LEGACY_VOICE_START: usize = 85;
    let live_attack = midi_attack_parameter(segments);
    if index < live_attack {
        Some(index)
    } else if (LEGACY_ATTACK..LEGACY_VOICE_START + voices * VOICE_PARAMETERS).contains(&index) {
        Some(live_attack + (index - LEGACY_ATTACK))
    } else {
        None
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

pub(crate) fn serialise(context: &mut Callback<'_, ParameterPreset>, writer: &mut JsonWriter<'_>) {
    let segments = context.state().count;
    let voices = context.state().voices;
    let Some(mut parameters) = context.preset_parameters() else {
        return;
    };
    let offset = parameters.parameter_offset();
    write_group(&mut parameters, writer, common_indices(offset, segments));
    for group in waveform_and_voice_groups(offset, segments, voices) {
        write_group(&mut parameters, writer, group);
    }
}

// The caller has entered the array. Consume its closing bracket as well.
fn read_items(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    mut indices: impl Iterator<Item = Option<u32>>,
) -> bool {
    while reader.more() {
        let read = match indices.next().flatten() {
            Some(index) => parameters.read_parameter(reader, index),
            None => reader.skip_value(),
        };
        if !read {
            return false;
        }
    }
    true
}

fn read_parameters(
    parameters: &mut PresetParameters<'_>,
    reader: &mut JsonReader<'_>,
    segments: usize,
    voices: usize,
) -> bool {
    let offset = parameters.parameter_offset();
    // Probing an array leaves the first legacy value available on failure.
    if reader.begin_array() {
        if !read_items(
            parameters,
            reader,
            common_indices(offset, segments).map(Some),
        ) {
            return false;
        }
        let mut groups = waveform_and_voice_groups(offset, segments, voices);
        while reader.more() {
            let read = match groups.next() {
                Some(group) => {
                    reader.begin_array() && read_items(parameters, reader, group.map(Some))
                }
                None => reader.skip_value(),
            };
            if !read {
                return false;
            }
        }
        true
    } else {
        let indices = (0..offset).map(Some).chain((0..).map(|index| {
            legacy_index(index, segments, voices).map(|current| offset + current as u32)
        }));
        read_items(parameters, reader, indices)
    }
}

pub(crate) fn deserialise(
    context: &mut Callback<'_, ParameterPreset>,
    reader: &mut JsonReader<'_>,
) -> bool {
    if !reader.begin_array() {
        return false;
    }
    if !reader.more() {
        return true;
    }
    let segments = context.state().count;
    let voices = context.state().voices;
    let was_restoring = context.state().restoring_parameters;
    context.state_mut().restoring_parameters = true;
    let restored = context
        .preset_parameters()
        .is_some_and(|mut parameters| read_parameters(&mut parameters, reader, segments, voices));
    // A saved trigger value must never run a reshape over the restored waveform.
    let trigger_high =
        SHAPE_TRIGGERS.map(|index| context.read_parameters().value(index).unwrap_or(0) != 0);
    context.state_mut().trigger_high = trigger_high;
    context.state_mut().restoring_parameters = was_restoring;
    restored
}
