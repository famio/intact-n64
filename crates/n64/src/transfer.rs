//! The Transfer Pak: a slot for a Game Boy cartridge, whose addresses show a quarter at a time.
//!
//! Sources: joeldipops' "TransferPakReference", from watching a real one, and libdragon's tpak.h.

use intact_gb::{GamePak, MapperRegisters};
use intact_state::snapshot;

use crate::slot::BLOCK;

/// The status byte's bits. libdragon has the names of bits 2 and 3 the other way round, but
/// describes them as here.
const ACCESS: u8 = 1;
const RESETTING: u8 = 1 << 2;
const WAS_RESET: u8 = 1 << 3;
const REMOVED: u8 = 1 << 6;
const POWER: u8 = 1 << 7;

#[derive(Default)]
pub struct Transfer {
    power: bool,
    /// The cartridge is out of reset and can be reached.
    access: bool,
    /// The quarter of the cartridge's addresses that shows.
    bank: u8,
    /// `access` changed since the status was last read.
    moved: bool,
    /// The cartridge was taken out since then.
    pulled: bool,
    /// The cartridge the rest is about, or 0, and what its mapper was told.
    identity: u64,
    registers: MapperRegisters,
    /// Left out of states: going back to one takes back nothing the cartridge saved.
    game: Option<Box<GamePak>>,
}
snapshot!(Transfer {
    power: bool,
    access: bool,
    bank: u8,
    moved: bool,
    pulled: bool,
    identity: u64,
    registers: MapperRegisters,
} skip { game });

impl Transfer {
    pub fn game(&self) -> Option<&GamePak> {
        self.game.as_deref()
    }

    pub fn game_mut(&mut self) -> Option<&mut GamePak> {
        self.game.as_deref_mut()
    }

    /// Changes the cartridge under a running game, which can see that.
    pub fn insert(&mut self, game: Option<GamePak>) {
        self.pulled |= self.power && self.game.is_some();
        self.identity = game.as_ref().map_or(0, |game| game.cartridge().identity());
        self.game = game.map(Box::new);
        (self.access, self.moved) = (false, false);
        self.reset();
    }

    /// The pak leaves the controller, with the cartridge in it, or comes into one.
    pub fn unplug(&mut self) {
        (self.power, self.access, self.bank) = (false, false, 0);
        (self.moved, self.pulled) = (false, false);
        self.reset();
    }

    /// Takes the cartridge from `old`, whose place a state has given this.
    pub fn follow(&mut self, old: &mut Self) {
        let identity = std::mem::replace(&mut self.identity, old.identity);
        self.game = old.game.take();
        if identity == old.identity {
            if let Some(game) = &mut self.game {
                game.set_registers(self.registers);
            }
        } else {
            self.pulled |= self.power && identity != 0;
            (self.access, self.moved) = (false, false);
            self.reset();
        }
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.bank <= 3
    }

    fn reset(&mut self) {
        if let Some(game) = &mut self.game {
            game.reset();
        }
        self.note();
    }

    /// Keeps the mapper's registers where a state finds them.
    fn note(&mut self) {
        self.registers = self.game.as_ref().map(|game| game.registers()).unwrap_or_default();
    }

    /// The status byte, which forgets by being read what changed before.
    fn status(&mut self) -> u8 {
        let moved = std::mem::take(&mut self.moved);
        let pulled = std::mem::take(&mut self.pulled);
        // It is read with the power on only.
        let there = self.game.is_some();
        let mut status = 0;
        for (bit, set) in [
            // With no cartridge there is REMOVED alone.
            (POWER, there),
            (ACCESS, there && self.access),
            // On a real one, 0x81 came before 0x8D and 0x89 with access on, and 0x88 before 0x84
            // and 0x80 with it off. That the first of each only came too early, before the change
            // showed, is a guess, and it is left out.
            (RESETTING, there && moved),
            (WAS_RESET, there && self.access),
            // That it shows once more after another cartridge came in is a guess.
            (REMOVED, pulled || !there),
        ] {
            if set {
                status |= bit;
            }
        }
        status
    }

    /// Where the window at 0xC000 is among the cartridge's own addresses.
    fn reached(&self, at: u16) -> u16 {
        (self.bank as u16 & 3) << 14 | at & 0x3FFF
    }

    pub fn read(&mut self, at: u16) -> [u8; BLOCK] {
        if !self.power {
            return [0; BLOCK];
        }
        match at >> 12 {
            8 | 9 => [0x84; BLOCK],
            0xA => [self.bank; BLOCK],
            0xB => [self.status(); BLOCK],
            0xC.. if self.access => {
                let from = self.reached(at);
                let game = self.game.as_ref();
                // Nothing drives the lines of an empty one: a guess.
                std::array::from_fn(|n| game.map_or(0xFF, |game| game.read(from + n as u16)))
            }
            _ => [0; BLOCK],
        }
    }

