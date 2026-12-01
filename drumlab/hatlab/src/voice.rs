use core::f32::consts::{FRAC_1_SQRT_2, LN_10, LOG2_E, PI};
use distingnt_api::api::math::exp2;

use crate::{
    mix::TailTaper,
    random::signed_noise,
    wave_math::{one_pole_coefficient, positive_pow, sine, wrap},
    Articulation, LayerPatch, Model,
};

const BODY_MODES: usize = 4;
const MODES: usize = BODY_MODES + 120;
const FIR_TAPS: usize = 33;
const DELAY_RATIOS: [f32; 5] = [0.53, 0.79, 1.0, 1.36, 1.83];

pub(crate) fn scratch_frames(rate: u32) -> usize {
    // Maximum sum of the five delay lengths at Size 10 ms and Spread 150%.
    ((rate as usize * 577).div_ceil(10_000) + DELAY_RATIOS.len()).max(MODES * 4)
}

fn decay_step(ms: f32, rate: u32) -> f32 {
    exp2(-2.0 * LN_10 * LOG2_E * 1000.0 / (ms * rate as f32))
}

fn seed(layer: usize, salt: u32) -> u32 {
    let bits = ((layer as u32 + 1).wrapping_mul(0x56d6_2e11)) ^ salt;
    if bits == 0 {
        1
    } else {
        bits
    }
}

#[derive(Clone, Copy)]
struct Filter {
    b: [f32; 3],
    a: [f32; 2],
    z: [f32; 2],
}

impl Filter {
    fn new(hz: f32, q: f32, rate: u32, high_pass: bool) -> Self {
        let frequency = (hz / rate as f32).min(0.45);
        let cosine = sine(frequency + 0.25);
        let alpha = sine(frequency) / (2.0 * q);
        let inverse = 1.0 / (1.0 + alpha);
        let b = if high_pass {
            let b0 = (1.0 + cosine) * inverse * 0.5;
            [b0, -2.0 * b0, b0]
        } else {
            let b0 = alpha * inverse;
            [b0, 0.0, -b0]
        };
        Self {
            b,
            a: [-2.0 * cosine * inverse, (1.0 - alpha) * inverse],
            z: [0.0; 2],
        }
    }

    fn band(hz: f32, q: f32, rate: u32) -> Self {
        Self::new(hz, q, rate, false)
    }

    fn high(hz: f32, q: f32, rate: u32) -> Self {
        Self::new(hz, q, rate, true)
    }

    fn sample(&mut self, input: f32) -> f32 {
        let output = self.b[0] * input + self.z[0];
        self.z[0] = self.z[1] + self.b[1] * input - self.a[0] * output;
        self.z[1] = self.b[2] * input - self.a[1] * output;
        output
    }
}

#[derive(Clone, Copy)]
struct Shelf {
    b0: f32,
    b1: f32,
    a1: f32,
    state: f32,
}

impl Shelf {
    fn new(hz: f32, rate: u32, blue: bool) -> Self {
        let warp = |hz: f32| {
            let turns = hz / (rate as f32 * 2.0);
            sine(turns) / sine(turns + 0.25)
        };
        let lower = warp(hz);
        let upper = warp(2.0 * hz);
        let (pole, zero) = if blue { (upper, lower) } else { (lower, upper) };
        let scale = pole / (zero * (1.0 + pole));
        Self {
            b0: scale * (1.0 + zero),
            b1: scale * (zero - 1.0),
            a1: (pole - 1.0) / (pole + 1.0),
            state: 0.0,
        }
    }

    fn sample(&mut self, input: f32) -> f32 {
        let output = self.b0 * input + self.state;
        self.state = self.b1 * input - self.a1 * output;
        output
    }
}

#[derive(Clone, Copy)]
enum Color {
    White,
    Shelves([Shelf; 5]),
    Brown { pole: f32, previous: f32 },
    Violet { pole: f32, previous: f32 },
}

impl Color {
    fn new(model: Model, rate: u32) -> Self {
        match model {
            Model::Pink | Model::Blue => Self::Shelves(
                [30.0, 120.0, 480.0, 1920.0, 7680.0]
                    .map(|hz| Shelf::new(hz, rate, model == Model::Blue)),
            ),
            Model::Brown => Self::Brown {
                pole: 1.0 - one_pole_coefficient(20.0, rate),
                previous: 0.0,
            },
            Model::Violet => Self::Violet {
                pole: 1.0 - one_pole_coefficient(20.0, rate),
                previous: 0.0,
            },
            _ => Self::White,
        }
    }

