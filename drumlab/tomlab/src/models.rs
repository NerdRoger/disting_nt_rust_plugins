use core::ffi::CStr;
use distingnt_api::{
    api::{
        metadata::{Definition, EnumStrings},
        parameters::scaled_value,
    },
    *,
};

use crate::{layer::LayerModel, random::random_value};

pub(super) const CONTROLS: usize = 11;
pub(super) const MODEL_NAMES: [&CStr; 13] = [
    c"Off",
    c"Two-Head Tom",
    c"Pitch Sweep",
    c"Resonator",
    c"Two Op. FM",
    c"Hard Sync",
    c"Wavefold",
    c"Bit Logic",
    c"Spect. Pulse",
    c"Modal Drum",
    c"Noise Sweep",
    c"Delay Drum",
    c"Ring Mod",
];
static OPERATIONS: EnumStrings<4> = EnumStrings::new([c"XOR", c"AND", c"OR", c"Wrap Add"]);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Model {
    Off,
    TwoHead,
    PitchSweep,
    Resonator,
    Fm,
    HardSync,
    Wavefold,
    BitLogic,
    SpectralPulse,
    ModalDrum,
    NoiseSweep,
    DelayDrum,
    RingMod,
}

impl LayerModel for Model {
    const OFF: Self = Self::Off;
}

impl Model {
    pub(super) const ACTIVE: [Self; 12] = [
        Self::TwoHead,
        Self::PitchSweep,
        Self::Resonator,
        Self::Fm,
        Self::HardSync,
        Self::Wavefold,
        Self::BitLogic,
        Self::SpectralPulse,
        Self::ModalDrum,
        Self::NoiseSweep,
        Self::DelayDrum,
        Self::RingMod,
    ];

    pub(super) fn from_value(value: i16) -> Self {
        Self::ACTIVE
            .get((i32::from(value) - 1) as usize)
            .copied()
            .unwrap_or(Self::Off)
    }

    pub(super) fn controls(self) -> &'static [Control] {
        match self {
            Self::Off => &[],
            Self::TwoHead => &TWO_HEAD,
            Self::PitchSweep => &PITCH_SWEEP,
            Self::Resonator => &RESONATOR,
            Self::Fm => &FM,
            Self::HardSync => &HARD_SYNC,
            Self::Wavefold => &WAVEFOLD,
            Self::BitLogic => &BIT_LOGIC,
            Self::SpectralPulse => &SPECTRAL_PULSE,
            Self::ModalDrum => &MODAL_DRUM,
            Self::NoiseSweep => &NOISE_SWEEP,
            Self::DelayDrum => &DELAY_DRUM,
            Self::RingMod => &RING_MOD,
        }
    }

    pub(super) fn quiet_layer(self) -> bool {
        matches!(self, Self::NoiseSweep | Self::RingMod | Self::DelayDrum)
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
        let strings = (self.unit == UNIT_ENUM).then(|| OPERATIONS.table());
        Definition::new(
            self.name,
            self.range[0],
            self.range[1],
            self.initial,
            self.unit,
            self.scale,
            strings,
        )
    }

    pub(super) fn decode(self, value: i16) -> f32 {
        scaled_value(value.max(self.range[0]).min(self.range[1]), self.scale)
    }

    fn roll(self, seed: &mut u32, minimum: i16, maximum: i16) -> i16 {
        let width = i32::from(maximum.min(self.random_max)) - i32::from(minimum);
        let last = width.checked_div(i32::from(self.step)).unwrap_or(0).max(0) as i16;
        minimum + random_value(seed, 0, last) * self.step
    }
}

pub(super) fn roll_controls(
    model: Model,
    pitch_scale: f32,
    seed: &mut u32,
    values: &mut [i16; CONTROLS],
) {
    let Some((&tune, rest)) = model.controls().split_first() else {
        return;
    };
    let normal = if model == Model::Resonator {
        180.0
    } else {
        220.0
    };
    let [min, max] = tune.range;
    let normal_max = ((normal / pitch_scale * 10.0) as i16).max(min).min(max);
    let extended_max = (((normal + 80.0) / pitch_scale * 10.0) as i16)
        .max(min)
        .min(max);
    let high = extended_max > normal_max && random_value(seed, 0, 9) == 0;
    let (low, high_limit) = if high {
        (normal_max + 1, extended_max)
    } else {
        (min, normal_max)
    };
    let tuned = tune.roll(seed, low, high_limit);
    values[0] = tuned;
    for (index, (&control, value)) in rest.iter().zip(values.iter_mut().skip(1)).enumerate() {
        let (low, high_limit) = if model == Model::TwoHead && index == 3 {
            let top_pitch = if high { 300.0 } else { 220.0 };
            let batter_pitch = tune.decode(tuned) * pitch_scale;
            // Keep both heads within the same tuned pitch band.
            let mut top_step = control.random_max;
            while top_step > -70
                && batter_pitch * crate::pitch_scale(f32::from(top_step) / 10.0) > top_pitch
            {
                top_step -= 1;
            }
            (-70, top_step)
        } else {
            (control.range[0], control.range[1])
        };
        *value = control.roll(seed, low, high_limit);
    }
}

