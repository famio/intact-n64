//! The memory a cartridge keeps its saves in: an EEPROM beside the controllers, or SRAM or flash
//! on the cartridge's bus. No header says which one there is, so the game shows it by what it
//! asks for. And the clock the same battery runs, if there is one.

use intact_state::{snapshot, snapshot_enum};

use crate::clock::Clock;

/// What a cartridge keeps its save in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveKind {
    /// None seen so far.
    #[default]
    None,
    /// 512 bytes, or 2 KB.
    Eeprom,
    /// 32 KB, or three times or four times that.
    Sram,
    /// 128 KB.
    Flash,
}
snapshot_enum!(SaveKind { None, Eeprom, Sram, Flash });

/// Why a save was refused. The game keeps what it had.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SaveError {
    /// No cartridge's memory, or no Controller Pak, has this many bytes.
    WrongSize(usize),
}

impl std::fmt::Display for SaveError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::WrongSize(bytes) => write!(f, "no save has {bytes} bytes"),
        }
    }
}

impl std::error::Error for SaveError {}

const SMALL: usize = 0x200;
const LARGE: usize = 0x800;
const BANK: usize = 0x8000;
const FLASH: usize = 0x2_0000;

/// The games with 2 KB of EEPROM, by the two letters in the middle of their code: they ask how
/// large it is, and do not save on the common one.
const LARGE_EEPROMS: [&[u8; 2]; 18] = [
    b"3D", // Doraemon 3
    b"B7", // Banjo-Tooie
    b"CW", // Cruis'n World
    b"CZ", // Custom Robo V2
    b"D2", // Doraemon 2
    b"DO", // Donkey Kong 64
    b"EP", // Star Wars Episode I: Racer
    b"EV", // Neon Genesis Evangelion
    b"F2", // F-1 World Grand Prix II
    b"FU", // Conker's Bad Fur Day
    b"M8", // Mario Tennis
    b"MV", // Mario Party 3
    b"MX", // Excitebike 64
    b"NB", // Kobe Bryant in NBA Courtside
    b"PD", // Perfect Dark
    b"RZ", // Ridge Racer 64
    b"UB", // PD Ultraman Battle Collection 64
    b"YS", // Yoshi's Story
];

/// The one game with a clock, Animal Forest, which has flash beside it.
const WITH_CLOCK: &[u8; 2] = b"AF";

/// What the flash shows on the bus.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Shows {
    #[default]
    Data,
    Id,
    Status,
    /// The buffer for a page to be written.
    Page,
}
snapshot_enum!(Shows { Data, Id, Status, Page });

/// An MX29L1100. Both the early games, which know nothing else, and the later ones, which ask,
/// get on with one that takes addresses in units of two bytes.
const FLASH_ID: u64 = 0x1111_8001_00C2_001E;
const PROGRAMMED: u32 = 4;
const ERASED: u32 = 8;
/// What it erases at a time.
const SECTOR: usize = 0x4000;

pub struct Save {
    kind: SaveKind,
    pub data: Vec<u8>,
    pub clock: Option<Clock>,
    /// Whether there is anything in it: written by the game, or from a file.
    used: bool,
    /// Whether the game's EEPROM is the larger one.
    large: bool,
    /// The kind is only what a save file's size says, until the game shows it: by an EEPROM write,
    /// a transfer to SRAM or a command to flash. What it reads until then is the file as it is.
    guessed: bool,
    /// The kind is what the header of a homebrew ROM says, and the size with it.
    declared: bool,
    /// Changes with the data.
    generation: u64,

    shows: Shows,
    status: u32,
    page: [u8; 128],
    /// What the next erase is of.
    erase_from: u32,
    erase_size: u32,
}
snapshot!(Save {
    kind: SaveKind,
    data: Vec<u8>,
    clock: Option<Clock>,
    used: bool,
    large: bool,
    guessed: bool,
    shows: Shows,
    status: u32,
    page: [u8; 128],
    erase_from: u32,
    erase_size: u32,
} skip { declared, generation });

