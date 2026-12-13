use super::{preset_test_host::*, *};

#[test]
fn grouped_and_legacy_presets_restore_after_initial_notifications_without_final_notifications() {
    let first = model_index(0);
    let second = model_index(1);
    let third = model_index(2);
    let system = NT_parameterOffset();
    let (grouped, values) = {
        let mut host = Host::uninitialized(3);
        host.values[second] = Model::BitLogic as i16;
        host.values[second + LAYER_FIRST_CONTROL + 5] = 415;
        host.start_audio();
        // Simulate a saved action and a raw value in a hidden Off-layer slot.
        host.values[RANDOMIZE_LAYERS] = 1;
        host.values[second + LAYER_RANDOMIZE] = 1;
        host.values[third + LAYER_FIELDS - 1] = 42;
        let tokens = save(&host);
        let mut expected = vec![Token::Open];
        expected.extend((0..system).map(|index| Token::Parameter(-(index as i16))));
        expected.extend(host.values[..GLOBALS].iter().copied().map(Token::Parameter));
        expected.push(Token::Close);
        for layer in host.values[first..].chunks_exact(LAYER_FIELDS) {
            expected.push(Token::Open);
            expected.extend(layer.iter().copied().map(Token::Parameter));
            expected.push(Token::Close);
        }
        assert_eq!(tokens, expected);
        (tokens, host.values.clone())
    };
    let make_outer = |items: Vec<Token>| {
        let mut tokens = vec![Token::Open];
        tokens.extend(items);
        tokens.push(Token::Close);
        tokens
    };
    let mut flat: Vec<_> = grouped
        .iter()
        .copied()
        .filter(|token| matches!(token, Token::Parameter(_)))
        .collect();
    flat.push(Token::Parameter(999));
    for tokens in [make_outer(grouped), make_outer(flat)] {
        let host = Host::uninitialized(3);
        // The firmware may notify defaults before invoking the preset callback.
        for parameter in 0..host.values.len() {
            host.notify(parameter);
        }
        let stream = load(&host, tokens);
        assert_eq!(
            stream.system_parameters,
            (0..system)
                .map(|index| (index, -(index as i16)))
                .collect::<Vec<_>>()
        );
        assert_eq!(PAGE_UPDATES.with(Cell::get), 0);
        assert_eq!(host.values, values);
        host.start_audio();
        assert_eq!(host.page_name(1), c"1-Pitch Sweep");
        assert_eq!(host.page_name(2), c"2-Bit Logic");
        assert_eq!(host.page_name(3), c"3-Off");
        assert_eq!(host.values[second + LAYER_FIRST_CONTROL + 5], 415);
        assert_eq!(host.values[RANDOMIZE_LAYERS], 0);
        assert_eq!(host.values[second + LAYER_RANDOMIZE], 0);
    }
}

#[test]
fn grouped_presets_skip_surplus_values_and_layers_and_leave_missing_values_at_defaults() {
    use Token::{Close, Open, Parameter as P};

    let host = Host::uninitialized(1);
    let mut tokens = vec![Open, Open];
    tokens.extend((0..NT_parameterOffset()).map(|index| P(-(index as i16))));
    tokens.extend(host.values[..GLOBALS].iter().copied().map(P));
    tokens.extend([P(999), Close, Open, P(Model::PitchSweep as i16), Close]);
    tokens.extend([Open, P(2), Close, Close]);
    let initial = host.values.clone();
    load(&host, tokens);
    assert_eq!(host.values, initial);
}