const TWO_HEAD: [Control; 11] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 370, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 5, UNIT_SEMITONES, SCALING_NONE, 1).random_max(7),
    Control::new(c"Sweep Time", [1, 100], 24, UNIT_MS, SCALING_NONE, 1),
    Control::new(
        c"Bottom Head Tune",
        [-120, 120],
        30,
        UNIT_SEMITONES,
        SCALING_10,
        1,
    )
    .random_max(70),
    Control::new(
        c"Bottom Head Decay",
        [45, 1000],
        630,
        UNIT_MS,
        SCALING_NONE,
        1,
    ),
    Control::new(
        c"Head Coupling",
        [0, 100],
        38,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(
        c"Bottom Head Level",
        [0, 100],
        72,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Stick Level", [0, 100], 29, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(
        c"Stick Tone",
        [1200, 10000],
        4200,
        UNIT_HZ,
        SCALING_NONE,
        10,
    ),
    Control::new(c"Drive", [0, 240], 10, UNIT_DB, SCALING_10, 1).random_max(40),
];

const PITCH_SWEEP: [Control; 9] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 345, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 8, UNIT_SEMITONES, SCALING_NONE, 1).random_max(10),
    Control::new(c"Sweep Time", [1, 100], 35, UNIT_MS, SCALING_NONE, 1),
    Control::new(
        c"Sweep Curve",
        [-100, 100],
        0,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Click Level", [0, 100], 24, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(
        c"Click Tone",
        [1100, 10000],
        5500,
        UNIT_HZ,
        SCALING_NONE,
        10,
    ),
    Control::new(c"Click Decay", [10, 450], 60, UNIT_MS, SCALING_10, 1),
    Control::new(c"Drive", [0, 240], 20, UNIT_DB, SCALING_10, 1).random_max(40),
];

const RESONATOR: [Control; 9] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 410, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 4, UNIT_SEMITONES, SCALING_NONE, 1).random_max(4),
    Control::new(c"Sweep Time", [1, 100], 18, UNIT_MS, SCALING_NONE, 1),
    Control::new(
        c"Tail Pitch Drift",
        [0, 60],
        15,
        UNIT_SEMITONES,
        SCALING_10,
        1,
    )
    .random_max(20),
    Control::new(c"Excitation", [0, 100], 65, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Exciter Width", [20, 300], 50, UNIT_MS, SCALING_100, 5),
    Control::new(c"Tone Cutoff", [180, 8000], 2000, UNIT_HZ, SCALING_NONE, 10),
    Control::new(c"Drive", [0, 240], 10, UNIT_DB, SCALING_10, 1).random_max(40),
];

const FM: [Control; 9] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 380, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 6, UNIT_SEMITONES, SCALING_NONE, 1).random_max(9),
    Control::new(c"Sweep Time", [1, 100], 24, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"FM Amount", [0, 500], 180, UNIT_NONE, SCALING_100, 5).random_max(250),
    Control::new(
        c"Modulator Ratio",
        [50, 600],
        270,
        UNIT_NONE,
        SCALING_100,
        5,
    )
    .random_max(350),
    Control::new(c"FM Decay", [2, 400], 58, UNIT_MS, SCALING_NONE, 1).random_max(95),
    Control::new(
        c"Modulator Sweep",
        [-12, 12],
        0,
        UNIT_SEMITONES,
        SCALING_NONE,
        1,
    )
    .random_max(4),
    Control::new(c"Drive", [0, 240], 30, UNIT_DB, SCALING_10, 1).random_max(40),
];

const HARD_SYNC: [Control; 8] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 380, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 5, UNIT_SEMITONES, SCALING_NONE, 1).random_max(8),
    Control::new(c"Sweep Time", [1, 100], 25, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sync Bend", [0, 120], 25, UNIT_NONE, SCALING_10, 1).random_max(30),
    Control::new(c"Sync Decay", [5, 500], 55, UNIT_MS, SCALING_NONE, 1).random_max(95),
    Control::new(c"Tail Ratio", [100, 600], 100, UNIT_NONE, SCALING_100, 5).random_max(125),
    Control::new(c"Drive", [0, 240], 20, UNIT_DB, SCALING_10, 1).random_max(40),
];

