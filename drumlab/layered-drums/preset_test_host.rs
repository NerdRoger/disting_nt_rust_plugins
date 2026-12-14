use super::*;
use distingnt_sys::{NtJsonParse, NtJsonStream, NtSlot};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Token {
    Open,
    Close,
    Parameter(i16),
    MappedParameter(i16),
}

#[derive(Default)]
pub(super) struct Stream {
    pub(super) tokens: Vec<Token>,
    cursor: usize,
    pub(super) system_parameters: Vec<(u32, i16)>,
    pub(super) mapped_parameters: Vec<u32>,
}

#[no_mangle]
extern "C" fn NT_getSlot(_: *mut NtSlot, index: u32) -> bool {
    index == 3
}

#[no_mangle]
extern "C" fn rust_nt_slot_num_parameters(_: *const NtSlot) -> u32 {
    NT_parameterOffset() + PARAMETER_COUNT.with(Cell::get)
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
        Some(local) => (*ACTIVE.with(Cell::get)).v.add(local as usize).read(),
        None => -(index as i16),
    };
    (*stream.cast::<Stream>())
        .tokens
        .push(Token::Parameter(value));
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
        let base = ACTIVE.with(Cell::get);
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

pub(super) fn load(host: &Host, tokens: Vec<Token>) -> Stream {
    PARAMETER_COUNT.with(|count| count.set(host.values.len() as u32));
    let mut stream = Stream {
        tokens,
        ..Stream::default()
    };
    assert!(unsafe {
        factory().deserialise_parameters.unwrap()(host.base, (&mut stream as *mut Stream).cast())
    });
    assert_eq!(stream.cursor, stream.tokens.len());
    stream
}

std::thread_local! {
    static PARAMETER_COUNT: Cell<u32> = const { Cell::new(0) };
    static GRAYED_PARAMETERS: std::cell::RefCell<Vec<(u32, bool)>> =
        const { std::cell::RefCell::new(Vec::new()) };
}

#[no_mangle]
extern "C" fn NT_setParameterGrayedOut(algorithm: u32, parameter: u32, gray: bool) {
    assert_eq!(algorithm, 3);
    GRAYED_PARAMETERS.with_borrow_mut(|entries| entries.push((parameter, gray)));
}

pub(super) fn gray_state(index: usize) -> Option<(u32, bool)> {
    let index = NT_parameterOffset() + index as u32;
    GRAYED_PARAMETERS
        .with_borrow(|entries| entries.iter().rev().find(|(p, _)| *p == index).copied())
}

pub(super) fn save(host: &Host) -> Vec<Token> {
    PARAMETER_COUNT.with(|count| count.set(host.values.len() as u32));
    let mut stream = Stream::default();
    unsafe {
        factory().serialise_parameters.unwrap()(host.base, (&mut stream as *mut Stream).cast())
    };
    stream.tokens
}

pub(super) fn check_round_trip(
    create_host: impl Fn() -> Host,
    configured_layers: usize,
    legacy_values: Option<fn(&[i16]) -> Vec<i16>>,
) {
    let layer = configured_layers - 1;
    let model = GLOBALS + layer * LAYER_FIELDS;
    let control = model + LAYER_FIRST_CONTROL;
    let (values, groups) = {
        let mut host = create_host();
        host.values[model] = if host.values[model] == 1 { 2 } else { 1 };
        host.values[control] = 777;
        host.start_audio();
        assert_ne!(host.values[control], 0);
        (host.values.clone(), save(&host))
    };

    let mut expected = vec![Token::Open];
    expected.extend((0..NT_parameterOffset()).map(|index| Token::Parameter(-(index as i16))));
    expected.extend(values[..GLOBALS].iter().copied().map(Token::Parameter));
    let layers_end = GLOBALS + configured_layers * LAYER_FIELDS;
    expected.push(Token::Close);
    for block in values[GLOBALS..layers_end].chunks_exact(LAYER_FIELDS) {
        expected.push(Token::Open);
        expected.extend(block.iter().copied().map(Token::Parameter));
        expected.push(Token::Close);
    }
    assert_eq!(groups, expected);

    // The firmware's old format writes parameters in registration order.
    let mut flat = vec![Token::Open];
    flat.extend((0..NT_parameterOffset()).map(|index| Token::Parameter(-(index as i16))));
    let legacy = legacy_values.map_or_else(
        || {
            values[..LEGACY_GLOBALS]
                .iter()
                .chain(&values[GLOBALS..layers_end])
                .copied()
                .collect()
        },
        |map| map(&values),
    );
    // Model is the first legacy layer field and has moved to the new layer base.
    flat.extend(legacy.into_iter().enumerate().map(|(index, value)| {
        if index == LEGACY_GLOBALS {
            Token::MappedParameter(value)
        } else {
            Token::Parameter(value)
        }
    }));
    flat.push(Token::Close);
    let mut grouped = vec![Token::Open];
    grouped.extend(groups);
    grouped.push(Token::Close);
    for (tokens, mapped) in [(flat, true), (grouped, false)] {
        let host = create_host();
        for parameter in 0..host.values.len() {
            host.notify(parameter);
        }
        let restored = load(&host, tokens);
        assert_eq!(
            restored.system_parameters.len(),
            NT_parameterOffset() as usize
        );
        if mapped {
            assert_eq!(
                restored.mapped_parameters,
                [NT_parameterOffset() + GLOBALS as u32]
            );
        }
        assert_eq!(host.values, values);
        host.start_audio();
        assert_eq!(host.values[control], values[control]);
        assert_eq!(
            gray_state(TRIGGER_CONTROLS.midi_trigger()).map(|(_, gray)| gray),
            Some(true)
        );
    }
}
