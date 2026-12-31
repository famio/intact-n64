//! The translation lookaside buffer: 32 entries, each mapping a pair of pages.

use intact_state::snapshot;

/// Bits of an EntryLo.
const GLOBAL: u32 = 1;
const VALID: u32 = 2;
const DIRTY: u32 = 4;

#[derive(Clone, Copy, Debug, Default)]
pub struct Entry {
    pub mask: u32,
    pub hi: u64,
    pub lo: [u32; 2],
    /// Only where both halves say so.
    global: bool,
}
snapshot!(Entry {
    mask: u32,
    hi: u64,
    lo: [u32; 2],
    global: bool,
});

/// What the TLB said about a page of 4 KB, to not search it for every access.
#[derive(Clone, Copy)]
struct Known {
    page: u64,
    /// The page's number in physical memory.
    at: u32,
    writable: bool,
    cached: bool,
}

const NOTHING: Known = Known { page: !0, at: 0, writable: false, cached: false };

/// Why an address has no translation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Fault {
    /// No entry has it, which has a vector of its own.
    Miss,
    Invalid,
    /// A store to a page not marked dirty.
    Clean,
}

pub struct Tlb {
    entries: [Entry; 32],
    known: [Known; 64],
}
snapshot!(Tlb {
    entries: [Entry; 32],
} skip { known });

impl Default for Tlb {
    fn default() -> Self {
        // What it holds at power on is chance; nothing a program would ask for.
        let entry = Entry { hi: 0x8000_0000, ..Entry::default() };
        Self { entries: [entry; 32], known: [NOTHING; 64] }
    }
}

/// The address bits an entry compares: the region, and the pair's number.
const COMPARED: u64 = 0xC000_00FF_FFFF_E000;

impl Tlb {
    pub fn forget(&mut self) {
        self.known = [NOTHING; 64];
    }

    pub fn entry(&self, index: u32) -> Option<&Entry> {
        self.entries.get(index as usize)
    }

    /// Writes an entry from the registers, as the hardware takes them.
    pub fn write(&mut self, index: u32, page_mask: u32, hi: u64, lo: [u32; 2]) {
        let Some(entry) = self.entries.get_mut(index as usize) else {
            return;
        };
        // The mask's bits work in pairs, by the upper one.
        let upper = page_mask & 0x0155_4000;
        let mask = upper | upper >> 1;
        let global = lo[0] & lo[1] & GLOBAL != 0;
        *entry = Entry {
            mask,
            hi: hi & (COMPARED | 0xFF) & !(mask as u64),
            // 20 bits of page number.
            lo: lo.map(|lo| lo & 0x03FF_FFFE | global as u32),
            global,
        };
    }

    /// The entry that maps an address for an address space.
    pub fn find(&self, address: u64, space: u8) -> Option<usize> {
        self.entries.iter().position(|entry| {
            (entry.hi ^ address) & COMPARED & !(entry.mask as u64) == 0
                && (entry.global || entry.hi as u8 == space)
        })
    }

    /// The physical address, and whether the page is to be cached.
    #[inline(always)]
    pub fn translate(&mut self, address: u64, store: bool, space: u8) -> Result<(u32, bool), Fault> {
        let page = address >> 12;
        let known = &self.known[page as usize & 63];
        if known.page == page && (known.writable || !store) {
            return Ok((known.at << 12 | address as u32 & 0xFFF, known.cached));
        }
        self.search(address, store, space)
    }

    #[inline(never)]
    fn search(&mut self, address: u64, store: bool, space: u8) -> Result<(u32, bool), Fault> {
        let entry = &self.entries[self.find(address, space).ok_or(Fault::Miss)?];
        // Which half: the bit above the page's offset.
        let offset = (entry.mask | 0x1FFF) >> 1;
        let lo = entry.lo[(address as u32 & (offset + 1) != 0) as usize];
        if lo & VALID == 0 {
            return Err(Fault::Invalid);
        }
        if store && lo & DIRTY == 0 {
            return Err(Fault::Clean);
        }
        let physical = (lo >> 6 << 12) & !offset | address as u32 & offset;
        let cached = lo >> 3 & 7 != 2;
        let page = address >> 12;
        self.known[page as usize & 63] =
            Known { page, at: physical >> 12, writable: lo & DIRTY != 0, cached };
        Ok((physical, cached))
    }
}