const WAVEFOLD: [Control; 9] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 365, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 6, UNIT_SEMITONES, SCALING_NONE, 1).random_max(8),
    Control::new(c"Sweep Time", [1, 100], 25, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Fold Amount", [0, 100], 18, UNIT_NONE, SCALING_10, 1).random_max(25),
    Control::new(c"Fold Decay", [2, 650], 75, UNIT_MS, SCALING_NONE, 1).random_max(115),
    Control::new(c"Fold Bias", [-80, 80], 8, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Clean Blend", [0, 100], 55, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Drive", [0, 240], 10, UNIT_DB, SCALING_10, 1).random_max(40),
];

const BIT_LOGIC: [Control; 10] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 330, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 6, UNIT_SEMITONES, SCALING_NONE, 1).random_max(8),
    Control::new(c"Sweep Time", [1, 100], 28, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Ramp Ratio", [100, 600], 200, UNIT_NONE, SCALING_100, 5).random_max(300),
    Control::new(
        c"Sample Clock",
        [500, 15000],
        4800,
        UNIT_HZ,
        SCALING_NONE,
        10,
    ),
    Control::new(c"Ramp Bits", [3, 12], 6, UNIT_NONE, SCALING_NONE, 1),
    Control::new(c"Logic Operation", [0, 3], 0, UNIT_ENUM, SCALING_NONE, 1),
    Control::new(c"Tone Cutoff", [160, 8500], 1650, UNIT_HZ, SCALING_NONE, 10).random_max(3000),
    Control::new(c"Drive", [0, 240], 20, UNIT_DB, SCALING_10, 1).random_max(40),
];

const SPECTRAL_PULSE: [Control; 7] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [70, 850], 320, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Snap Level", [0, 100], 45, UNIT_PERCENT, SCALING_NONE, 1).random_max(65),
    Control::new(c"Snap Center", [180, 3800], 1050, UNIT_HZ, SCALING_NONE, 10).random_max(2400),
    Control::new(
        c"Snap Bandwidth",
        [5, 100],
        45,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Snap Dispersion", [0, 200], 12, UNIT_MS, SCALING_10, 1),
    Control::new(c"Drive", [0, 240], 20, UNIT_DB, SCALING_10, 1).random_max(40),
];

const MODAL_DRUM: [Control; 8] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 475, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Upper Modes", [0, 100], 62, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Damping", [0, 100], 44, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(
        c"Strike Position",
        [0, 100],
        50,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Stick Level", [0, 100], 32, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(
        c"Stick Hardness",
        [0, 100],
        45,
        UNIT_PERCENT,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Drive", [0, 240], 10, UNIT_DB, SCALING_10, 1).random_max(40),
];

const NOISE_SWEEP: [Control; 8] = [
    Control::new(c"Tail Center", [650, 3600], 2100, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 95, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 16, UNIT_SEMITONES, SCALING_NONE, 1),
    Control::new(c"Sweep Time", [1, 100], 22, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Filter Q", [5, 120], 41, UNIT_NONE, SCALING_10, 1),
    Control::new(c"Q Sweep", [-30, 30], 0, UNIT_NONE, SCALING_10, 1),
    Control::new(c"Grain", [0, 100], 12, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Drive", [0, 240], 40, UNIT_DB, SCALING_10, 1).random_max(40),
];

const DELAY_DRUM: [Control; 7] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 425, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Loop Cutoff", [250, 8500], 1700, UNIT_HZ, SCALING_NONE, 10),
    Control::new(c"Strike Mix", [0, 200], 100, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Strike Width", [5, 200], 36, UNIT_MS, SCALING_10, 1),
    Control::new(c"Strike Tone", [200, 8500], 2600, UNIT_HZ, SCALING_NONE, 10),
    Control::new(c"Drive", [0, 240], 50, UNIT_DB, SCALING_10, 1).random_max(40),
];

const RING_MOD: [Control; 9] = [
    Control::new(c"Tail Tune", [650, 3600], 1320, UNIT_HZ, SCALING_10, 1),
    Control::new(c"Body Decay", [45, 1000], 330, UNIT_MS, SCALING_NONE, 1),
    Control::new(c"Sweep Depth", [0, 24], 5, UNIT_SEMITONES, SCALING_NONE, 1),
    Control::new(c"Sweep Time", [1, 100], 22, UNIT_MS, SCALING_NONE, 1),
    Control::new(
        c"Lower Oscillator Ratio",
        [50, 900],
        350,
        UNIT_NONE,
        SCALING_100,
        5,
    ),
    Control::new(c"Clang Level", [0, 100], 34, UNIT_PERCENT, SCALING_NONE, 1),
    Control::new(c"Clang Decay", [2, 600], 59, UNIT_MS, SCALING_NONE, 1),
    Control::new(
        c"Clang Pitch Envelope",
        [-24, 24],
        0,
        UNIT_SEMITONES,
        SCALING_NONE,
        1,
    ),
    Control::new(c"Drive", [0, 240], 30, UNIT_DB, SCALING_10, 1).random_max(40),
];
