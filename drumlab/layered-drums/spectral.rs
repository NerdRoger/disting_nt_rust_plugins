use core::f32::consts::{LOG2_10, LOG2_E, TAU};
use distingnt_api::api::math::exp2;

use super::wave_math::{positive_pow, sine};

const SNAP_DELAY_SECONDS: f32 = 0.008;
// Both envelopes are quiet below this power (about -157 dB).
const MIN_POWER: f32 = -26.0;

#[derive(Clone, Copy)]
struct Snap {
    center: f32,
    envelope: f32,
    chirp: f32,
    real_gain: f32,
    quadrature_gain: f32,
}

impl Snap {
    fn new(level: f32, center: f32, bandwidth: f32, dispersion_ms: f32) -> Self {
        let width = center * bandwidth * 0.01;
        let angular_width = TAU * width;
        let dispersion = angular_width * dispersion_ms * 0.001;
        // Inverting the Gaussian band with quadratic phase gives a Gaussian
        // envelope and a quadratic time-domain phase. Evaluate the full band
        // analytically, including the tails beyond the old FFT bin limits.
        let inverse_norm = positive_pow(1.0 + dispersion * dispersion, -0.5);
        let curvature = 0.5 * (angular_width * inverse_norm) * (angular_width * inverse_norm);
        let gain = 0.007 * level;
        // (1 + i*dispersion)^(-1/2) sets the phase and amplitude at the center
        // of the snap. Use its conjugate's imaginary part to weight sine.
        let in_phase = positive_pow(0.5 * inverse_norm * (1.0 + inverse_norm), 0.5);
        let quadrature = 0.5 * (dispersion * inverse_norm) * inverse_norm / in_phase;
        Self {
            center,
            envelope: -curvature * LOG2_E,
            chirp: curvature * dispersion / TAU,
            real_gain: gain * in_phase,
            quadrature_gain: gain * quadrature,
        }
    }

    fn sample(&self, seconds: f32) -> f32 {
        let time = seconds - SNAP_DELAY_SECONDS;
        let power = self.envelope * time * time;
        if power < MIN_POWER {
            return 0.0;
        }
        let turns = time * (self.center + self.chirp * time);
        // The oscillator helper expects nonnegative turns. Keep enough phase
        // precision before the 8 ms center and for the late dispersed snap.
        let phase = turns - turns as i32 as f32 + 1.0;
        let carrier = self.real_gain * sine(phase + 0.25) + self.quadrature_gain * sine(phase);
        carrier * exp2(power)
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SpectralPulse {
    tune: f32,
    bass_envelope: f32,
    snap: Option<Snap>,
}

impl SpectralPulse {
    pub(crate) fn new(
        tune: f32,
        decay_ms: f32,
        snap_level: f32,
        center: f32,
        bandwidth: f32,
        dispersion_ms: f32,
    ) -> Self {
        let decay_seconds = 0.001 * decay_ms;
        Self {
            tune,
            bass_envelope: -2.0 * LOG2_10 / (decay_seconds * decay_seconds),
            snap: (snap_level > 0.0)
                .then(|| Snap::new(snap_level, center, bandwidth, dispersion_ms)),
        }
    }

    pub(crate) fn sample(&self, seconds: f32) -> f32 {
        let power = self.bass_envelope * seconds * seconds;
        let bass = if power >= MIN_POWER {
            0.9 * exp2(power) * sine(self.tune * seconds)
        } else {
            0.0
        };
        bass + self.snap.as_ref().map_or(0.0, |snap| snap.sample(seconds))
    }
}