    pub fn write(&mut self, at: u16, bytes: &[u8; BLOCK]) {
        let last = bytes[BLOCK - 1];
        match at >> 12 {
            8 | 9 => match last {
                0x84 => self.power = true,
                0xFE => self.unplug(),
                _ => {}
            },
            _ if !self.power => {}
            0xA => self.bank = if last < 4 { last } else { 0 },
            0xB => {
                // Only 0 and 1 were tried; that the other bits do not matter is a guess.
                let access = last & ACCESS != 0;
                if access != self.access {
                    (self.access, self.moved) = (access, true);
                    self.reset();
                }
            }
            0xC.. if self.access => {
                let to = self.reached(at);
                if let Some(game) = &mut self.game {
                    for (n, byte) in bytes.iter().enumerate() {
                        game.write(to + n as u16, *byte);
                    }
                }
                self.note();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A cartridge with an MBC5, 32 KB of RAM and four banks that start with `first` and up.
    fn game(first: u8) -> GamePak {
        let mut rom = vec![0; 0x1_0000];
        for bank in 0..4 {
            rom[bank * 0x4000] = first + bank as u8;
        }
        (rom[0x147], rom[0x148], rom[0x149]) = (0x1B, 1, 3);
        rom[0x14D] = rom[0x134..0x14D].iter().fold(0, |sum: u8, b| sum.wrapping_sub(b + 1));
        GamePak::new(intact_gb::Cartridge::new(rom).unwrap()).unwrap()
    }

    fn write(pak: &mut Transfer, at: u16, byte: u8) {
        pak.write(at, &[byte; BLOCK]);
    }

    fn statuses(pak: &mut Transfer) -> [u8; 2] {
        [0; 2].map(|_| pak.read(0xB000)[0])
    }

    fn ready(first: u8) -> Transfer {
        let mut pak = Transfer::default();
        pak.insert(Some(game(first)));
        write(&mut pak, 0x8000, 0x84);
        write(&mut pak, 0xB000, 1);
        statuses(&mut pak);
        pak
    }

    #[test]
    fn a_quarter_of_the_cartridge_shows_at_a_time() {
        let mut pak = ready(0x10);
        assert_eq!(pak.read(0xC000)[0], 0x10);
        // The third bank, and the RAM's second: what comes last of a block counts.
        let mut block = [0; BLOCK];
        block[BLOCK - 1] = 2;
        pak.write(0xE000, &block);
        write(&mut pak, 0xA000, 1);
        assert_eq!((pak.read(0xA000)[0], pak.read(0xC000)[0]), (1, 0x12));
        write(&mut pak, 0xC000, 1);
        write(&mut pak, 0xA000, 0);
        write(&mut pak, 0xC000, 0x0A);
        write(&mut pak, 0xA000, 2);
        let bytes: [u8; BLOCK] = std::array::from_fn(|n| n as u8);
        pak.write(0xE020, &bytes);
        assert_eq!(pak.read(0xE020), bytes);
        assert_eq!(pak.game().unwrap().battery_save().unwrap()[0x2020..0x2040], bytes);
        // Out of reach, and with its banks forgotten.
        write(&mut pak, 0xB000, 0);
        assert_eq!(pak.read(0xE020), [0; BLOCK]);
        write(&mut pak, 0xB000, 1);
        assert_eq!(pak.read(0xE020), [0xFF; BLOCK]);
        write(&mut pak, 0xA000, 4);
        assert_eq!(pak.read(0xA000)[0], 0);
    }

    #[test]
    fn the_status_says_once_what_changed() {
        let mut pak = Transfer::default();
        pak.insert(Some(game(0)));
        assert_eq!(statuses(&mut pak), [0, 0]);
        write(&mut pak, 0x8000, 0x84);
        assert_eq!(statuses(&mut pak), [0x80, 0x80]);
        write(&mut pak, 0xB000, 1);
        assert_eq!(statuses(&mut pak), [0x8D, 0x89]);
        // Access that is on already changes nothing.
        write(&mut pak, 0xB000, 1);
        assert_eq!(statuses(&mut pak), [0x89, 0x89]);
        write(&mut pak, 0xB000, 0);
        assert_eq!(statuses(&mut pak), [0x84, 0x80]);
        // Another cartridge has to be given access anew.
        write(&mut pak, 0xB000, 1);
        pak.insert(Some(game(0x10)));
        assert_eq!(statuses(&mut pak), [0xC0, 0x80]);
        pak.insert(None);
        assert_eq!(statuses(&mut pak), [0x40, 0x40]);
        write(&mut pak, 0xB000, 1);
        assert_eq!(statuses(&mut pak), [0x40, 0x40]);
        write(&mut pak, 0x8000, 0xFE);
        assert_eq!(statuses(&mut pak), [0, 0]);
    }

    #[test]
    fn a_state_has_the_banks_and_not_the_save() {
        use intact_state::{Format, Header};
        let format = Format::new(*b"TRANSFER", 1);
        let mut pak = ready(0);
        write(&mut pak, 0xE000, 3);
        write(&mut pak, 0xC000, 0x0A);
        let mut state = Vec::new();
        format.save(&mut state, Header { model: 0, game: 0 }, true, &pak);
        let back = |old: &mut Transfer| {
            let mut new = Transfer::default();
            format.open(&state, true).unwrap().load(&mut new).unwrap();
            new.follow(old);
            new
        };

        write(&mut pak, 0xA000, 2);
        write(&mut pak, 0xE000, 7);
        write(&mut pak, 0x8000, 0xFE);
        let mut pak = back(&mut pak);
        write(&mut pak, 0xA000, 1);
        assert_eq!(pak.read(0xC000)[0], 3);
        write(&mut pak, 0xA000, 2);
        assert_eq!(pak.read(0xE000)[0], 7);

        // With another in, the game sees that it was changed.
        let mut other = back(&mut ready(0x20));
        assert_eq!(statuses(&mut other), [0xC0, 0x80]);
        write(&mut other, 0xB000, 1);
        write(&mut other, 0xA000, 1);
        assert_eq!(other.read(0xC000)[0], 0x21);
    }
}
