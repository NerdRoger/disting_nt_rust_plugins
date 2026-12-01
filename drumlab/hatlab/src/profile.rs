//! Build-only diagnostics for missed trigger and audio deadline investigations.

#[cfg(feature = "profiling")]
use crate::playback::{gate_edge, REARM_VOLTS, TRIGGER_VOLTS};
#[cfg(feature = "profiling")]
use core::sync::atomic::{AtomicU32, Ordering};

#[derive(Clone, Copy, Default)]
pub(crate) struct PlaybackTrace {
    #[cfg(feature = "profiling")]
    pub(crate) clock: u32,
    #[cfg(feature = "profiling")]
    pub(crate) last_closed: Option<u32>,
    #[cfg(feature = "profiling")]
    pub(crate) counts: [u32; 10],
    #[cfg(feature = "profiling")]
    pub(crate) min_spacing: u32,
    #[cfg(feature = "profiling")]
    pub(crate) max_spacing: u32,
    #[cfg(feature = "profiling")]
    pub(crate) missed_reads: u32,
    #[cfg(feature = "profiling")]
    voltage: VoltageProbe,
    #[cfg(feature = "profiling")]
    legacy_closed_high: bool,
}

impl PlaybackTrace {
    #[cfg(feature = "profiling")]
    pub(crate) fn observe_closed_voltage(&mut self, frame: usize, voltage: f32, latched: bool) {
        let legacy_edge = gate_edge(voltage, &mut self.legacy_closed_high, 0.1);
        let current_edge = !latched && voltage >= TRIGGER_VOLTS;
        match (current_edge, legacy_edge) {
            (true, false) => self.counts[8] += 1,
            (false, true) => self.counts[9] += 1,
            _ => {}
        }
        if let Some(last) = self.last_closed {
            let elapsed = self.clock.wrapping_add(frame as u32).wrapping_sub(last);
            self.voltage.sample(elapsed, voltage, latched);
        }
    }

    pub(crate) fn edges(&mut self, _edges: [bool; 2], _frame: usize) {
        #[cfg(feature = "profiling")]
        {
            if _edges[0] {
                self.counts[0] += 1;
                let now = self.clock.wrapping_add(_frame as u32);
                if let Some(previous) = self.last_closed.replace(now) {
                    let elapsed = now.wrapping_sub(previous);
                    self.voltage.edge(elapsed);
                    self.min_spacing = if self.min_spacing == 0 {
                        elapsed
                    } else {
                        self.min_spacing.min(elapsed)
                    };
                    self.max_spacing = self.max_spacing.max(elapsed);
                }
            }
            if _edges[1] {
                self.counts[1] += 1;
                if _edges[0] {
                    self.counts[4] += 1;
                }
            }
        }
    }

    pub(crate) fn accepted(&mut self, _art: crate::Articulation, _silent: bool) {
        #[cfg(feature = "profiling")]
        {
            self.counts[2 + _art as usize] += 1;
            self.counts[5] += u32::from(_silent);
        }
    }

    pub(crate) fn rejected(&mut self, _no_wave: bool) {
        #[cfg(feature = "profiling")]
        {
            self.counts[if _no_wave { 6 } else { 7 }] += 1;
        }
    }

    pub(crate) fn observe_read(&mut self, _ok: bool) {
        #[cfg(feature = "profiling")]
        if !_ok {
            self.missed_reads = self.missed_reads.saturating_add(1);
        }
    }
}

#[cfg(feature = "profiling")]
#[derive(Clone, Copy)]
struct VoltageSamples {
    min: f32,
    max: f32,
    count: u32,
    below_rearm: u32,
    above_trigger: u32,
    latched_high: u32,
}

#[cfg(feature = "profiling")]
impl Default for VoltageSamples {
    fn default() -> Self {
        Self {
            min: f32::INFINITY,
            max: f32::NEG_INFINITY,
            count: 0,
            below_rearm: 0,
            above_trigger: 0,
            latched_high: 0,
        }
    }
}

