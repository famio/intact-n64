//! How the CPU reaches memory: its segments, the caches' timing, loads and stores.

use intact_state::snapshot;

use super::decode::Op;
use super::tlb::Fault;
use super::{Cpu, Exception, KSEG0, NO_LINE, Privilege, status};
use crate::Bus;
use crate::rdram::SIZE;

/// Cycles a line's way from RDRAM takes, as measured for the D-cache (about 42 for the load);
/// the I-cache's lines are twice as long.
const DATA_MISS: u64 = 41;
const CODE_MISS: u64 = 49;
/// A dirty line's way back. A guess: the write buffer takes some of it.
const WRITE_BACK: u64 = 20;
/// A load past the caches, from RDRAM, as measured; and a store, which the CPU does not wait
/// for as long as the write buffer has room: a guess.
const UNCACHED_LOAD: u64 = 32;
const UNCACHED_STORE: u64 = 8;

/// A tag: the line's number in physical memory, with whether it is valid and dirty below.
const VALID: u32 = 1;
const DIRTY: u32 = 2;

/// The tags of both caches: 512 lines of 32 bytes for code, 512 of 16 bytes for data.
pub struct Caches {
    code: [u32; 512],
    data: [u32; 512],
}
snapshot!(Caches {
    code: [u32; 512],
    data: [u32; 512],
});

impl Caches {
    pub fn new() -> Self {
        Self { code: [0; 512], data: [0; 512] }
    }

    /// Has a line of code in; how long that takes.
    #[inline(always)]
    pub(super) fn fetch(&mut self, address: u64, physical: u32) -> u64 {
        let line = &mut self.code[address as usize >> 5 & 511];
        let wanted = physical >> 12 << 2 | VALID;
        if *line == wanted {
            return 0;
        }
        *line = wanted;
        CODE_MISS
    }

    /// The same for data.
    #[inline(always)]
    pub(super) fn data(&mut self, address: u64, physical: u32, store: bool) -> u64 {
        let line = &mut self.data[address as usize >> 4 & 511];
        let wanted = physical >> 12 << 2 | VALID;
        let mut time = 0;
        if (*line ^ wanted) & !DIRTY != 0 {
            time = if *line & DIRTY != 0 { DATA_MISS + WRITE_BACK } else { DATA_MISS };
            *line = wanted;
        }
        *line |= (store as u32) << 1;
        time
    }
}

/// Where an address leads.
enum Place {
    Mapped,
    /// Straight to physical memory; whether through the caches.
    Direct(u32, bool),
    Nowhere,
}

/// What came of a fetch from outside the line in hand.
pub(super) enum Fetched {
    /// It is in hand now.
    Line,
    /// The instruction itself came along, from past the cache.
    Op,
    /// An exception.
    Nothing,
}

/// Whether an access is a fetch or a load, or a store.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Access {
    Load,
    Store,
}

impl Cpu {
    /// The segments, by the mode.
    fn place(&self, address: u64) -> Place {
        let low = address as u32;
        // An address with 32 bits is one sign-extended.
        let canonical = low as i32 as i64 as u64 == address;
        match self.privilege {
            Privilege::Kernel => {
                if low < 0x8000_0000 && (canonical || !self.wide) {
                    // KUSEG, which a reset or a cache error leaves unmapped.
                    return if self.status & status::ERL != 0 {
                        Place::Direct(low, false)
                    } else {
                        Place::Mapped
                    };
                }
                if canonical {
                    return match low >> 29 {
                        4 => Place::Direct(low & 0x1FFF_FFFF, true),
                        5 => Place::Direct(low & 0x1FFF_FFFF, false),
                        _ => Place::Mapped,
                    };
                }
                if !self.wide {
                    return Place::Nowhere;
                }
                match address >> 62 {
                    0 | 1 if address << 2 >> 42 == 0 => Place::Mapped,
                    // XKPHYS: all of physical memory, eight times over, once for each way of
                    // caching.
                    2 if address << 5 >> 37 == 0 => {
                        Place::Direct(low, address >> 59 & 7 != 2)
                    }
                    3 if address < 0xC000_00FF_8000_0000 => Place::Mapped,
                    _ => Place::Nowhere,
                }
            }
            Privilege::Supervisor if self.wide => match address >> 62 {
                0 | 1 if address << 2 >> 42 == 0 => Place::Mapped,
                _ if canonical && low >> 29 == 6 => Place::Mapped,
                _ => Place::Nowhere,
            },
            Privilege::Supervisor if low < 0x8000_0000 || canonical && low >> 29 == 6 => {
                Place::Mapped
            }
            Privilege::User if self.wide && address >> 40 == 0 => Place::Mapped,
            Privilege::User if !self.wide && low < 0x8000_0000 => Place::Mapped,
            _ => Place::Nowhere,
        }
    }

