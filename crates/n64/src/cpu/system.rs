//! Coprocessor 0: the registers that run the machine, and the instructions that go with them.

use super::decode::{Kind, Op};
use super::tlb::Entry;
use super::{Cpu, Exception, NO_LINE, Privilege, TIMER, status};
use crate::Bus;

/// The page number and the address space of an EntryHi.
const ENTRY_HI: u64 = 0xC000_00FF_FFFF_E0FF;

impl Cpu {
    #[inline(never)]
    pub(super) fn cop0(&mut self, bus: &mut Bus, op: Op) {
        if self.privilege != Privilege::Kernel && self.status & status::CU0 == 0 {
            return self.coprocessor_unusable(0);
        }
        match op.kind {
            Kind::Mfc0 => {
                self.r[op.rd as usize & 63] = self.read_cop0(bus, op.rs) as i32 as u64;
            }
            Kind::Dmfc0 => self.r[op.rd as usize & 63] = self.read_cop0(bus, op.rs),
            // A move of 32 bits brings the others along.
            Kind::Mtc0 | Kind::Dmtc0 => self.write_cop0(bus, op.rd, self.r[op.rt as usize & 63]),
            Kind::Tlbr => {
                if let Some(&Entry { mask, hi, lo, .. }) = self.tlb.entry(self.index & 63) {
                    self.page_mask = mask;
                    self.entry_hi = hi;
                    self.entry_lo = lo;
                    self.mapping_changed();
                }
            }
            Kind::Tlbwi => self.write_tlb(self.index & 63),
            Kind::Tlbwr => self.write_tlb(self.random(bus)),
            Kind::Tlbp => {
                let found = self.tlb.find(self.entry_hi, self.entry_hi as u8);
                self.index = found.map_or(1 << 31, |at| at as u32);
            }
            Kind::Eret => {
                self.ll_bit = false;
                let to = if self.status & status::ERL != 0 {
                    self.status &= !status::ERL;
                    self.error_epc
                } else {
                    self.status &= !status::EXL;
                    self.epc
                };
                self.jump(to);
                self.mode_changed();
                // An interrupt may have been waiting for this.
                bus.stop_at = 0;
            }
            Kind::Cache => self.cache(bus, op),
            Kind::Cop0Reserved => self.raise(Exception::Reserved),
            _ => {}
        }
    }

    fn write_tlb(&mut self, index: u32) {
        self.tlb.write(index, self.page_mask, self.entry_hi, self.entry_lo);
        self.mapping_changed();
    }

    /// Random counts down from 31 to Wired with every instruction; where Wired is above 31, it
    /// goes the long way round, through 63.
    fn random(&self, bus: &Bus) -> u32 {
        let steps = bus.now.saturating_sub(self.random_from);
        let round = if self.wired <= 31 { 32 - self.wired } else { 96 - self.wired };
        31_u32.wrapping_sub((steps % round as u64) as u32) & 63
    }

    fn count(&self, bus: &Bus) -> u32 {
        (bus.now.wrapping_sub(self.count_from) >> 1) as u32
    }

    fn set_timer(&mut self, bus: &mut Bus) {
        // Equal now is a whole turn away.
        let left = self.compare.wrapping_sub(self.count(bus)).wrapping_sub(1) as u64 + 1;
        let since = bus.now.wrapping_sub(self.count_from) & 1;
        self.timer_at = bus.now - since + left * 2;
        bus.stop_at = 0;
    }

    fn read_cop0(&self, bus: &Bus, register: u8) -> u64 {
        match register {
            0 => self.index as u64,
            1 => self.random(bus) as u64,
            2 | 3 => self.entry_lo[register as usize - 2] as u64,
            4 => self.context,
            5 => self.page_mask as u64,
            6 => self.wired as u64,
            8 => self.bad_address,
            9 => self.count(bus) as u64,
            10 => self.entry_hi,
            11 => self.compare as u64,
            12 => self.status as u64,
            13 => self.cause as u64,
            14 => self.epc,
            // The processor's revision.
            15 => 0xB22,
            16 => self.config as u64,
            17 => self.ll_address as u64,
            18 | 19 => self.watch[register as usize - 18] as u64,
            20 => self.x_context,
            26 => self.parity as u64,
            27 | 29 => 0,
            28 => self.tag_lo as u64,
            30 => self.error_epc,
            _ => self.last_written,
        }
    }

    fn write_cop0(&mut self, bus: &mut Bus, register: u8, value: u64) {
        self.last_written = value;
        let low = value as u32;
        match register {
            0 => self.index = low & 0x8000_003F,
            2 | 3 => self.entry_lo[register as usize - 2] = low & 0x3FFF_FFFF,
            4 => self.context = value & !0x7F_FFFF | self.context & 0x7F_FFFF,
            5 => self.page_mask = low & 0x01FF_E000,
            6 => {
                self.wired = low & 63;
                // It starts over two instructions later.
                self.random_from = bus.now + 2;
            }
            9 => {
                self.count_from = bus.now.wrapping_sub((low as u64) << 1);
                self.set_timer(bus);
            }
            10 => {
                let space = self.entry_hi as u8;
                self.entry_hi = value & ENTRY_HI;
                if self.entry_hi as u8 != space {
                    self.mapping_changed();
                }
            }
            11 => {
                self.compare = low;
                self.cause &= !TIMER;
                self.set_timer(bus);
            }
            12 => {
                self.status = low & !(1 << 19);
                self.mode_changed();
                bus.stop_at = 0;
            }
            // The two interrupts software raises.
            13 => {
                self.cause = self.cause & !0x300 | low & 0x300;
                bus.stop_at = 0;
            }
            14 => self.epc = value,
            16 => self.config = low & 0x0F00_800F | 0x7006_6460,
            17 => self.ll_address = low,
            18 => self.watch[0] = low & !4,
            19 => self.watch[1] = low & 0xF,
            20 => {
                self.x_context = value & !0x1_FFFF_FFFF | self.x_context & 0x1_FFFF_FFFF;
            }
            26 => self.parity = low & 0xFF,
            28 => self.tag_lo = low,
            30 => self.error_epc = value,
            _ => {}
        }
        self.line = NO_LINE;
    }
}
