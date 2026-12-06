//! Tom Lab synthesis. The render worker retains this state between slices.
use core::f32::consts::{FRAC_PI_2, FRAC_PI_4, LOG2_10, LOG2_E, TAU};
use distingnt_api::api::math::exp2;

use crate::{
    mix::db_gain,
    models::Model,
    pitch_scale,
    random::signed_noise,
    spectral::SpectralPulse,
    wave_math::{one_pole_coefficient, positive_pow, sine, wrap, DampedMode},
    LayerPatch,
};

const NOISE_SEED: u32 = 0x56d62e11;
const LOG2_DECAY: f32 = -2000.0 * LOG2_10;

fn decay(seconds: f32, milliseconds: f32) -> f32 {
    exp2(LOG2_DECAY * seconds / milliseconds)
}

fn ceil_frames(frames: f32) -> usize {
    let whole = frames as usize;
    whole + usize::from(frames > whole as f32)
}

pub(super) fn natural_frames(patch: &LayerPatch, rate: u32) -> usize {
    let [_, body, ..] = patch.controls;
    let decay_ms = match patch.model {
        Model::TwoHead => body.max(patch.controls[5]),
        Model::PitchSweep => body.max(patch.controls[7]),
        _ => body,
    };
    ceil_frames(rate as f32 * (decay_ms * 0.0015 + 0.005))
}

pub(super) fn delay_scratch_frames(rate: u32) -> usize {
    // 65 Hz with global Tune at -12 semitones is a 32.5 Hz loop.
    (2 * rate as usize).div_ceil(65) + 1
}

fn bipolar_sine(turns: f32) -> f32 {
    sine(turns - turns as i32 as f32 + 1.0)
}

fn rotation(turns: f32) -> [f32; 2] {
    [sine(turns + 0.25), sine(turns)]
}

fn rotate([real, imaginary]: [f32; 2], [cos, sin]: [f32; 2], loss: f32) -> [f32; 2] {
    [
        loss * (real * cos - imaginary * sin),
        loss * (real * sin + imaginary * cos),
    ]
}

#[derive(Clone, Copy)]
struct Pole {
    value: f32,
    coefficient: f32,
}

impl Pole {
    fn new(hz: f32, rate: u32) -> Self {
        Self {
            value: 0.0,
            coefficient: one_pole_coefficient(hz, rate),
        }
    }

    fn next(&mut self, sample: f32) -> f32 {
        self.value += self.coefficient * (sample - self.value);
        self.value
    }
}

#[derive(Clone, Copy)]
struct NoiseBand {
    seed: u32,
    low: Pole,
    high: Pole,
}

impl NoiseBand {
    fn new(low: f32, high: f32, rate: u32) -> Self {
        Self {
            seed: NOISE_SEED,
            low: Pole::new(low, rate),
            high: Pole::new(high, rate),
        }
    }

    fn next(&mut self) -> f32 {
        let sample = signed_noise(&mut self.seed);
        2.0 * (self.high.next(sample) - self.low.next(sample))
    }
}

#[derive(Clone, Copy)]
struct TwoHead {
    batter: [f32; 2],
    bottom: [f32; 2],
    bottom_rotation: [f32; 2],
    coupling: [f32; 2],
    batter_loss: f32,
    bottom_loss: f32,
    stick: NoiseBand,
}

impl TwoHead {
    fn next(&mut self, turns: f32, time: f32, level: f32, stick: f32) -> f32 {
        let [br, bi] = rotate(self.batter, rotation(turns), self.batter_loss);
        let [lr, li] = rotate(self.bottom, self.bottom_rotation, self.bottom_loss);
        let [cos, sin] = self.coupling;
        self.batter = [cos * br - sin * li, cos * bi + sin * lr];
        self.bottom = [cos * lr - sin * bi, cos * li + sin * br];
        self.batter[1]
            + self.bottom[1] * level * 0.01
            + self.stick.next() * decay(time, 11.0) * stick * 0.01
    }
}

#[derive(Clone, Copy)]
struct Modal {
    modes: [DampedMode; 5],
    stick: NoiseBand,
}

impl Modal {
    fn new(base: f32, body: f32, p: &[f32], rate: u32) -> Self {
        let position = (p[4] - 50.0) / 50.0;
        let damping = 0.5 + p[3] / 55.0;
        let strength = p[2] * 0.01;
        let mode = |ratio, level, duration: f32, edge| {
            DampedMode::new((
                base * ratio,
                LOG2_DECAY / (duration * rate as f32),
                level * (1.0 + position * edge),
            ))
        };
        let modes = [
            mode(1.00, 0.86, body, -0.55),
            mode(1.59, 0.57 * strength, body * 0.66 / damping, 0.70),
            mode(2.14, 0.37 * strength, body * 0.45 / damping, -0.40),
            mode(2.92, 0.21 * strength, body * 0.25 / damping, 0.90),
            mode(3.60, 0.12 * strength, body * 0.17 / damping, 0.80),
        ];
        Self {
            modes,
            stick: NoiseBand::new(650.0, 1200.0 + p[6] * 72.0, rate),
        }
    }

