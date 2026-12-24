use std::{
    collections::{BTreeMap, VecDeque},
    time::{Duration, Instant},
};

use super::image::{BANK_BYTES, BASE, SECTOR};

#[derive(Clone, Copy)]
pub struct Frame {
    pub id: u16,
    pub len: u8,
    pub data: [u8; 8],
}

impl Frame {
    pub fn full(id: u16, data: [u8; 8]) -> Self {
        Self { id, len: 8, data }
    }
}

pub trait Bus {
    fn send(&mut self, frame: Frame) -> Result<(), String>;
    fn read(&mut self) -> Result<Option<Frame>, String>;
    fn power(&mut self) {}
    fn data_interval(&self) -> Duration {
        Duration::ZERO
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Adapter {
    Simulation,
    Pcan(u8),
}

impl Adapter {
    pub fn label(self) -> String {
        match self {
            Self::Simulation => "Simulation".into(),
            Self::Pcan(channel) => format!("PCAN-USB {channel}"),
        }
    }

    pub fn open(self, bitrate: Bitrate) -> Result<Box<dyn Bus>, String> {
        match self {
            Self::Simulation => Ok(Box::<Simulation>::default()),
            #[cfg(windows)]
            Self::Pcan(channel) => Ok(Box::new(pcan::Pcan::open(channel, bitrate)?)),
            #[cfg(not(windows))]
            Self::Pcan(_) => {
                let _ = bitrate;
                Err("PCAN-USB in this application requires Windows".into())
            }
        }
    }
}

#[derive(Clone, Copy, Default, PartialEq, Eq)]
pub enum Bitrate {
    K125,
    K250,
    #[default]
    K500,
    M1,
}

impl Bitrate {
    pub const ALL: [Self; 4] = [Self::K125, Self::K250, Self::K500, Self::M1];

    pub fn label(self) -> &'static str {
        match self {
            Self::K125 => "125 kbit/s",
            Self::K250 => "250 kbit/s",
            Self::K500 => "500 kbit/s",
            Self::M1 => "1 Mbit/s",
        }
    }

    #[cfg(windows)]
    fn pcan_value(self) -> u16 {
        match self {
            Self::K125 => 0x031C,
            Self::K250 => 0x011C,
            Self::K500 => 0x001C,
            Self::M1 => 0x0014,
        }
    }
}

pub(super) fn status(rotary: u8, opcode: u8, value: u32, error: u16) -> Frame {
    let mut data = [0; 8];
    data[0] = opcode;
    data[1..5].copy_from_slice(&value.to_le_bytes());
    data[5..7].copy_from_slice(&error.to_le_bytes());
    Frame::full(u16::from(rotary) * 10 + 9, data)
}

#[derive(Default)]
pub struct Simulation {
    modules: BTreeMap<u8, SimModule>,
    replies: VecDeque<Frame>,
}

struct SimModule {
    powered: Instant,
    held: bool,
    started: bool,
    flash: Vec<u8>,
    address: Option<u32>,
    block: Option<Vec<u8>>,
}

impl Simulation {
    pub(super) fn power_module(&mut self, rotary: u8) {
        let module = self.modules.entry(rotary).or_insert_with(|| SimModule {
            powered: Instant::now(),
            held: false,
            started: false,
            flash: vec![0xFF; BANK_BYTES],
            address: None,
            block: None,
        });
        module.powered = Instant::now();
        module.held = false;
        module.started = false;
        module.address = None;
        module.block = None;
        self.replies.push_back(status(rotary, 1, 0, 0x1000));
    }
}

impl Bus for Simulation {
    fn send(&mut self, frame: Frame) -> Result<(), String> {
        let rotary = (frame.id / 10) as u8;
        let Some(module) = self.modules.get_mut(&rotary) else {
            return Ok(());
        };
        if module.started || (!module.held && module.powered.elapsed() >= Duration::from_secs(2)) {
            return Ok(());
        }
        if frame.id % 10 == 3 {
            if let Some(block) = &mut module.block
                && block.len() < SECTOR
            {
                block.extend_from_slice(&frame.data);
            }
            return Ok(());
        }
        let arg = u32::from_le_bytes(frame.data[1..5].try_into().unwrap());
        let (opcode, value, error) = match frame.data[0] {
            1 | 6 => {
                module.held = true;
                (2, 0, 0x1000)
            }
            _ if !module.held => return Ok(()),
            7 => {
                module.flash.fill(0xFF);
                module.address = None;
                module.block = None;
                (7, 0, 0x1000)
            }
            2 if (BASE..BASE + BANK_BYTES as u32).contains(&arg)
                && (arg - BASE).is_multiple_of(SECTOR as u32) =>
            {
                module.address = Some(arg);
                module.block = None;
                (2, arg, 0x1000)
            }
            10 if arg == SECTOR as u32 && module.address.is_some() => {
                module.block = Some(Vec::with_capacity(SECTOR));
                (2, module.address.unwrap(), 0x1000)
            }
            4 => {
                if let (Some(address), Some(block)) = (module.address.take(), module.block.take()) {
                    let offset = (address - BASE) as usize;
                    let destination = &mut module.flash[offset..offset + SECTOR];
                    if block.len() != SECTOR || crc32fast::hash(&block) != arg {
                        (5, address, 0x2500)
                    } else if destination.iter().any(|&byte| byte != 0xFF) {
                        (5, address, 0x2000)
                    } else {
                        destination.copy_from_slice(&block);
                        (4, address, 0x1000)
                    }
                } else {
                    (6, 0, 0x5000)
                }
            }
            5 if module.flash[..2] != [0xFF; 2] => {
                module.started = true;
                (7, BASE, 0x1000)
            }
            5 => (6, BASE, 0x2000),
            0x20 if rotary != 1 && arg <= 5 => {
                let value = match arg {
                    0 => 0x4642011F,
                    1 => 0x01000001,
                    2 => 0x01020304,
                    3 => 2,
                    4 => 10_000 + u32::from(rotary),
                    _ => crc32fast::hash(&module.flash),
                };
                (0x80 + arg as u8, value, 0x1000)
            }
            _ => (6, 0, 0x5000),
        };
        self.replies.push_back(status(rotary, opcode, value, error));
        Ok(())
    }

