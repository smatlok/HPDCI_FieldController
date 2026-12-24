use crate::field::ModuleId;

pub const MAX_MODULE_CURRENT_A: f64 = 300.0;

#[derive(Clone, Copy)]
pub enum Command {
    On(u16),
    SetCurrent(u16),
    Off,
}

impl Command {
    pub fn label(self) -> &'static str {
        match self {
            Self::On(_) => "On",
            Self::SetCurrent(_) => "Current setpoint",
            Self::Off => "Off",
        }
    }

    pub fn reference(self) -> u16 {
        match self {
            Self::On(value) | Self::SetCurrent(value) => value,
            Self::Off => 0,
        }
    }
}

pub fn reference(total: f64, modules: usize) -> Option<u16> {
    let per_module = total / modules as f64;
    (0.0..=MAX_MODULE_CURRENT_A)
        .contains(&per_module)
        .then(|| (per_module * 10.0).round() as u16)
}

pub fn payload(enabled: bool, reference: u16) -> [u8; 8] {
    let [low, high] = reference.to_le_bytes();
    [u8::from(enabled), low, high, 0, 0, 0, 0, 0]
}

pub struct Request {
    pub members: Vec<ModuleId>,
    pub command: Command,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn encodes_group_reference_at_one_tenth_amp_resolution() {
        let value = reference(1_000.0, 4).unwrap();
        assert_eq!(payload(true, value)[..3], [1, 0xC4, 0x09]);
        assert_eq!(payload(false, 0)[..3], [0, 0, 0]);
        assert!(reference(1_200.1, 4).is_none());
        assert!(reference(f64::NAN, 4).is_none());
        assert!(reference(100.0, 0).is_none());
    }
}
