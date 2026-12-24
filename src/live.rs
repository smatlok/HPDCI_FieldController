use std::{
    collections::BTreeMap,
    time::{Duration, Instant},
};

use crate::{
    field::{Field, Module, ModuleId},
    telemetry::{self, Status},
};

const MEASUREMENT_TIMEOUT: Duration = Duration::from_secs(1);
const TEMPERATURE_TIMEOUT: Duration = Duration::from_secs(2);

#[derive(Clone, Copy, Default)]
pub struct Values {
    pub electrical: Option<[f64; 3]>,
    pub temperatures: [Option<f64>; 3],
    pub status: Option<Status>,
    pub flags: Option<StatusBits>,
    pub output_on: Option<bool>,
    pub stale: bool,
}

impl Values {
    pub fn simulated(field: &Field, module: &Module, time_s: f64) -> Self {
        let reading = telemetry::simulated_reading(field, module, time_s);
        Self {
            electrical: Some([reading.current_a, reading.input_v, reading.output_v]),
            temperatures: reading.temperature_c.map(Some),
            status: Some(reading.status),
            output_on: Some(telemetry::output_enabled(field, module)),
            ..Self::default()
        }
    }

    pub fn current_a(self) -> Option<f64> {
        self.electrical.map(|[current, _, _]| current)
    }
}

#[derive(Clone, Copy)]
pub struct StatusBits {
    word: u16,
    error_code: u8,
}

impl StatusBits {
    fn summary(self) -> Status {
        match self.word {
            bits if bits & 0x0020 != 0 => Status::HardError,
            bits if bits & 0x0010 != 0 => Status::SoftLock,
            bits if bits & 0xFFCC != 0 || self.error_code != 0 => Status::Warning,
            _ => Status::Ok,
        }
    }

    pub fn describe(self) -> String {
        let names = [
            "Running",
            "Initialized",
            "Derating",
            "Warning",
            "Soft lock",
            "Hard error",
            "Phase overcurrent",
            "Input overvoltage",
            "Input undervoltage",
            "Output overvoltage",
            "Output undervoltage",
            "Output oscillation",
            "Input voltage limit",
            "Output voltage limit",
            "Input current limit",
            "Output current limit",
        ];
        let flags: Vec<_> = names
            .into_iter()
            .enumerate()
            .filter_map(|(bit, name)| (self.word & (1 << bit) != 0).then_some(name))
            .collect();
        let description = if flags.is_empty() {
            "No flags set".into()
        } else {
            flags.join(", ")
        };
        format!(
            "{description}\nStatus 0x{:04X} · Error code 0x{:02X}",
            self.word, self.error_code
        )
    }
}

pub enum Payload {
    Electrical([f64; 3]),
    Status(StatusBits),
    Temperature(usize, f64),
}

pub fn decode(id: u16, len: u8, data: [u8; 8]) -> Option<(ModuleId, Payload)> {
    if id > 2036 {
        return None;
    }
    let signed = |offset| f64::from(i16::from_le_bytes([data[offset], data[offset + 1]]));
    let payload = match (id % 10, len) {
        (4, 8) => Payload::Electrical([signed(6) * 0.1, signed(0) * 0.01, signed(2) * 0.001]),
        (5, 8) => Payload::Status(StatusBits {
            word: u16::from_le_bytes([data[0], data[1]]),
            error_code: data[2],
        }),
        (6, 2) if (1..=3).contains(&data[0]) => {
            Payload::Temperature(usize::from(data[0] - 1), f64::from(data[1]) - 40.0)
        }
        _ => return None,
    };
    Some(((id / 10) as ModuleId, payload))
}

#[derive(Clone, Copy)]
struct Sample<T> {
    value: T,
    received_at: Instant,
}

fn fresh<T: Copy>(sample: Option<Sample<T>>, now: Instant, timeout: Duration) -> Option<T> {
    sample
        .filter(|sample| now.saturating_duration_since(sample.received_at) < timeout)
        .map(|sample| sample.value)
}

#[derive(Default)]
struct Latest {
    electrical: Option<Sample<[f64; 3]>>,
    status: Option<Sample<StatusBits>>,
    temperatures: [Option<Sample<f64>>; 3],
}

#[derive(Default)]
pub struct LiveTelemetry {
    modules: BTreeMap<ModuleId, Latest>,
}

impl LiveTelemetry {
    pub fn insert(&mut self, rotary: ModuleId, payload: Payload, received_at: Instant) {
        let module = self.modules.entry(rotary).or_default();
        match payload {
            Payload::Electrical(value) => module.electrical = Some(Sample { value, received_at }),
            Payload::Status(value) => module.status = Some(Sample { value, received_at }),
            Payload::Temperature(channel, value) => {
                module.temperatures[channel] = Some(Sample { value, received_at })
            }
        }
    }

    pub fn snapshot(&self, now: Instant) -> BTreeMap<ModuleId, Values> {
        self.modules
            .iter()
            .map(|(&id, module)| {
                let electrical = fresh(module.electrical, now, MEASUREMENT_TIMEOUT);
                let flags = fresh(module.status, now, MEASUREMENT_TIMEOUT);
                let temperatures = module
                    .temperatures
                    .map(|sample| fresh(sample, now, TEMPERATURE_TIMEOUT));
                let stale = electrical.is_none()
                    && flags.is_none()
                    && temperatures.iter().all(Option::is_none);
                (
                    id,
                    Values {
                        electrical,
                        temperatures,
                        status: flags.map(StatusBits::summary),
                        flags,
                        // Current firmware leaves Running clear even while the output
                        // is enabled. A clear bit alone cannot establish output state.
                        output_on: flags.and_then(|flags| (flags.word & 1 != 0).then_some(true)),
                        stale,
                    },
                )
            })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_rotary_scaling_and_expires_channels_independently() {
        let mut state = LiveTelemetry::default();
        let start = Instant::now();
        for (id, len, data) in [
            (2034, 8, [0x30, 0x75, 0x50, 0xC3, 0, 0, 0x85, 0xFF]),
            (2035, 8, [0xA0, 0, 2, 0, 0, 0, 0, 0]),
            (2036, 2, [1, 84, 0, 0, 0, 0, 0, 0]),
            (2036, 2, [3, 97, 0, 0, 0, 0, 0, 0]),
        ] {
            let (rotary, payload) = decode(id, len, data).unwrap();
            state.insert(rotary, payload, start);
        }
        let row = state.snapshot(start)[&203];
        let [current, input, output] = row.electrical.unwrap();
        assert!((current + 12.3).abs() < 1e-9);
        assert_eq!(input, 300.0);
        assert!((output + 15.536).abs() < 1e-9);
        assert!(matches!(row.status, Some(Status::HardError)));
        assert_eq!(row.output_on, None);
        assert_eq!(row.temperatures, [Some(44.0), None, Some(57.0)]);
        let later = state.snapshot(start + MEASUREMENT_TIMEOUT)[&203];
        assert!(later.electrical.is_none() && later.flags.is_none());
        assert_eq!(later.temperatures[0], Some(44.0));
        assert!(state.snapshot(start + TEMPERATURE_TIMEOUT)[&203].stale);
        assert!(decode(2044, 8, [0; 8]).is_none());
        assert!(decode(59, 8, [0; 8]).is_none());
        assert!(decode(56, 8, [0; 8]).is_none());
    }
}
