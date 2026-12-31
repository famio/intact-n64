//! The cartridge: its ROM, and which lock-out chip (CIC) its boot code was made for.

use std::sync::Arc;

use crate::save::Save;

/// The chips differ in the boot code (IPL3) they vouch for and the seed they start it with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cic {
    Nus6101,
    /// By far the most common, called 7101 in PAL cartridges; and what homebrew uses.
    Nus6102,
    Nus6103,
    Nus6105,
    Nus6106,
}

impl Cic {
    /// Told by a CRC-32 of the boot code; an unknown one is taken for the common chip's.
    fn of(boot_code: &[u8]) -> Self {
        match crc32(boot_code) {
            // The second is the PAL chip 7102's.
            0x6170_A4A1 | 0x009E_9EA3 => Self::Nus6101,
            0x0B05_0EE0 => Self::Nus6103,
            0x98BC_2C86 => Self::Nus6105,
            0xACC8_580A => Self::Nus6106,
            _ => Self::Nus6102,
        }
    }

    /// What the chip hands the boot code to check the ROM with.
    pub fn seed(self) -> u8 {
        match self {
            Self::Nus6101 | Self::Nus6102 => 0x3F,
            Self::Nus6103 => 0x78,
            Self::Nus6105 => 0x91,
            Self::Nus6106 => 0x85,
        }
    }
}

fn crc32(bytes: &[u8]) -> u32 {
    !bytes.iter().fold(!0, |crc, &byte| {
        (0..8).fold(crc ^ byte as u32, |crc, _| {
            crc >> 1 ^ if crc & 1 != 0 { 0xEDB8_8320 } else { 0 }
        })
    })
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Television {
    Pal = 0,
    Ntsc = 1,
    /// PAL-M, Brazil's.
    Mpal = 2,
}

/// Whether the save memory has the address, on the cartridge's bus.
pub fn in_save(address: u32) -> bool {
    matches!(address >> 24, 0x08..=0x0F)
}

pub struct Cart {
    /// Big-endian, whichever way round the dump was.
    pub rom: Arc<[u8]>,
    pub cic: Cic,
    pub television: Television,
    pub save: Save,
}

impl Cart {
    /// `None` where the file is no N64 ROM: its first four bytes tell the dump's byte order
    /// (.z64, .v64 or .n64).
    pub fn new(mut rom: Vec<u8>) -> Option<Self> {
        if rom.len() < 0x1000 {
            return None;
        }
        // Whole words only, which every access is made of.
        rom.resize(rom.len().next_multiple_of(4), 0);
        match rom[..4] {
            [0x80, _, _, _] => {}
            [_, 0x80, _, _] => rom.as_chunks_mut::<2>().0.iter_mut().for_each(|pair| pair.swap(0, 1)),
            [_, _, _, 0x80] => rom.as_chunks_mut::<4>().0.iter_mut().for_each(|word| word.reverse()),
            _ => return None,
        }
        let cic = Cic::of(&rom[0x40..0x1000]);
        // The country, the game's last code letter.
        let television = match rom[0x3E] {
            b'D' | b'F' | b'H' | b'I' | b'L' | b'P' | b'S' | b'U' | b'W' | b'X' | b'Y' | b'Z' => {
                Television::Pal
            }
            b'B' => Television::Mpal,
            _ => Television::Ntsc,
        };
        let save = Save::new(&rom[..0x40]);
        Some(Self { rom: rom.into(), cic, television, save })
    }

    /// The same, with nothing saved yet.
    pub fn fresh(&self) -> Self {
        let (cic, television) = (self.cic, self.television);
        Self { rom: self.rom.clone(), cic, television, save: Save::new(&self.rom[..0x40]) }
    }

    /// The word at `at` in the ROM. Past its end the bus still holds the address's low half.
    pub fn word(&self, at: u32) -> u32 {
        let at = at as usize & !3;
        match self.rom.get(at..at + 4) {
            Some(word) => u32::from_be_bytes(word.try_into().unwrap()),
            None => (at as u32 & 0xFFFF) * 0x1_0001,
        }
    }

    /// Byte `n` of what a transfer from `start` on the bus gets.
    pub fn byte(&self, start: u32, n: u32) -> u8 {
        let at = start.wrapping_add(n);
        let saved = if in_save(start) { self.save.read(start, n) } else { None };
        saved.unwrap_or_else(|| (self.on_bus(at & !3) >> ((!at & 3) * 8)) as u8)
    }

    /// The word at an address of the bus, a multiple of four.
    pub fn on_bus(&self, address: u32) -> u32 {
        if in_save(address) {
            let bytes = [0, 1, 2, 3].map(|n| self.save.read(address, n));
            if let [Some(a), Some(b), Some(c), Some(d)] = bytes {
                return u32::from_be_bytes([a, b, c, d]);
            }
        }
        match address >> 24 {
            0x10..=0x1F => self.word(address & 0x0FFF_FFFF),
            // Nothing there: the bus still holds the address's low half.
            _ => (address & 0xFFFC) * 0x1_0001,
        }
    }
}