    fn next(&mut self, frame: usize, time: f32, p: &[f32]) -> f32 {
        let mut sum = 0.0;
        for mode in &mut self.modes {
            if frame % 256 == 0 {
                mode.anchor(frame);
            }
            sum += mode.next();
        }
        sum + self.stick.next() * decay(time, 13.0 - p[6] * 0.1) * p[5] / 70.0
    }
}

#[derive(Clone, Copy)]
struct Delay {
    strike: NoiseBand,
    lowpass: Pole,
    dc: Pole,
    length: usize,
    write: usize,
    delay: f32,
    feedback: f32,
}

impl Delay {
    fn new(base: f32, body: f32, p: &[f32], rate: u32, scratch: &mut [f32]) -> Option<Self> {
        let period = base.recip();
        let lowpass = Pole::new(p[2], rate);
        let pole = 1.0 - lowpass.coefficient;
        let [cos, sin] = rotation(base);
        let real = 1.0 - pole * cos;
        let imaginary = pole * sin;
        let phase_delay = atan_positive(imaginary / real) / (TAU * base);
        let magnitude =
            lowpass.coefficient / positive_pow(real * real + imaginary * imaginary, 0.5);
        let length = ceil_frames(period) + 1;
        scratch.get_mut(..length)?.fill(0.0);
        Some(Self {
            strike: NoiseBand::new(80.0, p[5], rate),
            lowpass,
            dc: Pole::new(14.0, rate),
            length,
            write: 0,
            delay: period - phase_delay,
            feedback: (decay(period / rate as f32, body) / magnitude).min(0.9999),
        })
    }

    fn next(&mut self, time: f32, width: f32, direct: f32, scratch: &mut [f32]) -> f32 {
        let mut read = self.write as f32 - self.delay;
        if read < 0.0 {
            read += self.length as f32;
        }
        let index = (read as usize).min(self.length - 1);
        let next = if index + 1 == self.length {
            0
        } else {
            index + 1
        };
        let (Some(first), Some(second)) = (scratch.get(index).copied(), scratch.get(next).copied())
        else {
            return 0.0;
        };
        let Some(dest) = scratch.get_mut(self.write) else {
            return 0.0;
        };
        let delayed = first + (second - first) * (read - index as f32);
        let stroke = if time < width {
            self.strike.next() * sine(0.5 * time / width) * 0.85
        } else {
            0.0
        };
        let sample = self.lowpass.next(delayed) * self.feedback + stroke;
        *dest = sample;
        self.write += 1;
        if self.write == self.length {
            self.write = 0;
        }
        let output = sample + stroke * (direct * 0.01 - 1.0);
        output - self.dc.next(output)
    }
}

fn atan_positive(value: f32) -> f32 {
    let (offset, x) = if value > 2.414_213_7 {
        (FRAC_PI_2, -value.recip())
    } else if value > 0.414_213_57 {
        (FRAC_PI_4, (value - 1.0) / (value + 1.0))
    } else {
        (0.0, value)
    };
    let squared = x * x;
    offset
        + x * (1.0
            - squared * (1.0 / 3.0 - squared * (1.0 / 5.0 - squared * (1.0 / 7.0 - squared / 9.0))))
}

#[derive(Clone, Copy)]
enum Engine {
    TwoHead(TwoHead),
    Sweep {
        phase: f32,
        curvature: f32,
        click: NoiseBand,
    },
    Resonator {
        state: [f32; 2],
        loss: f32,
        pulse_gain: f32,
        tone: Pole,
    },
    Fm {
        carrier: f32,
        modulator: f32,
    },
    Sync {
        leader: f32,
        follower: f32,
        low1: Pole,
        low2: Pole,
        dc: Pole,
    },
    Fold {
        phase: f32,
        low: Pole,
        dc: Pole,
    },
    Logic {
        clock: f64,
        clock_step: f64,
        first: f32,
        second: f32,
        held: f32,
        low: Pole,
        dc: Pole,
    },
    Spectral(SpectralPulse),
    Modal(Modal),
    Noise {
        seed: u32,
        band: f32,
        low: f32,
    },
    Delay(Delay),
    Ring {
        body: f32,
        clang: f32,
    },
}

#[derive(Clone, Copy)]
pub(super) struct Voice {
    engine: Engine,
    pub(super) position: usize,
    last: usize,
    dt: f32,
    base: f32,
    boost: f32,
    drive_mix: f32,
}