impl Save {
    /// For a ROM with this header.
    pub fn new(header: &[u8]) -> Self {
        let mut save = Self {
            kind: SaveKind::None,
            data: Vec::new(),
            clock: (header[0x3C..0x3E] == *WITH_CLOCK).then(Clock::default),
            used: false,
            large: LARGE_EEPROMS.iter().any(|code| header[0x3C..0x3E] == code[..]),
            guessed: false,
            declared: false,
            generation: 0,
            shows: Shows::Data,
            status: 0,
            page: [0xFF; 128],
            erase_from: 0,
            erase_size: 0,
        };
        // Homebrew says it where a game has its code and version.
        if header[0x3C..0x3E] == *b"ED" {
            save.declared = true;
            save.clock = (header[0x3F] & 1 != 0).then(Clock::default);
            let (kind, size) = match header[0x3F] >> 4 {
                1 => (SaveKind::Eeprom, SMALL),
                2 => (SaveKind::Eeprom, LARGE),
                3 => (SaveKind::Sram, BANK),
                4 => (SaveKind::Sram, 3 * BANK),
                5 => (SaveKind::Flash, FLASH),
                6 => (SaveKind::Sram, 4 * BANK),
                _ => (SaveKind::None, 0),
            };
            save.large = size == LARGE;
            save.become_a(kind, size);
        }
        save
    }

    /// One like this with nothing in it, for a state to fill.
    pub fn empty(&self) -> Self {
        Self {
            kind: SaveKind::None,
            data: Vec::new(),
            clock: self.clock.as_ref().map(|_| Clock::default()),
            used: false,
            large: self.large,
            guessed: false,
            declared: self.declared,
            generation: self.generation,
            shows: Shows::Data,
            status: 0,
            page: [0xFF; 128],
            erase_from: 0,
            erase_size: 0,
        }
    }

    fn become_a(&mut self, kind: SaveKind, size: usize) {
        self.kind = kind;
        self.data = vec![if kind == SaveKind::Sram { 0 } else { 0xFF }; size];
    }

    /// Whether the game has yet to show what kind it is.
    fn open(&self) -> bool {
        (self.kind == SaveKind::None || self.guessed) && !self.declared
    }

    /// The game has shown the kind. If a file was taken for another one, its bytes stay as far as
    /// they go.
    fn settle(&mut self, kind: SaveKind) {
        if self.open() && self.kind != kind {
            let old = std::mem::take(&mut self.data);
            self.become_a(kind, match kind {
                SaveKind::Eeprom if self.large => LARGE,
                SaveKind::Eeprom => SMALL,
                SaveKind::Flash => FLASH,
                _ => BANK,
            });
            let length = old.len().min(self.data.len());
            self.data[..length].copy_from_slice(&old[..length]);
        }
        self.guessed = false;
    }

    pub fn kind(&self) -> SaveKind {
        self.kind
    }

    pub fn generation(&self) -> u64 {
        self.generation + self.clock.as_ref().map_or(0, Clock::generation)
    }

    /// What there is to keep.
    pub fn file(&self) -> Option<&[u8]> {
        self.used.then_some(&self.data[..])
    }

    /// Puts bytes in; the generation tells of any difference.
    fn put(&mut self, at: usize, bytes: &[u8]) {
        let there = &mut self.data[at..at + bytes.len()];
        if !self.used || *there != *bytes {
            there.copy_from_slice(bytes);
            self.used = true;
            self.generation += 1;
        }
    }

    /// Goes on from `old`, whose place a state has given it: the generation tells of any
    /// difference.
    pub fn follow(&mut self, old: &Self) {
        let same = self.used == old.used && self.data == old.data;
        self.generation = old.generation + !same as u64;
        if let (Some(clock), Some(old)) = (&mut self.clock, &old.clock) {
            clock.follow(old);
        }
    }

