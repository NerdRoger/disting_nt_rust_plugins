use super::{render_layer, LayerPatch, Lookup, SpectralPulse};

pub(super) fn spectral_pulse(
    patch: &LayerPatch,
    rate: u32,
    waveform: &mut [f32],
    tables: Option<Lookup<'_>>,
) {
    let [tune, decay_ms, snap_level, center, bandwidth, dispersion_ms, drive, ..] = patch.controls;
    let pulse = SpectralPulse::new(tune, decay_ms, snap_level, center, bandwidth, dispersion_ms);
    let seconds_per_frame = 1.0 / rate as f32;
    render_layer(drive, rate, waveform, tables, |frame| {
        pulse.sample(frame as f32 * seconds_per_frame)
    });
}

#[cfg(test)]
mod tests {
    extern crate std;

    use super::*;
    use crate::Model;
    use std::vec;

    #[test]
    fn spectral_pulse_preserves_web_reference_at_default_and_high_dispersion() {
        for (controls, length, expected) in [
            (
                [54.0, 345.0, 75.0, 720.0, 38.0, 1.2, 2.0, 0.0, 0.0, 0.0],
                25080,
                [
                    0.00018548, 0.25265227, 0.84220802, 0.70889706, 0.38510622, 0.01175425,
                    0.00000507,
                ],
            ),
            (
                [75.0, 850.0, 100.0, 3800.0, 100.0, 20.0, 2.0, 0.0, 0.0, 0.0],
                48000,
                [
                    -0.00048658,
                    0.32360,
                    0.68277412,
                    -0.62236678,
                    -0.00000989,
                    0.45071790,
                    -0.00081573,
                ],
            ),
        ] {
            let patch = LayerPatch {
                model: Model::SpectralPulse,
                controls,
            };
            let mut waveform = vec![0.0; length];
            spectral_pulse(&patch, 48_000, &mut waveform, None);
            for (frame, target) in [1, 37, 237, 1201, 4800, 16183, length - 121]
                .into_iter()
                .zip(expected)
            {
                assert!(
                    (waveform[frame] - target).abs() < 0.0025,
                    "frame {frame}: {} != {target}",
                    waveform[frame]
                );
            }
            assert_eq!(waveform[0], 0.0);
            assert_eq!(waveform[length - 1], 0.0);
        }
    }
}
