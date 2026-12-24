use crate::field::{Field, Module};

pub const TEMPERATURES: [&str; 3] = ["Primary", "Secondary", "Choke"];

#[derive(Clone, Copy)]
pub enum Status {
    Ok,
    Warning,
    SoftLock,
    HardError,
}

impl Status {
    pub fn label(self) -> &'static str {
        match self {
            Self::Ok => "OK",
            Self::Warning => "Warning",
            Self::SoftLock => "Soft lock",
            Self::HardError => "Hard error",
        }
    }

    pub fn detail(self) -> &'static str {
        match self {
            Self::Ok => "No active error flags",
            Self::Warning => "Simulated derating warning",
            Self::SoftLock => "Simulated keep-alive timeout",
            Self::HardError => "Simulated phase overcurrent",
        }
    }
}

#[derive(Clone, Copy)]
pub struct Reading {
    pub current_a: f64,
    pub input_v: f64,
    pub output_v: f64,
    pub temperature_c: [f64; 3],
    pub status: Status,
}

pub fn output_enabled(field: &Field, module: &Module) -> bool {
    module
        .group()
        .is_some_and(|id| field.groups()[&id].enabled())
        && matches!(status(module), Status::Ok | Status::Warning)
}

fn status(module: &Module) -> Status {
    match module.id % 17 {
        6 => Status::Warning,
        9 => Status::SoftLock,
        11 => Status::HardError,
        _ => Status::Ok,
    }
}

pub fn simulated_reading(field: &Field, module: &Module, time_s: f64) -> Reading {
    let id = f64::from(module.id);
    let setpoint = module
        .group()
        .map_or(0.0, |id| field.groups()[&id].per_module_current_a());
    let current_a = if output_enabled(field, module) {
        setpoint * (0.983 + 0.006 * (time_s * 0.45 + id).sin())
    } else {
        0.0
    };
    Reading {
        current_a,
        input_v: 400.0 + 1.8 * (time_s * 0.17 + id * 0.07).sin(),
        output_v: 49.4 + 0.35 * (time_s * 0.27 + id * 0.08).sin() - (current_a * 0.003).min(1.0),
        temperature_c: std::array::from_fn(|sensor| {
            // Repeatable heat-up traces for trying the RC fit.
            let sensor = sensor as f64;
            let base = 24.0 + id % 9.0 * 0.48 + sensor * 0.75;
            let rise = 24.0 + id % 13.0 * 1.65 + sensor * 5.2;
            let tau = 43.0 + id % 12.0 * 2.8 + sensor * 24.0;
            base + rise * (1.0 - (-time_s / tau).exp()) + 0.05 * (time_s * 0.37 + id + sensor).sin()
        }),
        status: status(module),
    }
}
