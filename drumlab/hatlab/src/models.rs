use core::ffi::CStr;
use distingnt_api::{api::parameters::scaled_value, *};

use crate::UNUSED;
use distingnt_api::api::metadata::Definition;

pub(crate) const CONTROLS: usize = 6;
pub(crate) const MODEL_NAMES: [&CStr; 10] = [
    c"Off",
    c"Metal Osc.",
    c"Modal Cymbal",
    c"FM Metal",
    c"Feedback Cmb",
    c"White Noise",
    c"Pink Noise",
    c"Brown Noise",
    c"Blue Noise",
    c"Violet Noise",
];

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Model {
    Off,
    Metal,
    Modal,
    Fm,
    Comb,
    White,
    Pink,
    Brown,
    Blue,
    Violet,
}

impl crate::layer::LayerModel for Model {
    const OFF: Self = Self::Off;
}

impl Model {
    pub(crate) const METALS: [Self; 4] = [Self::Metal, Self::Modal, Self::Fm, Self::Comb];
    pub(crate) const NOISES: [Self; 4] = [Self::White, Self::Pink, Self::Blue, Self::Violet];

    pub(crate) fn from_value(value: i16) -> Self {
        match value {
            1 => Self::Metal,
            2 => Self::Modal,
            3 => Self::Fm,
            4 => Self::Comb,
            5 => Self::White,
            6 => Self::Pink,
            7 => Self::Brown,
            8 => Self::Blue,
            9 => Self::Violet,
            _ => Self::Off,
        }
    }

    pub(crate) fn controls(self) -> &'static [Control] {
        match self {
            Self::Off => &[],
            Self::Metal => &METAL,
            Self::Modal => &MODAL,
            Self::Fm => &FM,
            Self::Comb => &COMB,
            _ => &NOISE,
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Control {
    name: &'static CStr,
    pub(crate) range: [i16; 2],
    pub(crate) initial: i16,
    unit: u8,
    scale: u8,
    pub(crate) step: i16,
}

impl Control {
    const fn new(
        name: &'static CStr,
        min: i16,
        max: i16,
        initial: i16,
        unit: u8,
        scale: u8,
        step: i16,
    ) -> Self {
        Self {
            name,
            range: [min, max],
            initial,
            unit,
            scale,
            step,
        }
    }

    pub(crate) fn definition(self) -> Definition {
        Definition::new(
            self.name,
            self.range[0],
            self.range[1],
            self.initial,
            self.unit,
            self.scale,
            None,
        )
        .unwrap_or(UNUSED)
    }

    pub(crate) fn decode(self, value: i16) -> f32 {
        scaled_value(value.max(self.range[0]).min(self.range[1]), self.scale)
    }
}

const fn brightness(max: i16, initial: i16) -> Control {
    Control::new(c"Brightness", 2500, max, initial, UNIT_HZ, SCALING_NONE, 10)
}

const fn focus(initial: i16) -> Control {
    Control::new(c"Filter Q", 40, 350, initial, UNIT_NONE, SCALING_100, 5)
}

const SPREAD: Control = Control::new(c"Spread", 40, 150, 100, UNIT_PERCENT, SCALING_NONE, 1);
const TAIL: Control = Control::new(c"Tail Length", 35, 130, 100, UNIT_PERCENT, SCALING_NONE, 1);
const NOISE: [Control; 3] = [brightness(12000, 7900), focus(75), TAIL];
const METAL: [Control; 6] = [
    brightness(12000, 7500),
    focus(65),
    Control::new(c"Tuning", -120, 120, 0, UNIT_SEMITONES, SCALING_10, 1),
    SPREAD,
    Control::new(c"Pulse Width", 150, 500, 450, UNIT_PERCENT, SCALING_10, 1),
    TAIL,
];
const MODAL: [Control; 5] = [
    brightness(6000, 5200),
    SPREAD,
    TAIL,
    Control::new(c"Stick Level", 0, 100, 45, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Stick Decay", 20, 450, 90, UNIT_MS, SCALING_10, 5),
];
const FM: [Control; 6] = [
    Control::new(c"Tuning", 800, 2400, 1470, UNIT_HZ, SCALING_NONE, 10),
    Control::new(c"Ratio", 55, 250, 138, UNIT_NONE, SCALING_100, 1),
    Control::new(c"FM Depth", 25, 550, 360, UNIT_NONE, SCALING_100, 5),
    Control::new(c"FM Decay", 5, 450, 94, UNIT_MS, SCALING_NONE, 1),
    brightness(12000, 6200),
    TAIL,
];
const COMB: [Control; 5] = [
    Control::new(c"Size", 8, 100, 36, UNIT_MS, SCALING_10, 1),
    SPREAD,
    Control::new(c"Damping", 0, 100, 9, UNIT_PERCENT, SCALING_NONE, 1),
    brightness(12000, 7200),
    TAIL,
];