#[cfg(feature = "profiling")]
#[derive(Clone, Copy)]
struct VoltageInterval {
    measured_spacing: u32,
    predicted_spacing: u32,
    samples: VoltageSamples,
}

#[cfg(feature = "profiling")]
#[derive(Clone, Copy, Default)]
struct VoltageProbe {
    period: u32,
    samples: VoltageSamples,
    normal: Option<VoltageInterval>,
    missing: Option<VoltageInterval>,
}

#[cfg(feature = "profiling")]
impl VoltageProbe {
    #[inline]
    fn sample(&mut self, elapsed: u32, voltage: f32, latched: bool) {
        // At a steady tempo, a quarter-period gate around the expected edge
        // covers onset jitter and captures the entire missing-edge window.
        if self.period != 0
            && elapsed.abs_diff(self.period) <= self.period / 8
            && voltage.is_finite()
        {
            self.samples.count += 1;
            self.samples.min = self.samples.min.min(voltage);
            self.samples.max = self.samples.max.max(voltage);
            self.samples.below_rearm += u32::from(voltage <= REARM_VOLTS);
            self.samples.above_trigger += u32::from(voltage >= TRIGGER_VOLTS);
            self.samples.latched_high += u32::from(latched);
        }
    }

    fn edge(&mut self, elapsed: u32) {
        if self.period == 0 {
            self.period = elapsed;
        } else {
            let interval = VoltageInterval {
                measured_spacing: elapsed,
                predicted_spacing: self.period,
                samples: self.samples,
            };
            if elapsed > self.period.saturating_add(self.period / 2) {
                if self.missing.is_none() {
                    self.missing = Some(interval);
                }
            } else if elapsed.abs_diff(self.period) <= self.period / 4 {
                self.normal = Some(interval);
                // Adapt to gradual drift without treating a skipped beat as a tempo change.
                self.period = self.period - self.period / 8 + elapsed / 8;
            }
        }
        self.samples = VoltageSamples::default();
    }
}

#[cfg(feature = "profiling")]
pub(crate) use enabled::*;

#[cfg(not(feature = "profiling"))]
#[derive(Clone, Copy)]
pub(crate) struct Meter {}

#[cfg(not(feature = "profiling"))]
impl Meter {
    pub(crate) fn initialize(
        destination: &mut distingnt_api::api::plugin::RegionInitializer<'_, Self>,
        _: u32,
    ) {
        distingnt_api::initialize_region!(destination, Meter {});
    }
}

#[cfg(feature = "profiling")]
mod enabled {
    use super::*;
    use distingnt_api::api::plugin::RegionInitializer;

    pub(crate) const STEP: usize = 0;
    pub(crate) const PARAMETER: usize = 1;
    const INTERVAL: usize = 2;
    const FUNCTIONS: [&[u8]; 3] = [
        b"HatLab::step",
        b"HatLab::parameter_changed",
        b"HatLab step-entry interval",
    ];
    const BUILD: u32 = build_id(&[
        include_bytes!("lib.rs"),
        include_bytes!("player.rs"),
        include_bytes!("profile.rs"),
        include_bytes!("render.rs"),
        include_bytes!("voice.rs"),
        include_bytes!("models.rs"),
        include_bytes!("../../layered-drums/playback.rs"),
        include_bytes!("../Cargo.toml"),
    ]);
    static NEXT_INSTANCE: AtomicU32 = AtomicU32::new(0);

    const fn build_id(files: &[&[u8]]) -> u32 {
        let mut hash = 0x811c_9dc5_u32;
        let mut file = 0;
        while file < files.len() {
            let mut byte = 0;
            while byte < files[file].len() {
                hash = (hash ^ files[file][byte] as u32).wrapping_mul(0x0100_0193);
                byte += 1;
            }
            file += 1;
        }
        hash
    }

    #[derive(Clone, Copy)]
    struct Timing {
        count: u32,
        total: u64,
        min: u32,
        max: u32,
        dropped: u32,
    }

    impl Timing {
        const EMPTY: Self = Self {
            count: 0,
            total: 0,
            min: u32::MAX,
            max: 0,
            dropped: 0,
        };