impl Voice {
    pub(super) fn new(
        patch: &LayerPatch,
        rate: u32,
        length: usize,
        scratch: &mut [f32],
    ) -> Option<Self> {
        let p = &patch.controls;
        let dt = (rate as f32).recip();
        let base = p[0] * dt;
        let body = p[1];
        let engine = match patch.model {
            Model::Off => return None,
            Model::TwoHead => Engine::TwoHead(TwoHead {
                batter: [1.0, 0.0],
                bottom: [0.0, 0.0],
                bottom_rotation: rotation(base * pitch_scale(p[4])),
                coupling: rotation(base * 0.0024 * p[6]),
                batter_loss: decay(dt, body),
                bottom_loss: decay(dt, p[5]),
                stick: NoiseBand::new(650.0, p[9], rate),
            }),
            Model::PitchSweep => Engine::Sweep {
                phase: 0.0,
                curvature: exp2(p[4] / 50.0),
                click: NoiseBand::new(900.0, p[6], rate),
            },
            Model::Resonator => Engine::Resonator {
                state: [0.0, 0.0],
                loss: decay(dt, body),
                pulse_gain: p[5] * 0.01 * positive_pow(0.5 / p[6], 0.5).min(1.0),
                tone: Pole::new(p[7], rate),
            },
            Model::Fm => Engine::Fm {
                carrier: 0.0,
                modulator: 0.0,
            },
            Model::HardSync => Engine::Sync {
                leader: 0.0,
                follower: 0.0,
                low1: Pole::new(12000.0, rate * 4),
                low2: Pole::new(12000.0, rate * 4),
                dc: Pole::new(12.0, rate),
            },
            Model::Wavefold => Engine::Fold {
                phase: 0.0,
                low: Pole::new(14000.0, rate * 4),
                dc: Pole::new(16.0, rate),
            },
            Model::BitLogic => Engine::Logic {
                clock: 1.0,
                clock_step: f64::from(p[5]) / f64::from(rate),
                first: 0.0,
                second: 0.31,
                held: 0.0,
                low: Pole::new(p[8], rate),
                dc: Pole::new(18.0, rate),
            },
            Model::SpectralPulse => {
                Engine::Spectral(SpectralPulse::new(p[0], body, p[2], p[3], p[4], p[5]))
            }
            Model::ModalDrum => Engine::Modal(Modal::new(base, body, p, rate)),
            Model::NoiseSweep => Engine::Noise {
                seed: NOISE_SEED,
                band: 0.0,
                low: 0.0,
            },
            Model::DelayDrum => Engine::Delay(Delay::new(base, body, p, rate, scratch)?),
            Model::RingMod => Engine::Ring {
                body: 0.0,
                clang: 0.0,
            },
        };
        let drive = *p.get(patch.model.controls().len().checked_sub(1)?)?;
        Some(Self {
            engine,
            position: 0,
            last: length.checked_sub(1)?,
            dt,
            base,
            boost: db_gain(drive),
            drive_mix: (drive / 5.0).min(1.0),
        })
    }

    pub(super) fn render(&mut self, patch: &LayerPatch, samples: &mut [f32], scratch: &mut [f32]) {
        for sample in samples {
            let frame = self.position;
            let time = self.dt * frame as f32;
            let mut raw = self.next(patch, time, scratch);
            if !matches!(self.engine, Engine::Resonator { .. } | Engine::Delay(_)) {
                raw *= (time / 0.0007).min(1.0);
            }
            if self.drive_mix > 0.0 {
                let edge = exp2(-2.0 * LOG2_E * (raw * self.boost).abs());
                let saturated = ((1.0 - edge) / (1.0 + edge)).copysign(raw);
                raw += (saturated - raw) * self.drive_mix;
            }
            *sample = raw * (((self.last - frame) as f32 * self.dt) / 0.005).min(1.0);
            self.position += 1;
        }
    }

