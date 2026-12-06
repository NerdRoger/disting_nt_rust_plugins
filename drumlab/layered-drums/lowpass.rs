use super::wave_math::sine;

#[derive(Clone, Copy)]
pub(crate) struct Lowpass {
    b0: f32,
    b1: f32,
    a1: f32,
    a2: f32,
    z1: f32,
    z2: f32,
}

impl Lowpass {
    pub(crate) fn new(cycles: f32) -> Self {
        let k = sine(cycles * 0.5) / sine(0.25 + cycles * 0.5);
        let squared = k * k;
        let root_two_k = core::f32::consts::SQRT_2 * k;
        let norm = (1.0 + root_two_k + squared).recip();
        let b0 = squared * norm;
        Self {
            b0,
            b1: 2.0 * b0,
            a1: 2.0 * (squared - 1.0) * norm,
            a2: (1.0 - root_two_k + squared) * norm,
            z1: 0.0,
            z2: 0.0,
        }
    }

    pub(crate) fn apply(&mut self, samples: &mut [f32], gain: f32) -> f32 {
        let mut peak = 0.0_f32;
        for sample in samples {
            let output = *sample * self.b0 + self.z1;
            self.z1 = *sample * self.b1 - output * self.a1 + self.z2;
            self.z2 = *sample * self.b0 - output * self.a2;
            let scaled = output * gain;
            *sample = scaled;
            peak = peak.max(scaled.abs());
        }
        peak
    }
}