    /// The physical address and whether it goes through the caches; or takes the exception.
    fn translate(&mut self, address: u64, access: Access) -> Option<(u32, bool)> {
        match self.place(address) {
            Place::Direct(physical, cached) => Some((physical, cached)),
            Place::Nowhere => {
                self.address_error(address, access);
                None
            }
            Place::Mapped => {
                let store = access == Access::Store;
                // In user mode, addresses of 32 bits are no more than that.
                let short = self.privilege == Privilege::User && !self.wide;
                let page = if short { address as u32 as u64 } else { address };
                match self.tlb.translate(page, store, self.entry_hi as u8) {
                    Ok(found) => Some(found),
                    Err(fault) => {
                        self.tlb_fault(address, access, fault);
                        None
                    }
                }
            }
        }
    }

    /// Where an address that was just reached is in physical memory.
    pub(super) fn physical(&mut self, address: u64) -> u32 {
        self.translate(address, Access::Load).map_or(0, |(physical, _)| physical)
    }

    fn address_error(&mut self, address: u64, access: Access) {
        self.note_address(address);
        self.raise(match access {
            Access::Load => Exception::AddressLoad,
            Access::Store => Exception::AddressStore,
        });
    }

    fn tlb_fault(&mut self, address: u64, access: Access, fault: Fault) {
        self.note_address(address);
        let exception = match access {
            _ if fault == Fault::Clean => Exception::Modified,
            Access::Load => Exception::TlbLoad,
            Access::Store => Exception::TlbStore,
        };
        let vector = match fault {
            Fault::Miss if self.wide => 0x80,
            Fault::Miss => 0,
            _ => 0x180,
        };
        self.raise_at(exception, vector);
    }

    /// Leaves the address where the handler finds it: whole, as a page, and as an offset into a table of
    /// eight bytes a page.
    fn note_address(&mut self, address: u64) {
        self.bad_address = address;
        self.entry_hi = address & 0xC000_00FF_FFFF_E000 | self.entry_hi & 0xFF;
        self.context = self.context & !0x7F_FFFF | address >> 9 & 0x7F_FFF0;
        self.x_context = self.x_context & !0x1_FFFF_FFFF
            | address >> 31 & 0x1_8000_0000
            | address >> 9 & 0x7FFF_FFF0;
    }

    /// Goes to the line the next instruction is in.
    #[inline(always)]
    pub(super) fn fetch(&mut self, bus: &mut Bus) -> (Fetched, Op) {
        let at = self.pc.wrapping_sub(KSEG0);
        if at < self.direct && at & 3 == 0 {
            bus.now += self.caches.fetch(self.pc, at as u32);
            self.line = self.pc & !0x1F;
            self.line_at = at as usize & !0x1F;
            return (Fetched::Line, Op::UNKNOWN);
        }
        self.fetch_elsewhere(bus)
    }

