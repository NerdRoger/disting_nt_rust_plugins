use core::f32::consts::{LOG2_10, LOG2_E};
use distingnt_api::api::math::exp2;

use crate::{
    mix::db_gain,
    models::{LAST_909_BURST, LAST_909_DECAY_SCALE, NOISE_CLOCK_STEP_HZ},
    random::{next_bits, signed_noise},
    wave_math::{positive_pow, sine},
    LayerPatch, Model,
};

const MAX_BURSTS: usize = 6;

fn tenths(ms: f32) -> u32 {
    (ms * 10.0 + 0.5) as u32
}

fn fade_frames(rate: u32) -> usize {
    (rate as usize * 5 + 500) / 1_000
}

pub(super) fn natural_frames(patch: &LayerPatch, rate: u32) -> usize {
    let p = &patch.controls;
    // Measure the duration in microseconds to round sample counts at boundaries.
    let micros = match patch.model {
        Model::Off => return 0,
        Model::Analog => {
            let burst_end =
                (p[0] as u32).saturating_sub(1) * tenths(p[1]) * 100 + tenths(p[3]) * 150;
            let tail_end = if p[6] > 0.0 { p[7] as u32 * 1500 } else { 0 };
            burst_end.max(tail_end)
        }
        Model::Machine909 => {
            let spacing = tenths(p[1]) * 100;
            let burst_end = LAST_909_BURST as u32 * spacing + tenths(p[3]) * 200;
            let tail_end = if p[6] > 0.0 {
                2 * spacing + p[7] as u32 * 1500
            } else {
                0
            };
            burst_end.max(tail_end)
        }
        Model::Reflection => p[0] as u32 * 1000 + tenths(p[2]) * 100 + p[3] as u32 * 1500,
    };
    (u64::from(micros) * u64::from(rate)).div_ceil(1_000_000) as usize + fade_frames(rate)
}

#[derive(Clone, Copy)]
struct BandPass {
    feed: f32,
    feedback: [f32; 2],
    state: [f32; 2],
}

impl BandPass {
    fn new(hz: f32, q: f32, rate: u32) -> Self {
        let turns = hz / rate as f32;
        let alpha = sine(turns) / (2.0 * q);
        let normalization = (1.0 + alpha).recip();
        Self {
            feed: alpha * normalization,
            feedback: [
                2.0 * sine(turns + 0.25) * normalization,
                (alpha - 1.0) * normalization,
            ],
            state: [0.0; 2],
        }
    }

    fn sample(&mut self, input: f32) -> f32 {
        let fed = input * self.feed;
        let output = fed + self.state[0];
        self.state = [
            self.feedback[0] * output + self.state[1],
            self.feedback[1] * output - fed,
        ];
        output
    }
}

#[derive(Clone, Copy)]
struct Bursts {
    gains: [f32; MAX_BURSTS],
    last: usize,
    spacing_ticks: u32,
    attack: f32,
    decay: f32,
    last_decay: f32,
    index: usize,
}

impl Bursts {
    fn new(
        count: usize,
        spacing: f32,
        balance: f32,
        decay_ms: f32,
        rate: u32,
        clocked: bool,
    ) -> Self {
        let last = count.saturating_sub(1);
        let mut gains = [0.0; MAX_BURSTS];
        let mut original_power = 0.0;
        let mut balanced_power = 0.0;
        let mut analog_gain = 1.0;
        for (index, gain) in gains.iter_mut().take(count).enumerate() {
            let original = if clocked {
                0.8 + 0.075 * index as f32
            } else {
                analog_gain
            };
            let position = if last == 0 {
                0.0
            } else {
                2.0 * index as f32 / last as f32 - 1.0
            };
            *gain = original * exp2(balance * 0.01 * position);
            original_power += original * original;
            balanced_power += *gain * *gain;
            analog_gain *= 0.92;
        }
        let trim = positive_pow(original_power / balanced_power, 0.5);
        for gain in gains.iter_mut().take(count) {
            *gain *= trim;
        }
        let decay = decay_factor(decay_ms);
        Self {
            gains,
            last,
            spacing_ticks: tenths(spacing) * rate,
            attack: if clocked { (0.15_f32).recip() } else { 5.0 },
            decay,
            last_decay: if clocked {
                decay_factor(decay_ms * LAST_909_DECAY_SCALE)
            } else {
                decay
            },
            index: 0,
        }
    }

    fn sample(&mut self, frame: usize, tick_ms: f32) -> f32 {
        let ticks = frame as u32 * 10_000;
        if self.index < self.last && ticks >= (self.index as u32 + 1) * self.spacing_ticks {
            self.index += 1;
        }
        let age = (ticks - self.index as u32 * self.spacing_ticks) as f32 * tick_ms;
        let decay = if self.index == self.last {
            self.last_decay
        } else {
            self.decay
        };
        (age * self.attack).min(1.0)
            * exp2(age * decay)
            * self.gains.get(self.index).copied().unwrap_or(0.0)
    }
}

fn decay_factor(ms: f32) -> f32 {
    -2.0 * LOG2_10 / ms
}

#[derive(Clone, Copy)]
struct Tail {
    delay: f32,
    attack: f32,
    decay: f32,
    level: f32,
}

impl Tail {
    fn new(delay: f32, attack: f32, decay: f32, level: f32) -> Self {
        Self {
            delay,
            attack: attack.recip(),
            decay: decay_factor(decay),
            level: level * 0.01,
        }
    }