        fn record(&mut self, cycles: u32) {
            if self.count == u32::MAX {
                self.dropped = self.dropped.saturating_add(1);
                return;
            }
            self.count += 1;
            self.total += u64::from(cycles);
            self.min = self.min.min(cycles);
            self.max = self.max.max(cycles);
        }
    }

    #[derive(Clone, Copy)]
    struct Window {
        id: u32,
        start: u64,
        length: u32,
        timing: [Timing; FUNCTIONS.len()],
        trace: PlaybackTrace,
        busy_blocks: u32,
        max_block: u32,
        next: usize,
    }

    #[derive(Clone, Copy)]
    pub(crate) struct Meter {
        instance: u32,
        session: u32,
        frames: u32,
        fraction: u32,
        time: u64,
        id: u32,
        sequence: u32,
        previous_entry: Option<u32>,
        timing: [Timing; FUNCTIONS.len()],
        pub(crate) trace: PlaybackTrace,
        busy_blocks: u32,
        max_block: u32,
        pending: Option<Window>,
    }

    impl Meter {
        pub(crate) fn initialize(destination: &mut RegionInitializer<'_, Self>, session: u32) {
            let instance = NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed);
            distingnt_api::initialize_region!(
                destination,
                Meter {
                    instance: instance & 0x3fff,
                    session: session.rotate_left(7) ^ instance,
                    frames: 0,
                    fraction: 0,
                    time: 0,
                    id: 0,
                    sequence: 0,
                    previous_entry: None,
                    trace: PlaybackTrace::default(),
                    busy_blocks: 0,
                    max_block: 0,
                    pending: None,
                },
                arrays {
                    timing: |_| Timing::EMPTY
                }
            );
        }

        pub(crate) fn record(&mut self, id: usize, cycles: u32) {
            if let Some(timing) = self.timing.get_mut(id) {
                timing.record(cycles);
            }
        }

        pub(crate) fn advance(&mut self, frames: u32, rate: u32, entry: u32, busy: bool) {
            if let Some(previous) = self.previous_entry.replace(entry) {
                self.record(INTERVAL, entry.wrapping_sub(previous));
            }
            self.trace.clock = self.trace.clock.wrapping_add(frames);
            self.busy_blocks += u32::from(busy);
            self.max_block = self.max_block.max(frames);
            self.frames += frames;
            if self.frames < rate || rate == 0 {
                return;
            }
            let millis = (self.frames % rate) * 1000;
            let remainder = (millis % rate) * 1000 + self.fraction;
            let duration =
                (self.frames / rate) * 1_000_000 + (millis / rate) * 1000 + remainder / rate;
            self.fraction = remainder % rate;
            self.frames = 0;
            if self.pending.is_none() {
                self.pending = Some(Window {
                    id: self.id,
                    start: self.time,
                    length: duration,
                    timing: self.timing,
                    trace: self.trace,
                    busy_blocks: self.busy_blocks,
                    max_block: self.max_block,
                    next: 0,
                });
                self.timing = [Timing::EMPTY; FUNCTIONS.len()];
            } else {
                for stat in &mut self.timing {
                    *stat = Timing {
                        dropped: stat.dropped.saturating_add(stat.count),
                        ..Timing::EMPTY
                    };
                }
            }
            self.trace = PlaybackTrace {
                clock: self.trace.clock,
                last_closed: self.trace.last_closed,
                legacy_closed_high: self.trace.legacy_closed_high,
                voltage: VoltageProbe {
                    normal: None,
                    missing: None,
                    ..self.trace.voltage
                },
                ..PlaybackTrace::default()
            };
            self.busy_blocks = 0;
            self.max_block = 0;
            self.time += u64::from(duration);
            self.id = self.id.wrapping_add(1);
        }