    fn next(&mut self, patch: &LayerPatch, time: f32, scratch: &mut [f32]) -> f32 {
        let p = &patch.controls;
        let base = self.base;
        let body = || decay(time, p[1]);
        let sweep = |t| base * pitch_scale(p[2] * decay(t, p[3]));
        match &mut self.engine {
            Engine::TwoHead(head) => head.next(sweep(time), time, p[7], p[8]),
            Engine::Sweep {
                phase,
                curvature,
                click,
            } => {
                let span = p[3] * 0.001;
                let sweep_time = if p[4] == 0.0 {
                    time
                } else {
                    span * positive_pow(time / span, *curvature)
                };
                let sample = sine(*phase) * body();
                *phase = wrap(*phase + sweep(sweep_time));
                sample + click.next() * decay(time, p[7]) * p[5] * 0.01
            }
            Engine::Resonator {
                state,
                loss,
                pulse_gain,
                tone,
            } => {
                let width = p[6] * 0.001;
                let pulse = if time < width {
                    sine(time / width) * *pulse_gain
                } else {
                    0.0
                };
                *state = rotate(
                    *state,
                    rotation(sweep(time) * pitch_scale(p[4] * decay(time, 90.0))),
                    *loss,
                );
                state[1] += pulse * *loss;
                tone.next(state[0] * 1.5 + pulse * 0.32)
            }
            Engine::Fm { carrier, modulator } => {
                let envelope = decay(time, p[6]);
                let modulation = p[4] * envelope * sine(*modulator) / TAU;
                let sample = bipolar_sine(*carrier + modulation) * body();
                *carrier = wrap(*carrier + sweep(time));
                *modulator = wrap(*modulator + base * p[5] * pitch_scale(p[7] * envelope));
                sample
            }
            Engine::Sync {
                leader,
                follower,
                low1,
                low2,
                dc,
            } => {
                let step = sweep(time) * 0.25;
                let ratio = p[6] + p[4] * decay(time, p[5]);
                for _ in 0..4 {
                    low2.next(low1.next(sine(*follower)));
                    *leader += step;
                    if *leader >= 1.0 {
                        *leader -= 1.0;
                        *follower = wrap(*leader * ratio);
                    } else {
                        *follower = wrap(*follower + step * ratio);
                    }
                }
                (low2.value - dc.next(low2.value)) * body()
            }
            Engine::Fold { phase, low, dc } => {
                let step = sweep(time) * 0.25;
                let amount = 1.0 + p[4] * decay(time, p[5]);
                let offset = p[6] * 0.01 * (1.0 - amount.recip());
                let clean = sine(*phase + 3.0 * step);
                for _ in 0..4 {
                    let driven = (sine(*phase) + offset) * amount;
                    // The extra periods keep the input to wrap nonnegative over the fold range.
                    let folded = 1.0 - (4.0 * wrap((driven + 21.0) * 0.25) - 2.0).abs();
                    low.next(folded);
                    *phase = wrap(*phase + step);
                }
                let wet = low.value - dc.next(low.value);
                (wet + (clean - wet) * p[7] * 0.01) * body()
            }
            Engine::Logic {
                clock,
                clock_step,
                first,
                second,
                held,
                low,
                dc,
            } => {
                if *clock >= 1.0 {
                    *clock -= 1.0;
                    let levels = 1 << p[6] as u32;
                    let mask = levels - 1;
                    let a = (*first * levels as f32) as u32;
                    let b = (*second * levels as f32) as u32;
                    let value = match p[7] as u8 {
                        1 => a & b,
                        2 => a | b,
                        3 => a + b,
                        _ => a ^ b,
                    };
                    *held = 2.0 * (value & mask) as f32 / mask as f32 - 1.0;
                    let step = sweep(time) / (p[5] * self.dt);
                    *first = wrap(*first + step);
                    *second = wrap(*second + step * p[4]);
                }
                *clock += *clock_step;
                let filtered = low.next(*held);
                (filtered - dc.next(filtered)) * body()
            }
            Engine::Spectral(pulse) => pulse.sample(time),
            Engine::Modal(modal) => modal.next(self.position, time, p),
            Engine::Noise { seed, band, low } => {
                let frequency = sweep(time);
                let focus = (p[4] * exp2(p[5] * decay(time, p[3]))).clamp(0.25, 32.0);
                let g = sine(frequency * 0.5) / sine(0.25 + frequency * 0.5);
                let output =
                    (*band + g * (signed_noise(seed) - *low)) / (1.0 + g * (g + focus.recip()));
                *low += 2.0 * g * output;
                *band = 2.0 * output - *band;
                let compensation =
                    (0.55 * positive_pow((frequency * focus).recip(), 0.5)).min(12.0);
                output * compensation * body() * (1.0 + p[6] * 0.0085 * sine(73.0 * time))
            }
            Engine::Delay(delay) => delay.next(time, p[4] * 0.001, p[3], scratch),
            Engine::Ring { body: phase, clang } => {
                // The product of the two oscillators leaves the difference and sum tones.
                let envelope = decay(time, p[6]);
                let sample = sine(*phase + 0.25) - sine(*clang + 0.25) * p[5] * 0.01 * envelope;
                let step = sweep(time);
                *phase = wrap(*phase + step);
                *clang = wrap(*clang + step * (2.0 * p[4] + 1.0) * pitch_scale(p[7] * envelope));
                sample * body()
            }
        }
    }
}