    fn sample(self, time: f32) -> f32 {
        let age = (time - self.delay).max(0.0);
        (age * self.attack).min(1.0) * exp2(age * self.decay) * self.level
    }
}

#[derive(Clone, Copy)]
struct Clock {
    // Use the prototype's phase precision so fractional clock rates retain its noise pattern.
    phase: f64,
    step: f64,
    bit: f32,
}

impl Clock {
    fn sample(&mut self, seed: &mut u32) -> f32 {
        while self.phase >= 1.0 {
            self.bit = if next_bits(seed) < 0x8000_0000 {
                -1.0
            } else {
                1.0
            };
            self.phase -= 1.0;
        }
        self.phase += self.step;
        self.bit
    }
}

#[derive(Clone, Copy)]
enum Engine {
    Analog {
        bursts: Bursts,
        tail: Tail,
    },
    Machine909 {
        bursts: Bursts,
        tail: Tail,
        tail_filter: BandPass,
        clock: Clock,
    },
    Reflection {
        delay: f32,
        first_frame: usize,
        attack: f32,
        decay: f32,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Voice {
    engine: Engine,
    filter: BandPass,
    seed: u32,
    boost: f32,
    drive_mix: f32,
    frame_ms: f32,
    tick_ms: f32,
    last: usize,
    fade_step: f32,
    pub(super) position: usize,
}

impl Voice {
    pub(super) fn new(patch: &LayerPatch, layer: usize, rate: u32, length: usize) -> Option<Self> {
        let (engine, filter, drive) = match patch.model {
            Model::Off => return None,
            Model::Analog => {
                let [count, spacing, balance, decay, frequency, focus, tail_level, tail_decay, drive] =
                    patch.controls;
                (
                    Engine::Analog {
                        bursts: Bursts::new(count as usize, spacing, balance, decay, rate, false),
                        tail: Tail::new(0.0, 2.0, tail_decay, tail_level),
                    },
                    BandPass::new(frequency, focus, rate),
                    drive,
                )
            }
            Model::Machine909 => {
                let [clock, spacing, balance, decay, snap_hz, tail_hz, tail_level, tail_decay, drive] =
                    patch.controls;
                (
                    Engine::Machine909 {
                        bursts: Bursts::new(
                            LAST_909_BURST + 1,
                            spacing,
                            balance,
                            decay,
                            rate,
                            true,
                        ),
                        tail: Tail::new(2.0 * spacing, 9.0, tail_decay, tail_level),
                        tail_filter: BandPass::new(tail_hz, 0.75, rate),
                        clock: Clock {
                            phase: 1.0,
                            step: f64::from(clock) * f64::from(NOISE_CLOCK_STEP_HZ)
                                / f64::from(rate),
                            bit: 0.0,
                        },
                    },
                    BandPass::new(snap_hz, 0.8, rate),
                    drive,
                )
            }
            Model::Reflection => {
                let [delay, brightness, attack, decay, drive, ..] = patch.controls;
                (
                    Engine::Reflection {
                        delay,
                        first_frame: (delay as usize * rate as usize).div_ceil(1000),
                        attack,
                        decay: decay_factor(decay),
                    },
                    BandPass::new(brightness, 0.65, rate),
                    drive,
                )
            }
        };
        Some(Self {
            engine,
            filter,
            seed: (layer as u32 + 1).wrapping_mul(0x56d6_2e11),
            boost: db_gain(drive),
            drive_mix: (drive / 5.0).min(1.0),
            frame_ms: 1000.0 / rate as f32,
            tick_ms: 0.1 / rate as f32,
            last: length.checked_sub(1)?,
            fade_step: (fade_frames(rate) as f32).recip(),
            position: 0,
        })
    }

    pub(super) fn render(&mut self, samples: &mut [f32]) {
        for output in samples {
            let frame = self.position;
            let time = frame as f32 * self.frame_ms;
            let raw = match &mut self.engine {
                Engine::Analog { bursts, tail } => {
                    let snap = bursts.sample(frame, self.tick_ms);
                    2.5 * self.filter.sample(signed_noise(&mut self.seed))
                        * (snap + tail.sample(time))
                }
                Engine::Machine909 {
                    bursts,
                    tail,
                    tail_filter,
                    clock,
                } => {
                    let bit = clock.sample(&mut self.seed);
                    let snap = bursts.sample(frame, self.tick_ms);
                    1.65 * self.filter.sample(bit) * snap
                        + 1.45 * tail_filter.sample(bit) * tail.sample(time)
                }
                Engine::Reflection {
                    delay,
                    first_frame,
                    attack,
                    decay,
                } => {
                    if frame >= *first_frame {
                        let age = (time - *delay).max(0.0);
                        let rise = (age / *attack).min(1.0);
                        let envelope = rise
                            * rise
                            * (3.0 - 2.0 * rise)
                            * exp2((age - *attack).max(0.0) * *decay);
                        2.15 * self.filter.sample(signed_noise(&mut self.seed)) * envelope
                    } else {
                        0.0
                    }
                }
            };
            let shaped = if self.drive_mix > 0.0 {
                let x = raw * self.boost;
                let inverse = exp2(-2.0 * LOG2_E * x.abs());
                let saturated = ((1.0 - inverse) / (1.0 + inverse)).copysign(x);
                raw + (saturated - raw) * self.drive_mix
            } else {
                raw
            };
            *output = shaped * ((self.last - frame) as f32 * self.fade_step).min(1.0);
            self.position += 1;
        }
    }
}
