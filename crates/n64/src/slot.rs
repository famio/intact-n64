//! What goes in the slot of a controller: a Controller Pak, which is 32 KB of memory for saves,
//! a Rumble Pak, or a Transfer Pak, which holds a Game Boy cartridge.

use intact_state::{snapshot, snapshot_enum};

use crate::save::SaveError;
use crate::transfer::Transfer;

/// What goes into a controller's slot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum Accessory {
    /// Nothing.
    #[default]
    None,
    /// 32 KB of memory for games' saves.
    ControllerPak,
    /// A motor, which [`N64::rumble`](crate::N64::rumble) tells of.
    RumblePak,
    /// A Game Boy cartridge, which [`N64::set_game_pak`](crate::N64::set_game_pak) puts in.
    TransferPak,
}
snapshot_enum!(Accessory { None, ControllerPak, RumblePak, TransferPak });

/// Of a Controller Pak.
const SIZE: usize = 0x8000;
/// Bytes a command moves.
pub const BLOCK: usize = 32;

pub struct Slot {
    accessory: Accessory,
    /// It was put in since the game last asked.
    changed: bool,
    /// The last address did not go with its check bits.
    bad_address: bool,
    /// The Controller Pak's memory, in the slot or not.
    pub memory: Vec<u8>,
    /// Changes with the memory.
    generation: u64,
    /// What a Rumble Pak was last asked with.
    probe: u8,
    pub motor: bool,
    pub transfer: Transfer,
}
snapshot!(Slot {
    accessory: Accessory,
    changed: bool,
    bad_address: bool,
    memory: Vec<u8>,
    probe: u8,
    motor: bool,
    transfer: Transfer,
} skip { generation });

impl Slot {
    /// An empty one; `port` sets its Controller Pak apart from the others.
    pub fn new(port: u8) -> Self {
        Self {
            accessory: Accessory::None,
            changed: false,
            bad_address: false,
            memory: formatted(port + 1),
            generation: 0,
            probe: 0,
            motor: false,
            transfer: Transfer::default(),
        }
    }

    pub fn accessory(&self) -> Accessory {
        self.accessory
    }

    pub fn generation(&self) -> u64 {
        self.generation
    }

    pub fn put(&mut self, accessory: Accessory) {
        if accessory != self.accessory {
            (self.accessory, self.changed) = (accessory, accessory != Accessory::None);
            (self.probe, self.motor) = (0, false);
            self.transfer.unplug();
        }
    }

    pub fn load(&mut self, file: &[u8]) -> Result<(), SaveError> {
        if file.len() != SIZE {
            return Err(SaveError::WrongSize(file.len()));
        }
        self.memory.copy_from_slice(file);
        self.generation += 1;
        self.changed |= self.accessory == Accessory::ControllerPak;
        Ok(())
    }

    /// Goes on from `old`, whose place a state has given it. What is in the slot now stays there.
    pub fn follow(&mut self, old: &mut Self) {
        self.generation = old.generation + (self.memory != old.memory) as u64;
        self.transfer.follow(&mut old.transfer);
        self.put(old.accessory);
    }

    /// Whether a state left it as one can be.
    pub fn sane(&self) -> bool {
        self.memory.len() == SIZE && self.transfer.sane()
    }

    /// The third byte of what a controller says of itself.
    pub fn status(&mut self) -> u8 {
        let there = match self.accessory {
            Accessory::None => 2,
            _ if std::mem::take(&mut self.changed) => 3,
            _ => 1,
        };
        there | (self.bad_address as u8) << 2
    }

    /// The address of a command, without its check bits; whether they are right is kept.
    fn address(&mut self, high: u8, low: u8) -> usize {
        let both = u16::from_be_bytes([high, low]);
        self.bad_address = check(both) != both as u8 & 31;
        both as usize & 0xFFE0
    }