    /// Whether a state left it as one can be.
    pub fn sane(&self) -> bool {
        let sizes: &[usize] = match self.kind {
            SaveKind::None => &[0],
            SaveKind::Eeprom => &[SMALL, LARGE],
            SaveKind::Sram => &[BANK, 3 * BANK, 4 * BANK],
            SaveKind::Flash => &[FLASH],
        };
        let erased = self.erase_from as u64 + self.erase_size as u64;
        let eeprom = if self.large { LARGE } else { SMALL };
        sizes.contains(&self.data.len())
            && erased <= FLASH as u64
            // Until the game shows what it has, the file is read as an EEPROM's.
            && (!self.guessed || self.data.len() >= eeprom)
            && self.clock.as_ref().is_none_or(Clock::sane)
    }

    /// Takes a save file's bytes; the size tells the kind where the ROM does not.
    pub fn load(&mut self, file: &[u8]) -> Result<(), SaveError> {
        let sized = [
            (SaveKind::Eeprom, SMALL),
            (SaveKind::Eeprom, LARGE),
            (SaveKind::Sram, BANK),
            (SaveKind::Sram, 3 * BANK),
            (SaveKind::Flash, FLASH),
        ];
        let (mut kind, mut size) = sized
            .into_iter()
            .find(|&(_, size)| size == file.len())
            .ok_or(SaveError::WrongSize(file.len()))?;
        let known = self.kind != SaveKind::None && !self.open();
        if known {
            (kind, size) = (self.kind, self.data.len());
        } else if kind == SaveKind::Eeprom {
            // Many programs write 2 KB for either, with nothing in the rest.
            let rest = file.get(SMALL..).unwrap_or_default();
            self.large |= rest.iter().any(|&byte| byte != rest[0]);
            size = if self.large { LARGE } else { SMALL };
        }
        self.become_a(kind, size);
        let length = file.len().min(size);
        self.data[..length].copy_from_slice(&file[..length]);
        self.guessed = !known;
        self.used = true;
        self.generation += 1;
        Ok(())
    }

    /// The EEPROM's or the clock's answer to a command on the controllers' bus; `None` if there is
    /// none, or it does not know it.
    pub fn answer(&mut self, command: &[u8]) -> Option<Vec<u8>> {
        if let [6..=8, ..] = command {
            return self.clock.as_mut()?.answer(command);
        }
        if self.open() {
            // Without a sign of another kind, it says what it would be.
            match *command {
                [4, block, ..] if self.guessed => {
                    let at = block as usize % if self.large { 256 } else { 64 } * 8;
                    return Some(self.data[at..at + 8].to_vec());
                }
                [4 | 5, _, ..] => self.settle(SaveKind::Eeprom),
                // The game with a clock has no EEPROM.
                _ if self.clock.is_some() => return None,
                _ => return self.identify(command),
            }
        }
        if self.kind != SaveKind::Eeprom {
            return None;
        }
        // The smaller one has 6 bits of address.
        let at = |block: u8| (block as usize * 8) & (self.data.len() - 1);
        match *command {
            [4, block, ..] => Some(self.data[at(block)..][..8].to_vec()),
            [5, block, ref bytes @ ..] if bytes.len() >= 8 => {
                self.put(at(block), &bytes[..8]);
                // Through at once, where a console takes some milliseconds.
                Some(vec![0])
            }
            _ => self.identify(command),
        }
    }

    fn identify(&self, command: &[u8]) -> Option<Vec<u8>> {
        let size = if self.large { 0xC0 } else { 0x80 };
        matches!(command, [0 | 0xFF, ..]).then(|| vec![0, size, 0])
    }

