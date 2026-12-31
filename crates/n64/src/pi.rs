//! The peripheral interface: the cartridge's bus, and the DMA between it and RDRAM.

use intact_state::snapshot;

use crate::bus::NEVER;
use crate::cart::{Cart, in_save};
use crate::mi::{Interrupt, Mi};
use crate::rdram::{Rdram, SIZE};

/// How long a word the CPU wrote to the bus stays there, and how long reading one takes, in
/// CPU cycles: within what was measured.
const HELD: u64 = 200;
const READ: u64 = 144;
/// RCP cycles each block of 128 bytes takes to get to RDRAM. The 6105's boot code measures how long
/// its megabyte takes, and by that this is between 24 and 37.
const BLOCK: u64 = 30;

pub struct Pi {
    /// When the DMA in hand is over.
    pub next: u64,
    dram: u32,
    cart: u32,
    /// How many bytes it has to copy, and which way.
    length: u32,
    to_cart: bool,
    /// Whether it was given an order while it was busy.
    refused: bool,
    /// The interrupt, as the status register has it.
    raised: bool,
    /// The timing of the bus's two domains: latency, pulse, page size, release.
    pub domains: [[u32; 4]; 2],
    /// A word the CPU wrote to the bus, which the next read finds there; and until when.
    written: Option<(u32, u64)>,
}
snapshot!(Pi {
    next: u64,
    dram: u32,
    cart: u32,
    length: u32,
    to_cart: bool,
    refused: bool,
    raised: bool,
    domains: [[u32; 4]; 2],
    written: Option<(u32, u64)>,
});

impl Default for Pi {
    fn default() -> Self {
        Self {
            next: NEVER,
            dram: 0,
            cart: 0,
            length: 0,
            to_cart: false,
            refused: false,
            raised: false,
            // As the boot code leaves the first; most cartridges ask for just these.
            domains: [[0x40, 0x12, 7, 3]; 2],
            written: None,
        }
    }
}

/// The bits each part of a domain's timing has.
const DOMAIN: [u32; 4] = [0xFF, 0xFF, 0xF, 3];

impl Pi {
    pub fn read(&self, at: u32, now: u64) -> u32 {
        match at >> 2 & 15 {
            0 => self.dram,
            1 => self.cart,
            2 | 3 => 0x7F,
            4 => {
                let dma = self.next != NEVER;
                let io = self.written.is_some_and(|(_, until)| now < until);
                dma as u32 | (io as u32) << 1 | (self.refused as u32) << 2 | (self.raised as u32) << 3
            }
            n @ 5..=12 => {
                let n = n as usize - 5;
                self.domains[n / 4][n % 4]
            }
            _ => 0,
        }
    }

    pub fn write(
        &mut self,
        at: u32,
        value: u32,
        now: u64,
        mi: &mut Mi,
    ) {
        // Busy, it takes no other orders.
        if self.next != NEVER && at >> 2 & 15 < 4 {
            self.refused = true;
            return;
        }
        match at >> 2 & 15 {
            0 => self.dram = value & 0xFF_FFFE,
            1 => self.cart = value & !1,
            2 => self.start(value & 0xFF_FFFF, true, now),
            3 => self.start(value & 0xFF_FFFF, false, now),
            4 => {
                if value & 1 != 0 {
                    self.next = NEVER;
                    self.refused = false;
                }
                if value & 2 != 0 {
                    self.raised = false;
                    mi.drop(Interrupt::Pi);
                }
            }
            n @ 5..=12 => {
                let n = n as usize - 5;
                self.domains[n / 4][n % 4] = value & DOMAIN[n % 4];
            }
            _ => {}
        }
    }

    /// How long a transfer takes follows from the bus's timing: a wait for each page, a pulse and a
    /// release for each halfword, and each block's way to RDRAM, in RCP cycles, of which two make
    /// three of the CPU's.
    fn start(&mut self, length: u32, to_cart: bool, now: u64) {
        let length = length + 1;
        // Domain 2 has the save memories, and the disk drive.
        let second = matches!(self.cart >> 24, 0x05 | 0x08..=0x0F);
        let [latency, pulse, page, release] = self.domains[second as usize].map(u64::from);
        let halfwords = (length as u64).div_ceil(2);
        let pages = halfwords.div_ceil(2 << page);
        let blocks = halfwords.div_ceil(64);
        let cycles =
            pages * (latency + 1) + halfwords * (pulse + 1 + release + 1) + blocks * BLOCK;
        self.length = length;
        self.to_cart = to_cart;
        self.next = now + cycles * 3 / 2;
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.length <= 0x100_0000
            && self.dram <= 0xFF_FFFF
            && self.domains.iter().all(|domain| {
                domain.iter().zip(DOMAIN).all(|(value, bits)| value & !bits == 0)
            })
    }

