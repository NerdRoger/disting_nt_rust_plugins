use super::*;
use distingnt_sys::{NtJsonParse, NtJsonStream, NtSlot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Token {
    Open,
    Close,
    Parameter(i16),
    MappedParameter(i16),
}

#[derive(Default)]
struct Stream {
    tokens: Vec<Token>,
    cursor: usize,
    system_parameters: Vec<(u32, i16)>,
    mapped_parameters: Vec<u32>,
}

#[no_mangle]
extern "C" fn NT_getSlot(_: *mut NtSlot, index: u32) -> bool {
    index == 0
}

#[no_mangle]
extern "C" fn rust_nt_slot_num_parameters(_: *const NtSlot) -> u32 {
    parameter_offset() + PARAMETER_COUNT.with(Cell::get)
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_open_array(stream: *mut NtJsonStream) {
    (*stream.cast::<Stream>()).tokens.push(Token::Open);
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_close_array(stream: *mut NtJsonStream) {
    (*stream.cast::<Stream>()).tokens.push(Token::Close);
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_begin_array(parse: *mut NtJsonParse) -> bool {
    let stream = &mut *parse.cast::<Stream>();
    if stream.tokens[stream.cursor] != Token::Open {
        return false;
    }
    stream.cursor += 1;
    true
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_more(parse: *mut NtJsonParse) -> bool {
    let stream = &mut *parse.cast::<Stream>();
    if stream.tokens[stream.cursor] != Token::Close {
        return true;
    }
    stream.cursor += 1;
    false
}

#[no_mangle]
unsafe extern "C" fn rust_nt_json_skip_value(parse: *mut NtJsonParse) -> bool {
    if rust_nt_json_begin_array(parse) {
        while rust_nt_json_more(parse) {
            if !rust_nt_json_skip_value(parse) {
                return false;
            }
        }
        return true;
    }
    let stream = &mut *parse.cast::<Stream>();
    if !matches!(
        stream.tokens[stream.cursor],
        Token::Parameter(_) | Token::MappedParameter(_)
    ) {
        return false;
    }
    stream.cursor += 1;
    true
}

#[no_mangle]
unsafe extern "C" fn rust_nt_slot_serialise_parameter(
    _: *const NtSlot,
    stream: *mut NtJsonStream,
    index: u32,
) {
    let value = match index.checked_sub(NT_parameterOffset()) {
        Some(local) => (*CURRENT.with(Cell::get)).v.add(local as usize).read(),
        None => -(index as i16),
    };
    let stream = &mut *stream.cast::<Stream>();
    stream
        .tokens
        .push(if stream.mapped_parameters.contains(&index) {
            Token::MappedParameter(value)
        } else {
            Token::Parameter(value)
        });
}

#[no_mangle]
unsafe extern "C" fn rust_nt_slot_deserialise_parameter(
    _: *mut NtSlot,
    parse: *mut NtJsonParse,
    index: u32,
) -> bool {
    let stream = &mut *parse.cast::<Stream>();
    let value = match stream.tokens[stream.cursor] {
        Token::Parameter(value) => value,
        Token::MappedParameter(value) => {
            stream.mapped_parameters.push(index);
            value
        }
        _ => return false,
    };
    stream.cursor += 1;
    if let Some(local) = index.checked_sub(NT_parameterOffset()) {
        let base = CURRENT.with(Cell::get);
        let definition = (*base).parameters.add(local as usize).read();
        (*base)
            .v
            .add(local as usize)
            .cast_mut()
            .write(value.clamp(definition.min, definition.max));
        factory().parameter_changed.unwrap()(base, local as i32);
    } else {
        stream.system_parameters.push((index, value));
    }
    true
}

std::thread_local! {
    static PARAMETER_COUNT: Cell<u32> = const { Cell::new(0) };
    static SYSTEM_COUNT: Cell<u32> = const { Cell::new(0) };
}

pub(super) fn parameter_offset() -> u32 {
    SYSTEM_COUNT.with(Cell::get)
}

fn save(instance: &Instance, mapped_parameter: usize) -> Vec<Token> {
    CURRENT.with(|base| base.set(instance.base));
    PARAMETER_COUNT.with(|count| count.set(instance.values.len() as u32));
    SYSTEM_COUNT.with(|count| count.set(2));
    let mut stream = Stream {
        tokens: std::vec![Token::Open],
        mapped_parameters: std::vec![2 + mapped_parameter as u32],
        ..Stream::default()
    };
    unsafe {
        factory().serialise_parameters.unwrap()(instance.base, (&mut stream as *mut Stream).cast());
    }
    SYSTEM_COUNT.with(|count| count.set(0));
    stream.tokens.push(Token::Close);
    stream.tokens
}

fn load(instance: &mut Instance, tokens: Vec<Token>) -> Stream {
    CURRENT.with(|base| base.set(instance.base));
    PARAMETER_COUNT.with(|count| count.set(instance.values.len() as u32));
    SYSTEM_COUNT.with(|count| count.set(2));
    let mut stream = Stream {
        tokens,
        ..Stream::default()
    };
    let ok = unsafe {
        factory().deserialise_parameters.unwrap()(
            instance.base,
            (&mut stream as *mut Stream).cast(),
        )
    };
    SYSTEM_COUNT.with(|count| count.set(0));
    assert!(ok);
    assert_eq!(stream.cursor, stream.tokens.len());
    stream
}

#[test]
fn legacy_flat_preset_maps_the_fixed_bank_into_the_compact_layout() {
    let mut instance = Instance::configured(16, 2);
    let mut tokens = std::vec![Token::Open, Token::Parameter(0), Token::Parameter(-1)];
    tokens.extend((0..95).map(|index| match index {
        26 => Token::MappedParameter(-37), // Curve 04
        54 => Token::MappedParameter(91),  // Curve 18 is outside the specification.
        83 => Token::Parameter(120),       // Attack
        84 => Token::Parameter(300),       // Release
        86 => Token::MappedParameter(12),  // Voice 1 Transpose
        94 => Token::Parameter(3),         // Voice 2 MIDI Group
        _ => {
            let default = if index < 51 {
                instance.values[index]
            } else if (83..95).contains(&index) {
                instance.values[index - 32]
            } else {
                0
            };
            Token::Parameter(default)
        }
    }));
    tokens.push(Token::Close);

    let stream = load(&mut instance, tokens);
    assert_eq!(instance.values.len(), 63);
    assert_eq!(instance.values[26], -37);
    assert_eq!(instance.values[51..53], [120, 300]);
    assert_eq!(instance.values[54], 12);
    assert_eq!(instance.values[62], 3);
    assert_eq!(stream.mapped_parameters, [28, 56]);
    assert_eq!(stream.system_parameters, [(0, 0), (1, -1)]);
}

#[test]
fn grouped_preset_restores_controls_and_mappings_across_both_specifications() {
    for (from, to, source_voices, destination_voices) in [(32, 16, 3, 2), (16, 32, 2, 3)] {
        let mut source = Instance::configured(from, source_voices);
        let source_transpose = crate::voice_transpose_parameter(from as usize, 0);
        source.values[source_transpose] = 12;
        source.values[crate::midi_attack_parameter(from as usize)] = 145;
        source.values[boundary_parameter(4)] = -37;
        source.values[curve_parameter(6)] = 72;
        // A stale action in a preset must not overwrite the restored waveform.
        source.values[RANDOMIZE_ALL] = 1;

        let mut destination = Instance::configured(to, destination_voices);
        let destination_transpose = crate::voice_transpose_parameter(to as usize, 0);
        let destination_new_curve = curve_parameter(17);
        let tokens = save(&source, source_transpose);
        let stream = load(&mut destination, tokens);
        assert_ne!(source_transpose, destination_transpose);
        assert_eq!(destination.values[destination_transpose], 12);
        assert_eq!(
            destination.values[crate::midi_attack_parameter(to as usize)],
            145
        );
        assert_eq!(destination.values[boundary_parameter(4)], -37);
        assert_eq!(destination.values[curve_parameter(6)], 72);
        assert_eq!(stream.mapped_parameters, [2 + destination_transpose as u32]);
        assert_eq!(stream.system_parameters, [(0, 0), (1, -1)]);
        if to > from {
            assert_eq!(destination.values[destination_new_curve], 0);
            assert_eq!(
                destination.values[crate::voice_pitch_parameter(to as usize, 2)],
                1
            );
        }
    }
}