    /// 32 bytes, and their checksum.
    pub fn read(&mut self, high: u8, low: u8) -> Vec<u8> {
        let at = self.address(high, low);
        let mut answer = match self.accessory {
            // The upper address line goes nowhere.
            Accessory::ControllerPak => self.memory[at % SIZE..][..BLOCK].to_vec(),
            Accessory::RumblePak if at >> 13 == 4 && self.probe == 0x80 => vec![0x80; BLOCK],
            Accessory::TransferPak => self.transfer.read(at as u16).to_vec(),
            _ => vec![0; BLOCK],
        };
        answer.push(self.sum(&answer));
        answer
    }

    /// Takes 32 bytes, and says their checksum.
    pub fn write(&mut self, high: u8, low: u8, bytes: &[u8; BLOCK]) -> Vec<u8> {
        let at = self.address(high, low);
        match self.accessory {
            _ if self.bad_address => {}
            Accessory::None => {}
            Accessory::ControllerPak => {
                let there = &mut self.memory[at % SIZE..][..BLOCK];
                self.generation += (*there != *bytes) as u64;
                there.copy_from_slice(bytes);
            }
            Accessory::RumblePak => match at >> 13 {
                4 => self.probe = bytes[BLOCK - 1],
                6 => self.motor = bytes[BLOCK - 1] & 1 != 0,
                _ => {}
            },
            Accessory::TransferPak => self.transfer.write(at as u16, bytes),
        }
        vec![self.sum(bytes)]
    }

    /// The controller turns it round where the slot is empty.
    fn sum(&self, bytes: &[u8]) -> u8 {
        let sum = checksum(bytes);
        if self.accessory == Accessory::None { !sum } else { sum }
    }
}

/// The five check bits of an address.
fn check(address: u16) -> u8 {
    const BITS: [u8; 11] =
        [0x15, 0x1F, 0x0B, 0x16, 0x19, 0x07, 0x0E, 0x1C, 0x0D, 0x1A, 0x01];
    let set = |n: usize| address >> (n + 5) & 1 != 0;
    BITS.iter().enumerate().filter(|&(n, _)| set(n)).fold(0, |check, (_, bits)| check ^ bits)
}

/// CRC-8 with the polynomial 0x85.
fn checksum(bytes: &[u8]) -> u8 {
    bytes.iter().fold(0, |sum, &byte| {
        (0..8).fold(sum ^ byte, |sum, _| sum << 1 ^ if sum & 0x80 != 0 { 0x85 } else { 0 })
    })
}

/// A Controller Pak without any saves, as games expect a new one to be.
fn formatted(serial: u8) -> Vec<u8> {
    let mut memory = vec![0; SIZE];
    // What it is, four times over: its number, one bank of memory, and two checksums.
    let mut label = [0; 32];
    label[23] = serial;
    label[25] = 1;
    label[26] = 1;
    let sum: u16 = label.as_chunks::<2>().0.iter().map(|&pair| u16::from_be_bytes(pair)).sum();
    label[28..30].copy_from_slice(&sum.to_be_bytes());
    label[30..].copy_from_slice(&(0xFFF2 - sum).to_be_bytes());
    for at in [0x20, 0x60, 0x80, 0xC0] {
        memory[at..at + 32].copy_from_slice(&label);
    }
    // The table of pages, twice: the first five are not for saves, and the others are free.
    for table in [0x100, 0x200] {
        for page in 5..128 {
            memory[table + page * 2 + 1] = 3;
        }
        memory[table + 1] = (123 * 3) as u8;
    }
    memory
}

#[cfg(test)]
mod tests {
    use super::*;

    /// With the check bits in place.
    fn address(at: u16) -> [u8; 2] {
        (at | check(at) as u16).to_be_bytes()
    }

    fn read(slot: &mut Slot, at: u16) -> (u8, bool) {
        let [high, low] = address(at);
        let answer = slot.read(high, low);
        let (bytes, sum) = answer.split_at(BLOCK);
        assert!(bytes.iter().all(|byte| *byte == bytes[0]));
        (bytes[0], checksum(bytes) == sum[0])
    }

