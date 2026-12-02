use core::ffi::CStr;
use distingnt_api::{
    api::{metadata::Definition, parameters::scaled_value},
    SCALING_10, SCALING_100, SCALING_NONE, UNIT_DB, UNIT_HAS_STRINGS, UNIT_HZ, UNIT_MS, UNIT_NONE,
    UNIT_PERCENT,
};

use crate::layer::LayerModel;

pub(super) const CONTROLS: usize = 9;
pub(super) const MODEL_NAMES: [&CStr; 4] = [c"Off", c"808 Clap", c"909 Clap", c"Reflection"];
pub(super) const LAST_909_BURST: usize = 3;
pub(super) const LAST_909_DECAY_SCALE: f32 = 1.3;
// The firmware parameter is i16, so store the clock in 100 Hz steps.
pub(super) const NOISE_CLOCK_STEP_HZ: i32 = 100;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Model {
    Off,
    Analog,
    Machine909,
    Reflection,
}

impl LayerModel for Model {
    const OFF: Self = Self::Off;
}

impl Model {
    pub(super) fn from_value(value: i16) -> Self {
        match value {
            1 => Self::Analog,
            2 => Self::Machine909,
            3 => Self::Reflection,
            _ => Self::Off,
        }
    }

    pub(super) fn controls(self) -> &'static [Control] {
        match self {
            Self::Off => &[],
            Self::Analog => &ANALOG,
            Self::Machine909 => &MACHINE_909,
            Self::Reflection => &REFLECTION,
        }
    }

    pub(super) fn is_clap(self) -> bool {
        matches!(self, Self::Analog | Self::Machine909)
    }

    pub(super) fn default_level(self) -> i16 {
        if self == Self::Reflection {
            28
        } else {
            100
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Control {
    name: &'static CStr,
    pub(super) range: [i16; 2],
    pub(super) initial: i16,
    unit: u8,
    scale: u8,
    step: i16,
    random_max: i16,
}

impl Control {
    const fn new(
        name: &'static CStr,
        range: [i16; 2],
        initial: i16,
        unit: u8,
        scale: u8,
        step: i16,
    ) -> Self {
        Self {
            name,
            range,
            initial,
            unit,
            scale,
            step,
            random_max: range[1],
        }
    }

    const fn random_max(mut self, value: i16) -> Self {
        self.random_max = value;
        self
    }

    pub(super) fn definition(self) -> Option<Definition> {
        Definition::new(
            self.name,
            self.range[0],
            self.range[1],
            self.initial,
            self.unit,
            self.scale,
            None,
        )
    }

    pub(super) fn decode(self, value: i16) -> f32 {
        scaled_value(value.max(self.range[0]).min(self.range[1]), self.scale)
    }

    pub(super) fn randomized(
        self,
        fraction: f32,
        model: Model,
        slot: usize,
        limits: ReflectionLimits,
    ) -> i16 {
        let [min, _] = self.range;
        let mut lower = min;
        let mut upper = self.random_max;
        if model == Model::Reflection {
            if slot == 0 {
                lower = lower.max(limits.delay_min).min(upper);
            } else if slot == 1 && limits.dominant_level > 0 {
                let below = limits.dominant_frequency - 1;
                let last_step = min + (below - min).div_euclid(10) * 10;
                upper = upper.min(last_step).max(lower);
            }
        }
        let target = self.initial.max(lower).min(upper);
        let value = 0.6 * f32::from(target)
            + 0.4 * (f32::from(lower) + fraction * f32::from(upper - lower));
        let steps = ((value - f32::from(min)) / f32::from(self.step) + 0.5) as i16;
        (min + steps * self.step).max(lower).min(upper)
    }
}

#[derive(Clone, Copy, Default)]
pub(super) struct ReflectionLimits {
    delay_min: i16,
    dominant_level: i16,
    dominant_frequency: i16,
}

impl ReflectionLimits {
    pub(super) fn observe(
        &mut self,
        model: Model,
        level: i16,
        burst_count: f32,
        spacing: f32,
        decay: f32,
        frequency: f32,
    ) {
        // The main body ends when the last burst has fallen 15 dB out of its 40 dB decay.
        let (last, decay) = if model == Model::Machine909 {
            (LAST_909_BURST as f32, decay * LAST_909_DECAY_SCALE)
        } else {
            (burst_count - 1.0, decay)
        };
        let delay = last * spacing + decay * (15.0 / 40.0) + 2.0;
        let floor = delay as i16;
        self.delay_min = self
            .delay_min
            .max(floor + i16::from(delay > f32::from(floor)));
        let frequency = frequency as i16;
        if level > self.dominant_level
            || (level == self.dominant_level && frequency < self.dominant_frequency)
        {
            self.dominant_level = level;
            self.dominant_frequency = frequency;
        }
    }
}

const fn hz(name: &'static CStr, range: [i16; 2], initial: i16, step: i16) -> Control {
    Control::new(name, range, initial, UNIT_HZ, SCALING_NONE, step)
}

const fn ms(name: &'static CStr, range: [i16; 2], initial: i16) -> Control {
    Control::new(name, range, initial, UNIT_MS, SCALING_NONE, 1)
}

const fn tenths_ms(name: &'static CStr, range: [i16; 2], initial: i16) -> Control {
    Control::new(name, range, initial, UNIT_MS, SCALING_10, 1)
}

const fn drive(initial: i16) -> Control {
    Control::new(c"Drive", [0, 180], initial, UNIT_DB, SCALING_10, 1)
}

const fn tail_level(initial: i16) -> Control {
    Control::new(
        c"Tail Level",
        [0, 100],
        initial,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    )
}

const BURST_BALANCE: Control = Control::new(
    c"Burst Balance",
    [-100, 100],
    0,
    UNIT_PERCENT,
    SCALING_NONE,
    1,
);

const ANALOG: [Control; CONTROLS] = [
    Control::new(c"Burst Count", [1, 6], 3, UNIT_NONE, SCALING_NONE, 1),
    tenths_ms(c"Burst Spacing", [30, 250], 110),
    BURST_BALANCE,
    tenths_ms(c"Burst Decay", [60, 600], 300),
    hz(c"Noise Frequency", [500, 5500], 1100, 10).random_max(2500),
    Control::new(c"Noise Focus", [50, 300], 85, UNIT_NONE, SCALING_100, 5),
    tail_level(34),
    ms(c"Tail Decay", [20, 600], 235),
    drive(20),
];

const MACHINE_909: [Control; CONTROLS] = [
    Control::new(
        c"Noise Clock",
        [40, 480],
        320,
        UNIT_HAS_STRINGS,
        SCALING_NONE,
        1,
    ),
    tenths_ms(c"Burst Spacing", [30, 240], 82),
    BURST_BALANCE,
    tenths_ms(c"Snap Decay", [80, 560], 220),
    hz(c"Snap Frequency", [650, 5400], 1770, 10).random_max(2500),
    hz(c"Tail Frequency", [400, 4000], 1110, 10).random_max(2500),
    tail_level(38),
    ms(c"Tail Decay", [25, 450], 155),
    drive(30),
];

const REFLECTION: [Control; 5] = [
    ms(c"Delay", [0, 150], 28),
    hz(c"Brightness", [300, 10000], 5100, 10),
    tenths_ms(c"Attack", [5, 160], 55),
    ms(c"Decay", [8, 65], 27),
    drive(0),
];