    /// Where an address on the bus is in the SRAM: every 256 KB there is another 32, unless a ROM
    /// has declared all of them in a row.
    fn place(&self, address: u32) -> Option<usize> {
        let address = address as usize;
        let at = if self.data.len() == 4 * BANK {
            address & (4 * BANK - 1)
        } else {
            (address >> 18 & 3) * BANK + address % BANK
        };
        (at < self.data.len()).then_some(at)
    }

    /// Readies it for a transfer at `address`, which only a game with a chip there asks for; one
    /// with flash gives that a command first.
    pub fn transfer(&mut self, address: u32, to_cart: bool) {
        if to_cart || !self.guessed {
            self.settle(SaveKind::Sram);
        }
        // Three banks, which one game has.
        let more = self.kind == SaveKind::Sram && self.data.len() == BANK && !self.declared;
        if more && to_cart && matches!(address >> 18 & 3, 1 | 2) {
            self.data.resize(3 * BANK, 0);
        }
    }

    /// Byte `n` of what is read from `address` on, if anything answers.
    pub fn read(&self, address: u32, n: u32) -> Option<u8> {
        match self.kind {
            SaveKind::Eeprom | SaveKind::Flash if self.guessed => {
                self.data.get(address.wrapping_add(n) as usize % BANK).copied()
            }
            SaveKind::Sram => self.place(address.wrapping_add(n)).map(|at| self.data[at]),
            SaveKind::Flash => Some(match self.shows {
                Shows::Data => {
                    self.data[((address as usize & 0xFFFF) * 2 + n as usize) % FLASH]
                }
                Shows::Id => FLASH_ID.to_be_bytes()[n as usize % 8],
                Shows::Status => (0x1111_8000 | self.status).to_be_bytes()[n as usize % 4],
                Shows::Page => 0xFF,
            }),
            _ => None,
        }
    }

    /// Takes byte `n` of a transfer to `address`.
    pub fn write(&mut self, address: u32, n: u32, byte: u8) {
        let at = address.wrapping_add(n);
        match self.kind {
            SaveKind::Sram => {
                if let Some(at) = self.place(at) {
                    self.put(at, &[byte]);
                }
            }
            SaveKind::Flash if self.shows == Shows::Page => self.page[at as usize % 128] = byte,
            _ => {}
        }
    }

    /// Takes a word the CPU stores.
    pub fn write_word(&mut self, address: u32, value: u32) {
        let command = address & 0x1_0000 != 0;
        if command && matches!(value >> 24, 0xF0 | 0xE1 | 0xD2 | 0x3C | 0x4B | 0x78 | 0xB4 | 0xA5) {
            self.settle(SaveKind::Flash);
        }
        match self.kind {
            SaveKind::Flash if command => self.command(value),
            SaveKind::Flash => self.status = 0,
            _ => {
                for (n, byte) in value.to_be_bytes().into_iter().enumerate() {
                    self.write(address, n as u32, byte);
                }
            }
        }
    }

