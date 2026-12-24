use std::{fs::File, io::Read, path::Path};

pub const BASE: u32 = 0x14_0000;
const END: u32 = 0x1C_0000;
pub const BANK_BYTES: usize = (END - BASE) as usize;
pub const SECTOR: usize = 2048;
const MAX_FILE_BYTES: u64 = 10 * 1024 * 1024;

pub struct Image {
    pub sectors: Vec<(u32, Box<[u8; SECTOR]>)>,
    pub crc: u32,
}

impl Image {
    pub fn load(path: &Path) -> Result<Self, String> {
        let mut text = String::new();
        File::open(path)
            .and_then(|file| file.take(MAX_FILE_BYTES + 1).read_to_string(&mut text))
            .map_err(|error| error.to_string())?;
        if text.len() as u64 > MAX_FILE_BYTES {
            return Err("Intel HEX file exceeds 10 MiB".into());
        }
        Self::parse(text.trim_start_matches('\u{feff}'))
    }

    fn parse(text: &str) -> Result<Self, String> {
        let mut bytes = vec![0xFF; BANK_BYTES];
        let mut used = vec![false; BANK_BYTES];
        let mut high = 0;
        let mut eof = false;
        for (index, line) in text.lines().enumerate() {
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            let bad_record = || format!("Invalid Intel HEX record on line {}", index + 1);
            let hex = line.strip_prefix(':').ok_or_else(bad_record)?;
            if eof
                || !hex.bytes().all(|byte| byte.is_ascii_hexdigit())
                || !(10..=520).contains(&hex.len())
                || hex.len() % 2 != 0
            {
                return Err(bad_record());
            }
            let record = (0..hex.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&hex[i..i + 2], 16))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| bad_record())?;
            let count = usize::from(record[0]);
            let pos = u16::from_be_bytes([record[1], record[2]]);
            if record.len() != count + 5 || record.iter().copied().fold(0u8, u8::wrapping_add) != 0
            {
                return Err(bad_record());
            }
            match record[3] {
                0 if usize::from(pos) + count <= 65536 => {
                    for (offset, &value) in record[4..4 + count].iter().enumerate() {
                        let address = u64::from(high) + u64::from(pos) + offset as u64;
                        if !(u64::from(BASE)..u64::from(END)).contains(&address) {
                            return Err(format!(
                                "Address 0x{address:X} is outside the application banks"
                            ));
                        }
                        let offset = address as usize - BASE as usize;
                        if used[offset] {
                            return Err(format!("Overlapping records at 0x{address:X}"));
                        }
                        used[offset] = true;
                        bytes[offset] = value;
                    }
                }
                1 if count == 0 && pos == 0 => eof = true,
                kind @ (2 | 4) if count == 2 && pos == 0 => {
                    high = u32::from(u16::from_be_bytes([record[4], record[5]]))
                        << if kind == 4 { 16 } else { 4 };
                }
                3 | 5 if count == 4 && pos == 0 => {}
                _ => return Err(bad_record()),
            }
        }

        if !eof || !used[..4].iter().all(|&value| value) {
            return Err("Missing Intel HEX EOF or application codestart".into());
        }
        let opcode = u16::from_le_bytes([bytes[0], bytes[1]]);
        let target = ((u32::from(opcode & 63) << 16)
            | u32::from(u16::from_le_bytes([bytes[2], bytes[3]])))
            * 2;
        if opcode & 0xFFC0 != 0x0040 || !(BASE + 4..END).contains(&target) {
            return Err("Invalid application LB entry target".into());
        }
        let offset = (target - BASE) as usize;
        if !used[offset] || !used[offset + 1] || bytes[offset..offset + 2] == [0xFF; 2] {
            return Err("Application LB entry target is missing or blank".into());
        }
        let sectors = bytes
            .as_chunks::<SECTOR>()
            .0
            .iter()
            .enumerate()
            .filter(|(_, block)| block.iter().any(|&byte| byte != 0xFF))
            .map(|(index, block)| (BASE + (index * SECTOR) as u32, Box::new(*block)))
            .collect();
        Ok(Self {
            sectors,
            crc: crc32fast::hash(&bytes),
        })
    }
}

#[cfg(test)]
pub fn test_image() -> Image {
    Image::parse(":020000040014E6\n:0A0000004A000400FFFFFFFF0100AB\n:020800000102F3\n:00000001FF")
        .unwrap()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_sparse_banks_and_rejects_addresses_in_bootloader_bank() {
        let image = test_image();
        assert_eq!(image.sectors.len(), 2);
        assert_eq!(image.sectors[1].0, BASE + SECTOR as u32);
        assert_eq!(&image.sectors[1].1[..3], &[1, 2, 0xFF]);
        let err = Image::parse(":020000040013E7\n:020000000102FB\n:00000001FF")
            .err()
            .unwrap();
        assert!(err.contains("outside the application banks"));
    }
}
