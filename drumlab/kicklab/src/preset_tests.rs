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
        expected.extend(
            host.values[..LEGACY_GLOBALS]
                .iter()
                .copied()
                .map(Token::Parameter),
        );
        expected.push(Token::Parameter(MIDI_TRIGGER_DEFAULT));
        expected.push(Token::Parameter(MIDI_CHANNEL_OFF));
        expected.push(Token::Parameter(CV_LEVEL_DEFAULT));
        expected.push(Token::Parameter(MIDI_VELOCITY_DEFAULT));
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
    let mut flat: Vec<_> = (0..system)
        .map(|index| Token::Parameter(-(index as i16)))
        .chain(
            values[..LEGACY_GLOBALS]
                .iter()
                .chain(&values[GLOBALS..])
                .copied()
                .map(Token::Parameter),
        )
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
    tokens.extend(host.values[..LEGACY_GLOBALS].iter().copied().map(P));
    tokens.extend([
        P(MIDI_TRIGGER_DEFAULT),
        P(MIDI_CHANNEL_OFF),
        P(CV_LEVEL_DEFAULT),
        P(MIDI_VELOCITY_DEFAULT),
        P(999),
        Close,
        Open,
        P(Model::PitchSweep as i16),
        Close,
    ]);
    tokens.extend([Open, P(2), Close, Close]);
    let initial = host.values.clone();
    load(&host, tokens);
    assert_eq!(host.values, initial);
}

#[test]
fn grouped_presets_restore_trigger_parameters_at_the_destination_layer_count() {
    let midi = TRIGGER_CONTROLS.midi_trigger();
    for (source_layers, destination_layers) in [(1, MAX_LAYERS), (MAX_LAYERS, 1)] {
        let (tokens, original) = {
            let mut host = Host::uninitialized(source_layers as i32);
            host.values[midi] = 36;
            host.values[TRIGGER_CONTROLS.midi_channel()] = 4;
            host.values[TRIGGER_CONTROLS.cv_level()] = 27;
            host.values[TRIGGER_CONTROLS.midi_velocity()] = 0;
            (save(&host), host.values.clone())
        };
        let midi_in_group = 1 + NT_parameterOffset() as usize + LEGACY_GLOBALS;
        assert_eq!(tokens[midi_in_group], Token::Parameter(36));
        assert_eq!(tokens[midi_in_group + 1], Token::Parameter(4));
        assert_eq!(tokens[midi_in_group + 2], Token::Parameter(27));
        assert_eq!(tokens[midi_in_group + 3], Token::Parameter(0));
        use Token::Parameter as P;
        let on = MIDI_VELOCITY_DEFAULT;
        let cases: [(&[Token], [i16; 4]); 7] = [
            (&[P(36), P(4), P(27), P(0)], [36, 4, 27, 0]),
            (&[P(36), P(4), P(27)], [36, 4, 27, on]),
            (&[P(36), P(4), P(0)], [36, 4, 0, on]),
            (&[P(36), P(4)], [36, 4, CV_LEVEL_DEFAULT, on]),
            (&[P(36)], [36, MIDI_CHANNEL_OFF, CV_LEVEL_DEFAULT, on]),
            (
                &[P(-1)],
                [MIDI_TRIGGER_DEFAULT, MIDI_CHANNEL_OFF, CV_LEVEL_DEFAULT, on],
            ),
            (
                &[],
                [MIDI_TRIGGER_DEFAULT, MIDI_CHANNEL_OFF, CV_LEVEL_DEFAULT, on],
            ),
        ];
        for (saved, expected) in cases {
            let mut items = tokens.clone();
            items.splice(midi_in_group..midi_in_group + 4, saved.iter().copied());
            let host = Host::uninitialized(destination_layers as i32);
            let surviving_layers_end = model_index(source_layers.min(destination_layers));
            let mut preset = vec![Token::Open];
            preset.extend(items);
            preset.push(Token::Close);
            load(&host, preset);
            assert_eq!(host.values[midi..GLOBALS], expected);
            assert_eq!(host.values[..midi], original[..midi]);
            assert_eq!(
                host.values[GLOBALS..surviving_layers_end],
                original[GLOBALS..surviving_layers_end]
            );
            host.start_audio();
            assert_eq!(
                gray_state(midi),
                Some((
                    NT_parameterOffset() + midi as u32,
                    expected[1] == MIDI_CHANNEL_OFF,
                ))
            );
            assert_eq!(
                gray_state(TRIGGER_CONTROLS.midi_velocity()),
                Some((
                    NT_parameterOffset() + TRIGGER_CONTROLS.midi_velocity() as u32,
                    expected[1] == MIDI_CHANNEL_OFF,
                ))
            );
        }
    }
}