    /// The flash is through with everything at once, where a console takes milliseconds.
    fn command(&mut self, value: u32) {
        let page = (value as usize & 0x3FF) * 128;
        match value >> 24 {
            0xF0 => self.shows = Shows::Data,
            0xE1 => self.shows = Shows::Id,
            0xD2 => self.shows = Shows::Status,
            0x3C => (self.erase_from, self.erase_size) = (0, FLASH as u32),
            0x4B => {
                (self.erase_from, self.erase_size) =
                    ((page / SECTOR * SECTOR) as u32, SECTOR as u32);
            }
            0x78 => {
                let size = std::mem::take(&mut self.erase_size) as usize;
                self.put(self.erase_from as usize, &vec![0xFF; size]);
                (self.status, self.shows) = (ERASED, Shows::Status);
            }
            0xB4 => (self.page, self.shows) = ([0xFF; 128], Shows::Page),
            0xA5 => {
                // Only an erase makes ones.
                let new: [u8; 128] = std::array::from_fn(|n| self.data[page + n] & self.page[n]);
                self.put(page, &new);
                (self.status, self.shows) = (PROGRAMMED, Shows::Status);
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::N64;
    use crate::tests::{cartridge, frame};

    /// Runs a transfer of a cartridge with this code and version.
    fn console(code: &[u8; 4]) -> N64 {
        let mut rom = cartridge(&crate::tests::STOP);
        rom[0x3B..0x3F].copy_from_slice(code);
        N64::new(rom).unwrap()
    }

    fn copy(n64: &mut N64, cart: u32, ram: u32, length: u32, to_cart: bool) {
        let register = if to_cart { 8 } else { 12 };
        for (at, value) in [(0, ram), (4, cart), (register, length - 1)] {
            n64.bus.write_word(0x0460_0000 + at, value);
        }
        frame(n64);
        frame(n64);
    }

    fn put(n64: &mut N64, bytes: impl Iterator<Item = u8>) {
        for (n, byte) in bytes.enumerate() {
            n64.bus.ram.write(0x1_0000 + n, [byte]);
        }
    }

    fn got(n64: &N64, length: usize) -> Vec<u8> {
        (0..length).flat_map(|n| n64.bus.ram.peek::<1>(0x2_0000 + n)).collect()
    }

    /// Has the PIF send a command to the cartridge, and gives the answer with its length before.
    fn send(n64: &mut N64, command: &[u8], receive: u8) -> Vec<u8> {
        let mut bytes = [0_u8; 64];
        bytes[4..6].copy_from_slice(&[command.len() as u8, receive]);
        bytes[6..][..command.len()].copy_from_slice(command);
        bytes[6 + command.len() + receive as usize] = 0xFE;
        bytes[63] = 1;
        put(n64, bytes.into_iter());
        for (at, value) in [(0, 0x1_0000), (0x10, 0), (0, 0x2_0000), (4, 0)] {
            n64.bus.write_word(0x0480_0000 + at, value);
            frame(n64);
        }
        let all = got(n64, 64);
        let mut answer = vec![all[5]];
        answer.extend(&all[6 + command.len()..][..receive as usize]);
        answer
    }

    #[test]
    fn an_eeprom_keeps_blocks_of_eight_bytes() {
        let mut n64 = console(b"NSMJ");
        assert_eq!(send(&mut n64, &[0], 3), [3, 0, 0x80, 0]);
        assert_eq!((n64.save_kind(), n64.battery_save()), (SaveKind::None, None));
        assert_eq!(send(&mut n64, &[4, 2], 8)[1..], [0xFF; 8]);
        assert_eq!((n64.save_kind(), n64.battery_save()), (SaveKind::Eeprom, None));
        // The number of a block has six bits here.
        assert_eq!(send(&mut n64, &[5, 0x42, 1, 2, 3, 4, 5, 6, 7, 8], 1), [1, 0]);
        assert_eq!(send(&mut n64, &[4, 2], 8), [8, 1, 2, 3, 4, 5, 6, 7, 8]);
        let file = n64.battery_save().unwrap().to_vec();
        assert_eq!((file.len(), &file[0x10..0x12]), (0x200, &[1, 2][..]));

        let mut other = console(b"NSMJ");
        // As some programs write it.
        let mut padded = file.clone();
        padded.resize(0x800, 0);
        other.load_battery_save(&padded).unwrap();
        assert_eq!(other.battery_save(), Some(&file[..]));
        assert_eq!(send(&mut other, &[4, 2], 8)[1..3], [1, 2]);
    }

    #[test]
    fn some_games_have_the_larger_eeprom() {
        let mut n64 = console(b"NPDE");
        assert_eq!(send(&mut n64, &[0], 3), [3, 0, 0xC0, 0]);
        send(&mut n64, &[5, 0xFF, 1, 2, 3, 4, 5, 6, 7, 8], 1);
        assert_eq!(n64.battery_save().unwrap()[0x7F8..], [1, 2, 3, 4, 5, 6, 7, 8]);
    }

    #[test]
    fn sram_takes_transfers() {
        let mut n64 = console(b"NZLE");
        put(&mut n64, 0..0x40);
        let before = n64.save_generation();
        copy(&mut n64, 0x0800_7FC0, 0x1_0000, 0x40, true);
        assert_ne!(n64.save_generation(), before);
        assert_eq!((n64.save_kind(), n64.battery_save().unwrap().len()), (SaveKind::Sram, BANK));
        copy(&mut n64, 0x0800_7FC0, 0x2_0000, 0x40, false);
        assert_eq!(got(&n64, 0x40), (0..0x40).collect::<Vec<_>>());
        assert_eq!(n64.bus.read_word(0x0800_7FC4), 0x0405_0607);
        // It has none of the controllers' kind beside it.
        assert_eq!(send(&mut n64, &[0], 3)[0], 0x83);
        // The game with three of them.
        copy(&mut n64, 0x0808_0000, 0x1_0000, 0x10, true);
        assert_eq!(n64.battery_save().unwrap().len(), 3 * BANK);
        assert_eq!(n64.battery_save().unwrap()[2 * BANK + 8], n64.bus.ram.peek::<1>(0x1_0008)[0]);
    }

    #[test]
    fn flash_goes_by_pages_and_sectors() {
        let mut n64 = console(b"NZSE");
        let command = |n64: &mut N64, value: u32| {
            n64.bus.write_word(0x0801_0000, value);
            frame(n64);
        };
        command(&mut n64, 0xE100_0000);
        assert_eq!(n64.save_kind(), SaveKind::Flash);
        copy(&mut n64, 0x0800_0000, 0x2_0000, 8, false);
        assert_eq!(got(&n64, 8), FLASH_ID.to_be_bytes());
        let program = |n64: &mut N64, page: u32, bytes: [u8; 2]| {
            put(n64, (0..64).flat_map(|_| bytes));
            command(n64, 0xB400_0000);
            copy(n64, 0x0800_0000, 0x1_0000, 128, true);
            command(n64, 0xA500_0000 | page);
            assert_eq!(n64.bus.read_word(0x0800_0000) & 0xFF, PROGRAMMED);
        };
        program(&mut n64, 0x181, [0xF0, 0x0F]);
        program(&mut n64, 0x181, [0x3C, 0xFF]);
        program(&mut n64, 0x17F, [1, 2]);
        command(&mut n64, 0xF000_0000);
        // Two pages, by an address in units of two bytes.
        copy(&mut n64, 0x0800_0000 + 0x181 * 64, 0x2_0000, 256, false);
        assert_eq!(got(&n64, 2), [0x30, 0x0F]);
        assert_eq!(got(&n64, 256)[128..], [0xFF; 128]);
        // Any page of a sector stands for all of it.
        command(&mut n64, 0x4B00_01F0);
        command(&mut n64, 0x7800_0000);
        assert_eq!(n64.bus.read_word(0x0800_0000) & 0xFF, ERASED);
        n64.bus.write_word(0x0800_0000, 0);
        frame(&mut n64);
        assert_eq!(n64.bus.read_word(0x0800_0000) & 0xFF, 0);
        let file = n64.battery_save().unwrap();
        assert_eq!(file.len(), FLASH);
        assert_eq!((file[0x181 * 128], file[0x17F * 128]), (0xFF, 1));
    }

    #[test]
    fn the_game_knows_better_than_a_file_what_it_has() {
        let file = |size: usize| (0..size).map(|n| (n >> 3) as u8 | 1).collect::<Vec<_>>();
        let sizes = [SMALL, LARGE, BANK, 3 * BANK, FLASH];
        for size in sizes {
            let file = file(size);
            let mut flash = console(b"NZSE");
            flash.load_battery_save(&file).unwrap();
            let before = flash.save_generation();
            flash.bus.write_word(0x0801_0000, 0xF000_0000);
            frame(&mut flash);
            assert_eq!((flash.save_kind(), flash.save_generation()), (SaveKind::Flash, before));
            let data = flash.battery_save().unwrap();
            assert_eq!((data.len(), &data[..size]), (FLASH, &file[..]));

            let mut sram = console(b"NZLE");
            sram.load_battery_save(&file).unwrap();
            copy(&mut sram, 0x0800_0000, 0x2_0000, 0x40, false);
            assert_eq!(got(&sram, 0x40), file[..0x40]);
            // A read alone takes nothing from the file; a write settles it.
            assert_eq!(sram.battery_save(), Some(&file[..]));
            assert_eq!(sram.save_generation(), before);
            copy(&mut sram, 0x0800_0100, 0x2_0000, 0x40, true);
            assert_eq!(sram.save_kind(), SaveKind::Sram);
            let data = sram.battery_save().unwrap();
            assert_eq!((&data[..0x100], &data[0x100..0x140]), (&file[..0x100], &file[..0x40]));

            let mut eeprom = console(b"NPDE");
            eeprom.load_battery_save(&file).unwrap();
            assert_eq!(send(&mut eeprom, &[0], 3), [3, 0, 0xC0, 0]);
            assert_eq!(send(&mut eeprom, &[4, 2], 8)[1..], file[0x10..0x18]);
            assert_eq!(eeprom.battery_save().unwrap().len(), size.max(LARGE));
            send(&mut eeprom, &[5, 0xFF, 1, 2, 3, 4, 5, 6, 7, 8], 1);
            let data = eeprom.battery_save().unwrap();
            assert_eq!((data.len(), &data[..0x100]), (LARGE, &file[..0x100]));
        }
    }

    #[test]
    fn a_clock_answers_beside_the_memory() {
        // Nobody has one in other games.
        let mut n64 = console(b"NZSE");
        assert_eq!(send(&mut n64, &[6], 3), [0x83, 0, 0, 0]);
        assert_eq!((n64.catch_up_clock(1 << 40, 0), n64.clock_save()), (false, None));

        let mut n64 = console(b"NAFJ");
        n64.catch_up_clock(1_798_379_435_000, 1000);
        // It says what it is by a command of its own, and there is no EEPROM.
        assert_eq!(send(&mut n64, &[0], 3)[0], 0x83);
        assert_eq!(send(&mut n64, &[6], 3), [3, 0, 0x10, 0]);
        let shown = [0x50, 0x93, 0x27, 0, 0x12, 0x26, 1, 0];
        assert_eq!(send(&mut n64, &[7, 2], 9)[2..], shown);
        for _ in 0..90 {
            frame(&mut n64);
        }
        let second = send(&mut n64, &[7, 2], 9)[1];
        assert!((0x36..=0x37).contains(&second), "{second:x}");
        // Four times as fast, but for the clock.
        n64.set_clock_speed(4);
        for _ in 0..240 {
            frame(&mut n64);
        }
        let later = send(&mut n64, &[7, 2], 9)[1];
        assert!((1..=2).contains(&(later - second)), "{second:x} {later:x}");
        assert_eq!(n64.clock_save(), None);

        // Setting it is something to save; a state from before takes that back.
        let mut before = Vec::new();
        n64.save_state(&mut before);
        let generation = n64.save_generation();
        assert_eq!(send(&mut n64, &[8, 0, 0, 4, 0, 0, 0, 0, 0, 0], 1), [1, 0x80]);
        assert_eq!(send(&mut n64, &[8, 2, 1, 2, 0x83, 4, 1, 5, 0x20, 1], 1), [1, 0x80]);
        assert_eq!(send(&mut n64, &[7, 2], 9)[1..], [1, 2, 0x83, 4, 1, 5, 0x20, 1, 0x80]);
        let set = n64.save_generation();
        assert_ne!(set, generation);
        let file = n64.clock_save().unwrap();
        let mut after = Vec::new();
        n64.save_state(&mut after);
        n64.load_state(&after).unwrap();
        assert_eq!((n64.save_generation(), n64.clock_save()), (set, Some(file)));
        n64.load_state(&before).unwrap();
        assert_ne!(n64.save_generation(), set);
        assert_eq!((n64.clock_save(), n64.battery_save()), (None, None));
        n64.load_clock_save(&file);
        assert_eq!(n64.clock_save(), Some(file));
    }

    #[test]
    fn homebrew_says_whether_it_has_a_clock() {
        for (kind, clock) in [(0x10, false), (0x11, true), (0x01, true), (0x02, false)] {
            let mut rom = cartridge(&crate::tests::STOP);
            rom[0x3C..0x40].copy_from_slice(&[b'E', b'D', 0, kind]);
            let mut n64 = N64::new(rom).unwrap();
            assert_eq!(send(&mut n64, &[6], 3)[0] == 3, clock);
            assert_eq!(send(&mut n64, &[0], 3)[0] == 3, kind >> 4 == 1);
        }
    }

    #[test]
    fn the_same_again_is_no_change() {
        let mut save = Save::new(&[0; 0x40]);
        let block = |value: u8| [5, 0, value, 0, 0, 0, 0, 0, 0, 0];
        // Even what was there, the first time: the game has saved.
        save.answer(&[5, 0, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF]);
        assert_eq!((save.generation(), save.file().is_some()), (1, true));
        for (value, generation) in [(1, 2), (1, 2), (2, 3)] {
            save.answer(&block(value));
            assert_eq!(save.generation(), generation);
        }
    }

    #[test]
    fn homebrew_says_what_it_has() {
        for (kind, expected, size) in [
            (0x00, SaveKind::None, 0),
            (0x20, SaveKind::Eeprom, LARGE),
            (0x40, SaveKind::Sram, 3 * BANK),
            (0x50, SaveKind::Flash, FLASH),
            (0x60, SaveKind::Sram, 4 * BANK),
        ] {
            let mut rom = cartridge(&crate::tests::STOP);
            rom[0x3C..0x40].copy_from_slice(&[b'E', b'D', 0, kind]);
            let mut n64 = N64::new(rom).unwrap();
            assert_eq!((n64.save_kind(), n64.battery_save()), (expected, None));
            n64 = n64.fresh();
            assert_eq!((n64.save_kind(), n64.battery_save()), (expected, None));
            put(&mut n64, 0..64);
            copy(&mut n64, 0x0801_0000, 0x1_0000, 64, true);
            let eeprom = send(&mut n64, &[0], 3)[0] == 3;
            assert_eq!(eeprom, expected == SaveKind::Eeprom);
            if expected == SaveKind::Sram {
                let at = if size == 4 * BANK { 0x1_0001 } else { 1 };
                let data = n64.battery_save().unwrap();
                assert_eq!((data.len(), data[at]), (size, 1));
            } else {
                assert_eq!((n64.battery_save(), n64.save_kind()), (None, expected));
            }
        }
    }

    #[test]
    fn files_no_chip_holds_are_turned_away() {
        let mut n64 = console(b"NSMJ");
        assert_eq!(n64.load_battery_save(&[]), Err(SaveError::WrongSize(0)));
        for size in [1, BANK - 1, FLASH + 1] {
            assert_eq!(n64.load_battery_save(&vec![0; size]), Err(SaveError::WrongSize(size)));
        }
        for (size, kind) in
            [(LARGE, SaveKind::Eeprom), (BANK, SaveKind::Sram), (FLASH, SaveKind::Flash)]
        {
            let file: Vec<u8> = (0..size).map(|n| n as u8 | 1).collect();
            n64.load_battery_save(&file).unwrap();
            assert_eq!((n64.save_kind(), n64.battery_save()), (kind, Some(&file[..])));
        }
    }
}