    #[inline(never)]
    fn fetch_elsewhere(&mut self, bus: &mut Bus) -> (Fetched, Op) {
        self.line = NO_LINE;
        let address = self.pc;
        if address & 3 != 0 {
            self.address_error(address, Access::Load);
            return (Fetched::Nothing, Op::UNKNOWN);
        }
        let Some((physical, cached)) = self.translate(address, Access::Load) else {
            return (Fetched::Nothing, Op::UNKNOWN);
        };
        if physical as usize >= SIZE {
            return (Fetched::Op, Op::decode(bus.read_word(physical & !3)));
        }
        if cached {
            bus.now += self.caches.fetch(address, physical);
            self.line = address & !0x1F;
            self.line_at = physical as usize & !0x1F;
            return (Fetched::Line, Op::UNKNOWN);
        }
        bus.now += UNCACHED_LOAD;
        (Fetched::Op, Op::decode(bus.ram.word(physical as usize)))
    }

    /// The `N` bytes at an address, or `None` once the exception is taken.
    #[inline(always)]
    pub(super) fn load<const N: usize>(&mut self, bus: &mut Bus, address: u64) -> Option<[u8; N]> {
        let at = address.wrapping_sub(KSEG0);
        if at < self.direct && at as usize & (N - 1) == 0 {
            bus.now += self.caches.data(address, at as u32, false);
            return Some(bus.ram.look(at as usize));
        }
        self.load_elsewhere(bus, address)
    }

    #[inline(never)]
    fn load_elsewhere<const N: usize>(&mut self, bus: &mut Bus, address: u64) -> Option<[u8; N]> {
        if address as usize & (N - 1) != 0 {
            self.address_error(address, Access::Load);
            return None;
        }
        let (physical, cached) = self.translate(address, Access::Load)?;
        if (physical as usize) < SIZE {
            if cached {
                bus.now += self.caches.data(address, physical, false);
            } else {
                bus.now += UNCACHED_LOAD;
            }
            return Some(bus.ram.look(physical as usize));
        }
        let word = bus.read_word(physical);
        let value = match N {
            8 => (word as u64) << 32 | bus.read_word(physical & !7 | 4) as u64,
            _ => (word << ((physical & 3) * 8)) as u64 >> (32 - N * 8),
        };
        value.to_be_bytes()[8 - N..].try_into().ok()
    }

    /// Stores the last `N` bytes of `value`; whether it could.
    #[inline(always)]
    pub(super) fn store<const N: usize>(&mut self, bus: &mut Bus, address: u64, value: u64) -> bool {
        let at = address.wrapping_sub(KSEG0);
        if at < self.direct && at as usize & (N - 1) == 0 && bus.mi.repeat.is_none() {
            bus.now += self.caches.data(address, at as u32, true);
            bus.ram.write::<N>(at as usize, last(value));
            return true;
        }
        self.store_elsewhere::<N>(bus, address, value)
    }

    #[inline(never)]
    fn store_elsewhere<const N: usize>(&mut self, bus: &mut Bus, address: u64, value: u64) -> bool {
        if address as usize & (N - 1) != 0 {
            self.address_error(address, Access::Store);
            return false;
        }
        let Some((physical, cached)) = self.translate(address, Access::Store) else {
            return false;
        };
        if (physical as usize) < SIZE {
            if cached {
                bus.now += self.caches.data(address, physical, true);
            } else {
                bus.now += UNCACHED_STORE;
                if let Some(length) = bus.mi.repeat.take() {
                    bus.repeat_store(physical, value_on_bus::<N>(physical, value), length);
                    return true;
                }
            }
            bus.ram.write::<N>(physical as usize, last(value));
            return true;
        }
        // The RCP's own registers and memories, and the cartridge, take whole words: what the
        // CPU has on the bus around a smaller value goes in too, and half of a larger one.
        let word = (value_on_bus::<N>(physical, value) >> 32) as u32;
        bus.write_word(physical & !3, word);
        true
    }

    /// Reads part of a word or doubleword and puts it in place: LWL and its like. `N` is the
    /// whole's size, and an access to it cannot be misaligned.
    #[inline(always)]
    pub(super) fn load_around<const N: usize>(&mut self, bus: &mut Bus, address: u64) -> Option<u64> {
        // The whole address is what an exception reports.
        if address.wrapping_sub(KSEG0) >= self.direct {
            self.translate(address, Access::Load)?;
        }
        let bytes = self.load::<N>(bus, address & !(N as u64 - 1))?;
        Some(bytes.iter().fold(0, |value, &byte| value << 8 | byte as u64))
    }

