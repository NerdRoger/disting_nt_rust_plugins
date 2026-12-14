use crate::{layer_page::OFF_ON, Callback, GLOBALS};
use core::{
    ffi::{c_char, CStr},
    ops::Range,
};
use distingnt_api::{
    api::{audio::bus_index, metadata::Definition, parameters::Audio, plugin::Metadata},
    *,
};

pub(crate) const CV_LEVEL_DEFAULT: i16 = 100;
pub(crate) const MIDI_CHANNEL_OFF: i16 = 0;
pub(crate) const MIDI_TRIGGER_DEFAULT: i16 = 0;
pub(crate) const MIDI_VELOCITY_DEFAULT: i16 = 1;

#[derive(Clone, Copy)]
pub(crate) struct TriggerControls {
    first: usize,
    hats: bool,
}

impl TriggerControls {
    pub const fn new(first: usize, hats: bool) -> Self {
        Self { first, hats }
    }

    pub const fn end(self) -> usize {
        self.first + 4 + self.hats as usize
    }

    pub fn indices(self) -> Range<usize> {
        self.first..self.end()
    }

    pub fn midi_trigger(self) -> usize {
        self.first
    }
    pub fn midi_channel(self) -> usize {
        self.first + 1
    }
    pub fn cv_level(self) -> usize {
        self.first + 2
    }
    pub fn midi_velocity(self) -> usize {
        self.first + 3
    }

    pub fn midi_open_trigger(self) -> Option<usize> {
        self.hats.then_some(self.first + 4)
    }

    pub fn add_common_page(self, metadata: &mut Metadata<'_>, name: &'static CStr) -> Option<()> {
        use crate::layer_page::definition;

        let (trigger_name, note) = if self.hats {
            (c"MIDI Closed Trigger", 42)
        } else {
            (c"MIDI Trigger", MIDI_TRIGGER_DEFAULT)
        };
        metadata.set_parameter(
            self.midi_trigger(),
            definition(trigger_name, 0, 127, note, UNIT_NONE, SCALING_NONE),
        )?;
        metadata.set_parameter(
            self.midi_channel(),
            definition(
                c"MIDI Channel",
                MIDI_CHANNEL_OFF,
                16,
                MIDI_CHANNEL_OFF,
                UNIT_HAS_STRINGS,
                SCALING_NONE,
            ),
        )?;
        metadata.set_parameter(
            self.cv_level(),
            definition(
                c"CV Level",
                0,
                100,
                CV_LEVEL_DEFAULT,
                UNIT_PERCENT,
                SCALING_NONE,
            ),
        )?;
        metadata.set_parameter(
            self.midi_velocity(),
            Definition::new(
                c"MIDI Velocity",
                0,
                1,
                MIDI_VELOCITY_DEFAULT,
                UNIT_ENUM,
                SCALING_NONE,
                Some(OFF_ON.table()),
            )?,
        )?;
        if let Some(open) = self.midi_open_trigger() {
            metadata.set_parameter(
                open,
                definition(c"MIDI Open Trigger", 0, 127, 46, UNIT_NONE, SCALING_NONE),
            )?;
        }

        let cv_inputs = 1 + usize::from(self.hats);
        let mut indices = [0; GLOBALS];
        let ordered = (0..cv_inputs)
            .chain([self.cv_level(), self.midi_channel(), self.midi_trigger()])
            .chain(self.midi_open_trigger())
            .chain([self.midi_velocity()])
            .chain(cv_inputs..self.first);
        for (dest, index) in indices.iter_mut().zip(ordered) {
            *dest = index as u8;
        }
        metadata.add_page(name, 0, &indices)
    }

    pub fn restore_graying(self, context: &mut Callback<'_, Audio>) {
        self.gray_cv(context);
        self.gray_midi(context);
    }

    pub fn parameter_changed(self, context: &mut Callback<'_, Audio>, parameter: i32) -> bool {
        if (0..1 + i32::from(self.hats)).contains(&parameter) {
            self.gray_cv(context);
        } else if parameter == self.midi_channel() as i32 {
            self.gray_midi(context);
        } else {
            return self.indices().contains(&(parameter as usize));
        }
        true
    }

    fn gray_cv(self, context: &mut Callback<'_, Audio>) {
        let parameters = context.read_parameters();
        let enabled = (0..1 + usize::from(self.hats))
            .any(|index| parameters.value(index).and_then(bus_index).is_some());
        context.parameters().gray(self.cv_level(), !enabled);
    }

    fn gray_midi(self, context: &mut Callback<'_, Audio>) {
        let off = context
            .read_parameters()
            .value(self.midi_channel())
            .unwrap_or(MIDI_CHANNEL_OFF)
            == MIDI_CHANNEL_OFF;
        let mut parameters = context.parameters();
        parameters.gray(self.midi_trigger(), off);
        if let Some(open) = self.midi_open_trigger() {
            parameters.gray(open, off);
        }
        parameters.gray(self.midi_velocity(), off);
    }

    pub fn channel_text(self, parameter: i32, value: i32, output: &mut [c_char]) -> Option<i32> {
        if parameter != self.midi_channel() as i32 {
            return None;
        }
        Some(if value == MIDI_CHANNEL_OFF as i32 {
            crate::layer_page::write_text(output, b"Off")
        } else {
            distingnt_api::api::text::format_integer_chars(output, value)
                .map_or(0, |length| length as i32)
        })
    }

    pub fn cv_gain(self, context: &Callback<'_, Audio>) -> f32 {
        let level = context
            .read_parameters()
            .value(self.cv_level())
            .unwrap_or(CV_LEVEL_DEFAULT);
        f32::from(level) / 100.0
    }

    // The second result selects the open hat. The primary note wins a tie.
    pub fn midi_hit(
        self,
        context: &Callback<'_, Audio>,
        status: u8,
        note: u8,
        velocity: u8,
    ) -> Option<(f32, bool)> {
        if status & 0xf0 != 0x90 || velocity == 0 {
            return None;
        }
        let parameters = context.read_parameters();
        if parameters.value(self.midi_channel()) != Some(i16::from(status & 0x0f) + 1) {
            return None;
        }
        let note = Some(i16::from(note));
        let open = if parameters.value(self.midi_trigger()) == note {
            false
        } else if self
            .midi_open_trigger()
            .and_then(|index| parameters.value(index))
            == note
        {
            true
        } else {
            return None;
        };
        let gain = if parameters.value(self.midi_velocity()) == Some(0) {
            1.0
        } else {
            f32::from(velocity) / 127.0
        };
        Some((gain, open))
    }
}