    /// Ends the transfer in hand, which is when all of it is copied.
    pub fn done(&mut self, ram: &mut Rdram, cart: &mut Cart) {
        self.next = NEVER;
        self.raised = true;
        if in_save(self.cart) {
            cart.save.transfer(self.cart, self.to_cart);
        }
        if self.to_cart {
            // Only its save memory takes any.
            if in_save(self.cart) {
                for n in 0..self.length {
                    let from = (self.dram + n) as usize;
                    let byte = if from < SIZE { ram.read::<1>(from)[0] } else { 0 };
                    cart.save.write(self.cart, n, byte);
                }
            }
            self.dram = self.dram.wrapping_add((self.length + 7) & !7) & 0xFF_FFFE;
            self.cart = self.cart.wrapping_add((self.length + 1) & !1);
        } else {
            self.copy(ram, cart);
        }
    }

    /// Copies from the cartridge. A destination that is not a multiple of eight loses as many
    /// bytes at the end of the first block of 128.
    fn copy(&mut self, ram: &mut Rdram, cart: &Cart) {
        let off = self.dram & 7;
        // What is left of the block, and of RDRAM's page.
        let block = (128 - off).min(0x800 - (self.dram & 0x7FF));
        // Long enough, it goes by whole halfwords.
        let length = self.length;
        let length = if length + 2 >= block { (length + 1) & !1 } else { length };
        let first = length.min(block).saturating_sub(off);
        // In the last eight bytes of a page, the block after loses its end's place, too: what
        // would be there and all after it lies that much further on.
        let shift = if off != 0 && block <= 8 { block + 128 - off } else { u32::MAX };
        let further = |n: u32| if n >= shift { off } else { 0 };
        let mut n = 0;
        while n < length {
            let (from, to) = (self.cart.wrapping_add(n), self.dram + n + further(n));
            let words = to & 7 == 0 && off == 0 && from & 3 == 0 && length - n >= 8;
            if words && !in_save(from) {
                let pair = [cart.on_bus(from), cart.on_bus(from.wrapping_add(4))];
                ram.receive(to, ((pair[0] as u64) << 32 | pair[1] as u64).to_be_bytes());
                n += 8;
                continue;
            }
            if n < first || n >= block {
                ram.receive(to, [cart.byte(self.cart, n)]);
            }
            n += 1;
        }
        let written = if length > block { length + further(length - 1) } else { first };
        self.dram = self.dram.wrapping_add(((written + off + 7) & !7) - off) & 0xFF_FFFE;
        self.cart = self.cart.wrapping_add((length + 1) & !1);
    }

    /// A load by the CPU. The bus goes by halfwords and the CPU takes the first two of them:
    /// a load from the second half of a word gets the next word's. The address register goes along,
    /// but not while a DMA needs it.
    pub fn read_cart(&mut self, address: u32, cart: &Cart, now: &mut u64) -> u32 {
        *now += READ;
        let second_half = address & 2 != 0;
        let address = (address + 2) & !3;
        if self.next == NEVER {
            self.cart = address.wrapping_add(4);
        }
        if let Some((value, until)) = self.written.take()
            && *now - READ < until
        {
            return value;
        }
        let word = cart.on_bus(address);
        if second_half { word >> 16 } else { word }
    }

    /// A store by the CPU, which only save memory takes. While the bus is busy with it it takes no
    /// other, and a load gets it back.
    pub fn write_cart(&mut self, address: u32, value: u32, cart: &mut Cart, now: u64) {
        if self.written.is_none_or(|(_, until)| now >= until) {
            self.written = Some((value, now + HELD));
            if in_save(address) {
                cart.save.write_word(address, value);
            }
        }
    }
}