    fn sample(&mut self, mut input: f32) -> f32 {
        match self {
            Self::White => input,
            Self::Shelves(shelves) => {
                for shelf in shelves {
                    input = shelf.sample(input);
                }
                input
            }
            Self::Brown { pole, previous } => {
                *previous = input + *pole * *previous;
                *previous
            }
            Self::Violet { pole, previous } => {
                let output = input - *pole * *previous;
                *previous = input;
                output
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Noise {
    filter: Filter,
    color: Color,
    seed: u32,
    energy_filter: Filter,
    white_filter: Filter,
    energy_color: Color,
    energy: [f32; 2],
    measured: usize,
    level: f32,
}

impl Noise {
    const ENERGY_FRAMES: usize = 4096;

    fn new(model: Model, p: &[f32; 6], rate: u32, layer: usize) -> Self {
        let filter = Filter::band(p[0], p[1], rate);
        let color = Color::new(model, rate);
        let salt = (model as u32 - Model::White as u32).wrapping_mul(0x9e37_79b9);
        Self {
            filter,
            color,
            seed: seed(layer, salt),
            energy_filter: filter,
            white_filter: filter,
            energy_color: color,
            energy: [0.0; 2],
            measured: if model == Model::White {
                Self::ENERGY_FRAMES
            } else {
                0
            },
            level: 1.25,
        }
    }

    fn prepare(&mut self) -> bool {
        if self.measured == Self::ENERGY_FRAMES {
            return true;
        }
        // Match colored-noise band energy to white noise at the current Q and brightness.
        let end = (self.measured + 256).min(Self::ENERGY_FRAMES);
        for frame in self.measured..end {
            let impulse = if frame == 0 { 1.0 } else { 0.0 };
            let white = self.white_filter.sample(impulse);
            let colored = self.energy_filter.sample(self.energy_color.sample(impulse));
            self.energy[0] += white * white;
            self.energy[1] += colored * colored;
        }
        self.measured = end;
        if end == Self::ENERGY_FRAMES {
            self.level *= positive_pow(self.energy[0] / self.energy[1], 0.5);
            true
        } else {
            false
        }
    }

    fn sample(&mut self) -> f32 {
        self.filter
            .sample(self.color.sample(signed_noise(&mut self.seed)))
            * self.level
    }
}

#[derive(Clone, Copy)]
struct Pulse {
    step: f32,
    drift: f32,
    drift_step: f32,
    drift_interval: usize,
    remaining: usize,
    phase: f32,
    seed: u32,
}

impl Pulse {
    fn sample(&mut self, duty: f32) -> f32 {
        fn edge(phase: f32, step: f32) -> f32 {
            if phase < step {
                let distance = 1.0 - phase / step;
                -distance * distance
            } else if phase > 1.0 - step {
                let distance = 1.0 + (phase - 1.0) / step;
                distance * distance
            } else {
                0.0
            }
        }

        if self.remaining == 0 {
            self.drift_step =
                (0.12 * signed_noise(&mut self.seed) - self.drift) / self.drift_interval as f32;
            self.remaining = self.drift_interval;
        }
        let step = self.step * (1.0 + self.drift);
        self.drift += self.drift_step;
        self.remaining -= 1;
        let falling = wrap(self.phase + 1.0 - duty);
        let square = if self.phase < duty { 2.0 } else { 0.0 };
        let output = square - 2.0 * duty + edge(self.phase, step) - edge(falling, step);
        self.phase = wrap(self.phase + step);
        output
    }
}

#[derive(Clone, Copy)]
struct Metal {
    band: Filter,
    high: Filter,
    pulses: [Pulse; 6],
    duty: f32,
}

impl Metal {
    fn new(p: &[f32; 6], rate: u32, layer: usize) -> Self {
        let frequencies = [203.0, 297.0, 369.0, 523.0, 611.0, 817.0];
        let tuning = exp2(p[2] / 12.0);
        Self {
            band: Filter::band(p[0], p[1], rate),
            high: Filter::high((p[0] * 0.56).max(2200.0), FRAC_1_SQRT_2, rate),
            pulses: core::array::from_fn(|i| {
                let hz = 203.0 + (frequencies[i] - 203.0) * p[3] * 0.01;
                let mut seed = seed(layer, (i as u32 + 1).wrapping_mul(0x21f0_aaad));
                let frequency = 105 + i * 31;
                Pulse {
                    step: hz * tuning / rate as f32,
                    drift: 0.12 * signed_noise(&mut seed),
                    drift_step: 0.0,
                    drift_interval: (rate as usize + frequency / 2) / frequency,
                    remaining: 0,
                    phase: i as f32 * 0.17,
                    seed,
                }
            }),
            duty: p[4] * 0.01,
        }
    }

    fn sample(&mut self) -> f32 {
        let sum = self
            .pulses
            .iter_mut()
            .fold(0.0, |sum, pulse| sum + pulse.sample(self.duty));
        self.band.sample(self.high.sample(sum)) * 0.98
    }
}

#[derive(Clone, Copy)]
struct Modal {
    seed: u32,
    filter: Filter,
    bloom: f32,
    bloom_step: f32,
    strike: f32,
    strike_step: f32,
}

impl Modal {
    fn new(p: &[f32; 6], rate: u32, layer: usize, ms: f32, scratch: &mut [f32]) -> Option<Self> {
        let mut mode_seed = seed(layer, 0x045d_9f3b);
        let spacing = p[1] * 0.01;
        let low = p[0] * (1.0 - 0.14 * spacing);
        let high = (rate as f32 * 0.45).min(p[0] * (1.0 + 1.5 * spacing));
        let body_ratios = [0.54, 0.65, 0.73, 0.81];
        for (i, mode) in scratch
            .get_mut(..MODES * 4)?
            .chunks_exact_mut(4)
            .enumerate()
        {
            let (hz, weight, life) = if let Some(&ratio) = body_ratios.get(i) {
                (
                    p[0] * (1.0 + (ratio - 1.0) * spacing),
                    0.048 + 0.012 * signed_noise(&mut mode_seed),
                    0.15 + i as f32 * 0.045,
                )
            } else {
                let position =
                    ((i - BODY_MODES) as f32 + 0.5 + 0.47 * signed_noise(&mut mode_seed))
                        / (MODES - BODY_MODES) as f32;
                (
                    low + (high - low) * positive_pow(position, 0.8),
                    (0.048 + 0.012 * signed_noise(&mut mode_seed)) * (1.0 - 0.3 * position),
                    0.72 + 0.13 * signed_noise(&mut mode_seed) - 0.19 * position,
                )
            };
            let phase = 0.5 * (1.0 + signed_noise(&mut mode_seed)) + 0.5;
            let step = hz / rate as f32;
            let half = sine(step * 0.5);
            let loss = decay_step(ms * life, rate);
            mode.copy_from_slice(&[
                weight * sine(phase),
                weight * sine(phase + 0.25),
                loss * sine(step),
                loss * (1.0 - 2.0 * half * half),
            ]);
        }
        Some(Self {
            seed: seed(layer, 0),
            filter: Filter::band(p[0], 0.8, rate),
            bloom: 0.34,
            bloom_step: decay_step(24.0, rate),
            strike: 0.015 * p[3],
            strike_step: decay_step(p[4].min(ms), rate),
        })
    }

    fn sample(&mut self, scratch: &mut [f32]) -> f32 {
        fn ring(modes: &mut [f32]) -> f32 {
            let mut sum = 0.0;
            for [x, y, sin, cos] in modes.as_chunks_mut::<4>().0 {
                let previous = *x;
                sum += previous;
                *x = previous * *cos + *y * *sin;
                *y = *y * *cos - previous * *sin;
            }
            sum
        }

        let Some(modes) = scratch.get_mut(..MODES * 4) else {
            return 0.0;
        };
        let Some((body, shimmer)) = modes.split_at_mut_checked(BODY_MODES * 4) else {
            return 0.0;
        };
        let sample = ring(body)
            + ring(shimmer) * (1.0 - self.bloom)
            + self.filter.sample(signed_noise(&mut self.seed)) * self.strike;
        self.bloom *= self.bloom_step;
        self.strike *= self.strike_step;
        sample
    }
}

#[derive(Clone, Copy)]
struct FmPair {
    step: [f32; 3],
    phase: [f32; 3],
    level: f32,
}

#[derive(Clone, Copy)]
struct Fm {
    pairs: [FmPair; 5],
    filter: Filter,
    high: [Filter; 2],
    write: usize,
    residual: f32,
    depth: f32,
    decay: f32,
}

impl Fm {
    fn new(p: &[f32; 6], rate: u32, scratch: &mut [f32]) -> Option<Self> {
        let cutoff = (18_000.0 / (rate * 2) as f32).min(0.225);
        let (taps, history) = scratch.split_first_chunk_mut::<FIR_TAPS>()?;
        let history = history.first_chunk_mut::<FIR_TAPS>()?;
        history.fill(0.0);
        let mut sum = 0.0;
        for (i, tap) in taps.iter_mut().enumerate() {
            let offset = i as f32 - (FIR_TAPS / 2) as f32;
            let sinc = if offset == 0.0 {
                2.0 * cutoff
            } else {
                sine(cutoff * offset + 4.0) / (PI * offset)
            };
            let window_phase = i as f32 / (FIR_TAPS - 1) as f32;
            *tap = sinc
                * (0.42 - 0.5 * sine(window_phase + 0.25) + 0.08 * sine(2.0 * window_phase + 0.25));
            sum += *tap;
        }
        for tap in taps {
            *tap /= sum;
        }
        let step = p[0] / (rate * 2) as f32;
        let constants = [
            (1.0, 1.0, 0.26),
            (1.37, 1.19, 0.23),
            (1.81, 0.83, 0.2),
            (2.11, 1.49, 0.17),
            (2.49, 1.07, 0.14),
        ];
        let cutoff = (p[4] * 0.77).max(3900.0);
        Some(Self {
            pairs: core::array::from_fn(|i| {
                let (carrier, modulator, level) = constants[i];
                let phase = i as f32 * (1.62 / core::f32::consts::TAU);
                FmPair {
                    step: [
                        carrier * step,
                        p[1] * modulator * step,
                        (1.83 + modulator * 0.47) * step,
                    ],
                    phase: [0.0, phase, phase],
                    level,
                }
            }),
            filter: Filter::band(p[4], 0.8, rate),
            high: [
                Filter::high(cutoff, 0.541196, rate),
                Filter::high(cutoff, 1.306563, rate),
            ],
            write: 0,
            residual: p[2] * (0.52 / core::f32::consts::TAU),
            depth: p[2] * (0.48 / core::f32::consts::TAU),
            decay: decay_step(p[3], rate),
        })
    }

    fn sample(&mut self, scratch: &mut [f32]) -> f32 {
        let Some((taps, rest)) = scratch.split_first_chunk_mut::<FIR_TAPS>() else {
            return 0.0;
        };
        let Some(history) = rest.first_chunk_mut::<FIR_TAPS>() else {
            return 0.0;
        };
        let index = self.depth + self.residual;
        self.residual *= self.decay;
        for _ in 0..2 {
            let mut sample = 0.0;
            for pair in &mut self.pairs {
                let [carrier, modulator, skew] = pair.phase;
                let modulator =
                    sine(modulator + 1.0 + (0.65 / core::f32::consts::TAU) * sine(skew));
                sample += pair.level * sine(carrier + 1.0 + index * modulator);
                for (phase, step) in pair.phase.iter_mut().zip(pair.step) {
                    *phase = wrap(*phase + step);
                }
            }
            if let Some(previous) = history.get_mut(self.write) {
                *previous = sample;
            }
            self.write = (self.write + 1) % FIR_TAPS;
        }
        let Some((before, after)) = history.split_at_checked(self.write) else {
            return 0.0;
        };
        let delayed = after.iter().chain(before);
        let mut sample = taps
            .iter()
            .zip(delayed)
            .fold(0.0, |sum, (&tap, &past)| sum + tap * past);
        for filter in &mut self.high {
            sample = filter.sample(sample);
        }
        self.filter.sample(sample) * 2.8
    }
}

#[derive(Clone, Copy)]
struct Delay {
    offset: usize,
    len: usize,
    head: usize,
    feedback: f32,
    weight: f32,
    low: f32,
}

#[derive(Clone, Copy)]
struct Comb {
    seed: u32,
    strike_filter: Filter,
    filter: Filter,
    delays: [Delay; 5],
    strike: f32,
    strike_step: f32,
    low_step: f32,
    damping: f32,
}

impl Comb {
    fn new(p: &[f32; 6], rate: u32, layer: usize, ms: f32, scratch: &mut [f32]) -> Option<Self> {
        let mut offset = 0;
        let delays = core::array::from_fn(|i| {
            let delay_ms = p[0] * (1.0 + (DELAY_RATIOS[i] - 1.0) * p[1] * 0.01);
            let len = ((delay_ms * rate as f32 * 0.001 + 0.5) as usize).max(1);
            let feedback =
                exp2(-2.0 * LN_10 * LOG2_E * len as f32 * 1000.0 / (rate as f32 * ms * 2.4))
                    .min(0.998);
            let delay = Delay {
                offset,
                len,
                head: 0,
                feedback,
                weight: [1.0, -0.87, 0.78, -0.69, 0.61][i],
                low: 0.0,
            };
            offset += len;
            delay
        });
        scratch.get_mut(..offset)?.fill(0.0);
        Some(Self {
            seed: seed(layer, 0),
            strike_filter: Filter::band(p[3], 0.9, rate),
            filter: Filter::band(p[3], 0.65, rate),
            delays,
            strike: 1.0,
            strike_step: decay_step(7.0_f32.min(ms), rate),
            low_step: one_pole_coefficient(4200.0, rate),
            damping: p[2] * 0.01,
        })
    }

    fn sample(&mut self, scratch: &mut [f32]) -> f32 {
        let strike = self.strike_filter.sample(signed_noise(&mut self.seed)) * self.strike;
        self.strike *= self.strike_step;
        let mut echoes = 0.0;
        for delay in &mut self.delays {
            let Some(cell) = scratch.get_mut(delay.offset + delay.head) else {
                return 0.0;
            };
            let echo = *cell;
            delay.low += self.low_step * (echo - delay.low);
            *cell = strike + delay.feedback * (echo + self.damping * (delay.low - echo));
            delay.head += 1;
            if delay.head == delay.len {
                delay.head = 0;
            }
            echoes += echo * delay.weight;
        }
        let output = self.filter.sample(strike * 0.65 + echoes * 0.72) * (1.15 * 1.2);
        let edge = exp2(-2.0 * LOG2_E * output.abs());
        (2.2 * (1.0 - edge) / (1.0 + edge)).copysign(output)
    }
}

#[derive(Clone, Copy)]
enum Engine {
    Noise(Noise),
    Metal(Metal),
    Modal(Modal),
    Fm(Fm),
    Comb(Comb),
}

#[derive(Clone, Copy)]
pub(crate) struct Voice {
    engine: Engine,
    pub(crate) len: usize,
    low: f32,
    low_step: f32,
    envelope: [f32; 2],
    envelope_step: [f32; 2],
    attack_step: f32,
    taper: TailTaper,
}

impl Voice {
    pub(crate) fn new(
        patch: LayerPatch,
        art: Articulation,
        decay_ms: i16,
        rate: u32,
        layer: usize,
        scratch: &mut [f32],
    ) -> Option<Self> {
        let p = &patch.controls;
        let tail = match patch.model {
            Model::Metal | Model::Fm => p[5],
            Model::Comb => p[4],
            _ => p[2],
        };
        let ms = f32::from(decay_ms) * tail * 0.01;
        let frames = (f32::from(decay_ms) * tail * 3.0 + 1000.0) * rate as f32 / 200_000.0;
        let whole = frames as usize;
        let length = whole + usize::from((whole as f32) < frames);
        let len = length.min(art.frames(rate));
        let taper_frames = (len / 66).max(rate as usize / 200).min(len - 1);
        let engine = match patch.model {
            Model::Off => return None,
            Model::Metal => Engine::Metal(Metal::new(p, rate, layer)),
            Model::Modal => Engine::Modal(Modal::new(p, rate, layer, ms, scratch)?),
            Model::Fm => Engine::Fm(Fm::new(p, rate, scratch)?),
            Model::Comb => Engine::Comb(Comb::new(p, rate, layer, ms, scratch)?),
            model => Engine::Noise(Noise::new(model, p, rate, layer)),
        };
        Some(Self {
            engine,
            len,
            low: 0.0,
            low_step: one_pole_coefficient(4800.0, rate),
            envelope: [1.0; 2],
            envelope_step: [
                decay_step(ms, rate),
                decay_step(ms / art.bright_decay_divisor(), rate),
            ],
            attack_step: 1.0 / (rate as f32 * 0.00035),
            taper: TailTaper::new(len - 1 - taper_frames, len - 1),
        })
    }

    pub(crate) fn prepared(&mut self) -> bool {
        match &mut self.engine {
            Engine::Noise(noise) => noise.prepare(),
            _ => true,
        }
    }

    pub(crate) fn render(&mut self, dest: &mut [f32], offset: usize, scratch: &mut [f32]) {
        for (frame, sample) in (offset..).zip(dest) {
            let source = match &mut self.engine {
                Engine::Noise(noise) => noise.sample(),
                Engine::Metal(oscillators) => oscillators.sample(),
                Engine::Modal(cymbal) => cymbal.sample(scratch),
                Engine::Fm(fm) => fm.sample(scratch),
                Engine::Comb(comb) => comb.sample(scratch),
            };
            self.low += self.low_step * (source - self.low);
            let signal = self.low * self.envelope[0] + (source - self.low) * self.envelope[1];
            self.envelope[0] *= self.envelope_step[0];
            self.envelope[1] *= self.envelope_step[1];
            *sample = signal * (frame as f32 * self.attack_step).min(1.0) * self.taper.gain(frame);
        }
    }
}