    fn read(&mut self) -> Result<Option<Frame>, String> {
        Ok(self.replies.pop_front())
    }

    fn power(&mut self) {
        for rotary in 1..=5 {
            self.power_module(rotary);
        }
    }
}

#[cfg(windows)]
mod pcan {
    use std::{mem::MaybeUninit, path::PathBuf, ptr};

    use libloading::os::windows::{
        LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, Library,
    };

    use super::*;

    #[repr(C)]
    struct PcanFrame {
        id: u32,
        message_type: u8,
        len: u8,
        data: [u8; 8],
    }

    type Initialize = unsafe extern "system" fn(u16, u16, u8, u32, u16) -> u32;
    type Uninitialize = unsafe extern "system" fn(u16) -> u32;
    type Read = unsafe extern "system" fn(u16, *mut PcanFrame, *mut std::ffi::c_void) -> u32;
    type Write = unsafe extern "system" fn(u16, *mut PcanFrame) -> u32;

    pub struct Pcan {
        channel: u16,
        read: Read,
        write: Write,
        uninitialize: Uninitialize,
        _library: Library,
    }

    impl Pcan {
        pub fn open(usb: u8, bitrate: Bitrate) -> Result<Self, String> {
            let channel = u16::from(usb) + if usb <= 8 { 0x50 } else { 0x500 };
            let library = (|| unsafe {
                if let Ok(driver) =
                    Library::load_with_flags("PCANBasic.dll", LOAD_LIBRARY_SEARCH_SYSTEM32)
                {
                    return Ok(driver);
                }
                let mut path: PathBuf =
                    std::env::current_exe().map_err(|error| error.to_string())?;
                path.set_file_name("PCANBasic.dll");
                Library::load_with_flags(
                    path,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
                .map_err(|error| format!("Cannot load x64 PCANBasic.dll: {error}"))
            })()?;
            // These declarations match the PCAN-Basic Classic CAN ABI. Keep the
            // library alive until after the initialized channel is released.
            unsafe {
                let initialize: Initialize =
                    *library.get(b"CAN_Initialize\0").map_err(symbol_error)?;
                let uninitialize: Uninitialize =
                    *library.get(b"CAN_Uninitialize\0").map_err(symbol_error)?;
                let read = *library.get(b"CAN_Read\0").map_err(symbol_error)?;
                let write = *library.get(b"CAN_Write\0").map_err(symbol_error)?;
                let result = initialize(channel, bitrate.pcan_value(), 0, 0, 0);
                if result == 0x0200_0000 {
                    // PCAN_ERROR_CAUTION means the channel was opened at a
                    // different bitrate. Release it and require an explicit choice.
                    uninitialize(channel);
                    return Err("PCAN channel opened at a different bitrate".into());
                }
                check(result, "initialize")?;
                Ok(Self {
                    channel,
                    read,
                    write,
                    uninitialize,
                    _library: library,
                })
            }
        }
    }

    fn symbol_error(error: libloading::Error) -> String {
        format!("PCAN-Basic API entry point missing: {error}")
    }

    fn check(code: u32, operation: &str) -> Result<(), String> {
        if code == 0 {
            Ok(())
        } else {
            Err(format!("PCAN {operation} failed (0x{code:X})"))
        }
    }

    impl Bus for Pcan {
        fn send(&mut self, frame: Frame) -> Result<(), String> {
            let mut raw = PcanFrame {
                id: u32::from(frame.id),
                message_type: 0,
                len: frame.len,
                data: frame.data,
            };
            check(unsafe { (self.write)(self.channel, &mut raw) }, "write")
        }

        fn read(&mut self) -> Result<Option<Frame>, String> {
            let mut raw = MaybeUninit::<PcanFrame>::zeroed();
            let code = unsafe { (self.read)(self.channel, raw.as_mut_ptr(), ptr::null_mut()) };
            if code == 0x20 {
                return Ok(None);
            }
            check(code, "read")?;
            let message = unsafe { raw.assume_init() };
            let id = if message.message_type == 0 && message.len <= 8 && message.id <= 0x7FF {
                message.id as u16
            } else {
                u16::MAX
            };
            Ok(Some(Frame {
                id,
                len: message.len,
                data: message.data,
            }))
        }

        fn data_interval(&self) -> Duration {
            Duration::from_micros(500)
        }
    }

    impl Drop for Pcan {
        fn drop(&mut self) {
            unsafe {
                (self.uninitialize)(self.channel);
            }
        }
    }
}