    /// Stores the bytes of `value` that `mask` has: SWL and its like.
    pub(super) fn store_around<const N: usize>(
        &mut self,
        bus: &mut Bus,
        address: u64,
        value: u64,
        mask: u64,
    ) {
        let Some((physical, _)) = self.translate(address, Access::Store) else {
            return;
        };
        let start = physical & !(N as u32 - 1);
        let old = if (start as usize) < SIZE {
            let bytes: [u8; N] = bus.ram.read(start as usize);
            bytes.iter().fold(0, |value, &byte| value << 8 | byte as u64)
        } else {
            0
        };
        self.store::<N>(bus, address & !(N as u64 - 1), old & !mask | value & mask);
    }

    /// CACHE, as far as the tags go: `rt` has which cache and what to do.
    pub(super) fn cache(&mut self, bus: &mut Bus, op: Op) {
        let address = self.r[op.rs as usize & 63].wrapping_add(op.imm as i32 as u64);
        if address & 3 != 0 {
            return self.address_error(address, Access::Load);
        }
        let Some((physical, _)) = self.translate(address, Access::Load) else {
            return;
        };
        let of_data = op.rt & 1 != 0;
        let line = if of_data {
            &mut self.caches.data[address as usize >> 4 & 511]
        } else {
            &mut self.caches.code[address as usize >> 5 & 511]
        };
        let hit = *line & VALID != 0 && *line >> 2 == physical >> 12;
        let written_back = *line & DIRTY != 0;
        match (op.rt >> 2, of_data) {
            // Index invalidate, with a write back for data.
            (0, _) => {
                if written_back {
                    bus.now += WRITE_BACK;
                }
                // Valid data's tag becomes this address's.
                *line = if of_data && *line & VALID != 0 {
                    physical >> 12 << 2
                } else {
                    *line & !(VALID | DIRTY)
                };
            }
            // Index load tag: the state is 2 for valid code, 3 for valid data.
            (1, _) => {
                let state = if *line & VALID == 0 { 0 } else { 2 + of_data as u32 };
                self.tag_lo = *line >> 2 << 8 | state << 6;
            }
            // Index store tag.
            (2, _) => {
                let valid = if self.tag_lo & 0x80 != 0 { VALID } else { 0 };
                *line = self.tag_lo >> 8 << 2 & 0x3F_FFFF | valid;
            }
            // Create dirty exclusive.
            (3, true) => {
                if written_back && !hit {
                    bus.now += WRITE_BACK;
                }
                *line = physical >> 12 << 2 | VALID | DIRTY;
            }
            // Hit invalidate.
            (4, _) if hit => *line &= !(VALID | DIRTY),
            // Hit write back and invalidate; for code, fill.
            (5, true) if hit => {
                if written_back {
                    bus.now += WRITE_BACK;
                }
                *line &= !(VALID | DIRTY);
            }
            (5, false) => {
                *line = physical >> 12 << 2 | VALID;
                bus.now += CODE_MISS;
            }
            // Hit write back.
            (6, true) if hit => {
                if written_back {
                    bus.now += WRITE_BACK;
                }
                *line &= !DIRTY;
            }
            _ => {}
        }
        self.line = NO_LINE;
    }
}

#[inline(always)]
fn last<const N: usize>(value: u64) -> [u8; N] {
    let mut bytes = [0; N];
    bytes.copy_from_slice(&value.to_be_bytes()[8 - N..]);
    bytes
}

/// The register as it stands on the bus while `N` bytes of it are stored: moved so that they
/// are in their place in the word, which is in the upper half.
fn value_on_bus<const N: usize>(address: u32, value: u64) -> u64 {
    match N {
        8 => value,
        _ => {
            let word = (value as u32) << (((4 - N as u32) - (address & 3 & !(N as u32 - 1))) * 8);
            (word as u64) << 32 | word as u64
        }
    }
}