    fn write(slot: &mut Slot, at: u16, byte: u8) -> bool {
        let [high, low] = address(at);
        slot.write(high, low, &[byte; BLOCK])[0] == checksum(&[byte; BLOCK])
    }

    #[test]
    fn checks_as_a_controller_does() {
        // From libdragon's table.
        let one = |byte: u8| checksum(&[byte]);
        assert_eq!([one(1), one(2), one(0x80)], [0x85, 0x8F, 0x89]);
        assert_eq!([address(0x8000), address(0xC000)], [[0x80, 0x01], [0xC0, 0x1B]]);
    }

    #[test]
    fn games_can_tell_what_is_in_the_slot() {
        let mut slot = Slot::new(0);
        // As games look for a Rumble Pak: what comes back tells it from the other.
        let mut ask = |accessory| {
            slot.put(accessory);
            let first = slot.status();
            let there = write(&mut slot, 0x8000, 0xFE);
            let off = read(&mut slot, 0x8000);
            write(&mut slot, 0x8000, 0x80);
            ([first, slot.status()], there, off, read(&mut slot, 0x8000))
        };
        assert_eq!(ask(Accessory::None), ([2, 2], false, (0, false), (0, false)));
        let pak = ([3, 1], true, (0xFE, true), (0x80, true));
        assert_eq!(ask(Accessory::ControllerPak), pak);
        assert_eq!(ask(Accessory::TransferPak), ([3, 1], true, (0, true), (0, true)));
        assert_eq!(ask(Accessory::RumblePak), ([3, 1], true, (0, true), (0x80, true)));
        write(&mut slot, 0xC000, 1);
        assert!(slot.motor);
        write(&mut slot, 0xC000, 0);
        assert!(!slot.motor);
        // An address with a check bit wrong.
        slot.write(0xC0, 0x1A, &[1; BLOCK]);
        assert_eq!((slot.motor, slot.status()), (false, 5));
        assert!(read(&mut slot, 0).1);
        assert_eq!(slot.status(), 1);
        slot.put(Accessory::TransferPak);
        write(&mut slot, 0x8000, 0x84);
        assert_eq!(read(&mut slot, 0x8000), (0x84, true));
        // Out of the controller, it has no power.
        slot.put(Accessory::None);
        slot.put(Accessory::TransferPak);
        assert_eq!(read(&mut slot, 0x8000), (0, true));
    }

    #[test]
    fn a_new_controller_pak_is_formatted() {
        let slot = Slot::new(2);
        let half = |at: usize| u16::from_be_bytes([slot.memory[at], slot.memory[at + 1]]);
        for label in [0x20, 0x60, 0x80, 0xC0] {
            let sum = (0..14).fold(0_u16, |sum, n| sum.wrapping_add(half(label + n * 2)));
            assert_eq!((half(label + 28), half(label + 30)), (sum, 0xFFF2 - sum));
        }
        for table in [0x100, 0x200] {
            let sum = slot.memory[table + 10..table + 256].iter().map(|&n| n as u32).sum::<u32>();
            assert_eq!(slot.memory[table + 1], sum as u8);
        }
    }

    #[test]
    fn a_controller_pak_keeps_what_it_is_given() {
        let mut slot = Slot::new(0);
        slot.put(Accessory::ControllerPak);
        let before = slot.generation();
        write(&mut slot, 0x7FE0, 7);
        assert_eq!(slot.generation(), before + 1);
        write(&mut slot, 0x7FE0, 7);
        assert_eq!(slot.generation(), before + 1);
        assert_eq!(slot.memory[SIZE - BLOCK..], [7; BLOCK]);
        let file = slot.memory.clone();
        let mut other = Slot::new(1);
        assert_eq!(other.load(&file[1..]), Err(SaveError::WrongSize(SIZE - 1)));
        other.load(&file).unwrap();
        other.put(Accessory::ControllerPak);
        assert_eq!(read(&mut other, 0x7FE0), (7, true));
        // A Rumble Pak just put in stays that.
        other.put(Accessory::RumblePak);
        other.load(&file).unwrap();
        assert_eq!(other.status(), 3);
    }
}
