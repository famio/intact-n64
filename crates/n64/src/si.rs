//! The serial interface: the DMA between RDRAM and the PIF's memory, through which the console
//! talks to its controllers.

use intact_state::snapshot;

use crate::Pad;
use crate::bus::NEVER;
use crate::joybus;
use crate::mi::{Interrupt, Mi};
use crate::rdram::{Rdram, SIZE};
use crate::save::Save;
use crate::slot::Slot;

/// How long the 64 bytes take each way, in CPU cycles: a guess, some 40 and 130 us. What the
/// PIF has to say to the controllers comes on top.
const TO_PIF: u64 = 4_000;
const FROM_PIF: u64 = 12_000;

pub struct Si {
    pub next: u64,
    dram: u32,
    /// The interrupt, as the status register has it.
    raised: bool,
    pif: [u8; 64],
    /// What is in the controller ports.
    pub pads: [Option<Pad>; 4],
    pub slots: [Slot; 4],
}
snapshot!(Si {
    next: u64,
    dram: u32,
    raised: bool,
    pif: [u8; 64],
    slots: [Slot; 4],
} skip { pads });

impl Default for Si {
    fn default() -> Self {
        Self {
            next: NEVER,
            dram: 0,
            raised: false,
            pif: [0; 64],
            pads: [Some(Pad::default()), None, None, None],
            slots: [0, 1, 2, 3].map(Slot::new),
        }
    }
}

impl Si {
    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.dram & !0xFF_FFF8 == 0 && self.slots.iter().all(Slot::sane)
    }

    pub fn read(&self, at: u32) -> u32 {
        match at >> 2 & 7 {
            0 => self.dram,
            6 => (self.next != NEVER) as u32 | (self.raised as u32) << 12,
            _ => 0,
        }
    }

    pub fn write(
        &mut self,
        at: u32,
        value: u32,
        now: u64,
        ram: &mut Rdram,
        save: &mut Save,
        mi: &mut Mi,
    ) {
        let bytes = (0..64).map(|n| (n, self.dram as usize + n));
        match at >> 2 & 7 {
            0 => self.dram = value & 0xFF_FFF8,
            1 => {
                // Reading is what makes the PIF do what it was told.
                let talk = if self.pif[63] & 1 != 0 {
                    joybus::run(&mut self.pif, &self.pads, &mut self.slots, save)
                } else {
                    0
                };
                for (n, to) in bytes {
                    ram.receive(to as u32, [self.pif[n]]);
                }
                self.next = now + FROM_PIF + talk;
            }
            4 => {
                for (n, from) in bytes {
                    self.pif[n] = if from < SIZE { ram.read::<1>(from)[0] } else { 0 };
                }
                self.obey();
                self.next = now + TO_PIF;
            }
            6 => {
                self.raised = false;
                mi.drop(Interrupt::Si);
            }
            _ => {}
        }
    }

    pub fn done(&mut self) {
        self.next = NEVER;
        self.raised = true;
    }

    pub fn pif_word(&self, address: u32) -> u32 {
        let at = address as usize & 0x3C;
        u32::from_be_bytes(self.pif[at..at + 4].try_into().unwrap())
    }

    pub fn write_pif_word(&mut self, address: u32, value: u32) {
        let at = address as usize & 0x3C;
        self.pif[at..at + 4].copy_from_slice(&value.to_be_bytes());
        self.obey();
    }

    /// The last byte is the PIF's orders. All but the controllers' are the boot's: they are
    /// done as soon as they are given.
    fn obey(&mut self) {
        // Asked for the checksum, it says that it is there.
        if self.pif[63] & 0x20 != 0 {
            self.pif[63] = 0x80;
        }
        if self.pif[63] & 0x40 != 0 {
            self.pif = [0; 64];
        }
        self.pif[63] &= !0x1A;
    }
}