        pub(crate) fn packet(&mut self, rate: u32) -> Option<Packet> {
            let window = self.pending.as_mut()?;
            let mut packet = Packet {
                bytes: [0; 111],
                used: 0,
            };
            if window.next == 0 {
                packet.append(&[0xf0, 0x7d, b'H', b'H', b'D', 2]);
                packet.number(self.instance.into(), 2);
                for value in [
                    self.session,
                    BUILD,
                    window.id,
                    rate,
                    window.max_block,
                    window.length,
                    window.trace.min_spacing,
                    window.trace.max_spacing,
                    window.trace.missed_reads,
                    window.busy_blocks,
                ] {
                    packet.number(value.into(), 5);
                }
                for count in window.trace.counts {
                    packet.number(count.into(), 5);
                }
            } else if window.next == 2 + 2 * FUNCTIONS.len() {
                packet.append(&[0xf0, 0x7d, b'H', b'V', b'D', 2]);
                packet.number(self.instance.into(), 2);
                for value in [self.session, BUILD, window.id] {
                    packet.number(value.into(), 5);
                }
                packet.voltage(window.trace.voltage.normal);
                packet.voltage(window.trace.voltage.missing);
            } else {
                let next = window.next - 1;
                let kind = if next == 0 {
                    0
                } else if next <= FUNCTIONS.len() {
                    1
                } else {
                    2
                };
                packet.append(&[0xf0, 0x7d, b'N', b'T', b'P', 1, kind]);
                packet.number(self.instance.into(), 2);
                packet.number(self.session.into(), 5);
                packet.number(self.sequence.into(), 5);
                self.sequence = self.sequence.wrapping_add(1);
                match kind {
                    0 => {
                        packet.number(BUILD.into(), 5);
                        packet.number(rate.into(), 5);
                        packet.number(0, 2); // Host block length can vary.
                        packet.number(0, 5); // Cycle clock not established.
                        packet.number(FUNCTIONS.len() as u64, 2);
                    }
                    1 => {
                        packet.number((next - 1) as u64, 2);
                        packet.append(FUNCTIONS.get(next - 1)?);
                    }
                    _ => {
                        let index = next - 1 - FUNCTIONS.len();
                        let stat = window.timing.get(index)?;
                        packet.number(window.id.into(), 5);
                        packet.number(index as u64, 2);
                        packet.number(window.start, 10);
                        packet.number(window.length.into(), 5);
                        packet.number(stat.count.into(), 5);
                        packet.number(stat.total, 10);
                        packet.number(if stat.count == 0 { 0 } else { stat.min.into() }, 5);
                        packet.number(stat.max.into(), 5);
                        packet.number(stat.dropped.into(), 5);
                    }
                }
            }
            window.next += 1;
            if window.next > 2 + 2 * FUNCTIONS.len() {
                self.pending = None;
            }
            Some(packet)
        }
    }

    pub(crate) struct Packet {
        bytes: [u8; 111],
        used: usize,
    }

    impl Packet {
        pub(crate) fn bytes(&self) -> &[u8] {
            self.bytes.get(..self.used).unwrap_or_default()
        }

        fn append(&mut self, bytes: &[u8]) {
            let end = self.used + bytes.len();
            if let Some(dest) = self.bytes.get_mut(self.used..end) {
                dest.copy_from_slice(bytes);
                self.used = end;
            }
        }

        fn number(&mut self, mut number: u64, width: usize) {
            let end = self.used + width;
            if let Some(dest) = self.bytes.get_mut(self.used..end) {
                for digit in dest {
                    *digit = (number & 127) as u8;
                    number >>= 7;
                }
                self.used = end;
            }
        }

        fn voltage(&mut self, interval: Option<VoltageInterval>) {
            let fields = if let Some(interval) = interval {
                let s = interval.samples;
                let millivolts = |volts: f32| {
                    if s.count == 0 {
                        0
                    } else {
                        (volts * 1000.0) as i16 as u16 as u32
                    }
                };
                [
                    interval.measured_spacing,
                    interval.predicted_spacing,
                    s.count,
                    millivolts(s.min),
                    millivolts(s.max),
                    s.below_rearm,
                    s.above_trigger,
                    s.latched_high,
                ]
            } else {
                [0; 8]
            };
            for value in fields {
                self.number(value.into(), 5);
            }
        }
    }
}
