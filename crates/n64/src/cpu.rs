//! The VR4300, a MIPS III, as NEC's user manual describes it; and where tests run on the
//! console say more, as they found it.
//!
//! The caches are there for their timing: each keeps the tags of what it holds, but memory is
//! always coherent, and code runs as last stored whether or not the I-cache was told.
//!
//! Left out, as no game is known to need them: the reverse-endian bit, and that 64-bit
//! instructions are reserved out of kernel mode with 32-bit addresses.

pub mod decode;
mod execute;
pub mod float;
mod fpu;
mod memory;
mod quick;
#[cfg(test)]
mod quick_tests;
mod system;
mod tlb;

use intact_state::snapshot;

use crate::{Bus, CLOCK};
use crate::rdram::SIZE;
use memory::{Caches, Fetched};
use tlb::Tlb;

/// The exceptions, as Cause numbers them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Exception {
    Interrupt = 0,
    /// A store to a TLB page marked read only.
    Modified = 1,
    TlbLoad = 2,
    TlbStore = 3,
    AddressLoad = 4,
    AddressStore = 5,
    Syscall = 8,
    Breakpoint = 9,
    Reserved = 10,
    Coprocessor = 11,
    Overflow = 12,
    Trap = 13,
    Float = 15,
}

/// The status register's bits.
pub mod status {
    pub const IE: u32 = 1;
    /// Handling an exception, or a reset.
    pub const EXL: u32 = 1 << 1;
    pub const ERL: u32 = 1 << 2;
    /// 64-bit addresses in user, supervisor and kernel mode.
    pub const UX: u32 = 1 << 5;
    pub const SX: u32 = 1 << 6;
    pub const KX: u32 = 1 << 7;
    /// Exceptions go to the boot ROM.
    pub const BEV: u32 = 1 << 22;
    /// All 32 registers of the FPU hold 64 bits.
    pub const FR: u32 = 1 << 26;
    pub const CU0: u32 = 1 << 28;
    pub const CU1: u32 = 1 << 29;
    pub const CU2: u32 = 1 << 30;
}

/// Set in Cause where the exception came in a branch's delay slot.
const DELAY: u32 = 1 << 31;
/// Cause's bits for the RCP's interrupt line and for the timer.
const RCP_LINE: u32 = 1 << 10;
const TIMER: u32 = 1 << 15;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Privilege {
    User,
    Supervisor,
    Kernel,
}

pub struct Cpu {
    /// The registers; r0 is never written. Results for it go to the 33rd, and those after are
    /// there so that an index needs no check.
    pub r: [u64; 64],
    pub hi: u64,
    pub lo: u64,
    /// The next instruction, and the one after it.
    pub pc: u64,
    next: u64,
    /// The instruction in hand.
    at: u64,
    /// Bit 0: it is a branch, so what follows is its delay slot; bit 1: the one before was.
    slot: u8,
    /// The last branch, which an exception in its delay slot goes back to. It need not be the
    /// instruction before: a branch can be in another's delay slot.
    branch_at: u64,

    pub f: [u64; 32],
    pub fcsr: u32,

    index: u32,
    random_from: u64,
    entry_lo: [u32; 2],
    context: u64,
    page_mask: u32,
    wired: u32,
    bad_address: u64,
    /// When Count was 0, in CPU cycles: it counts every other one.
    count_from: u64,
    compare: u32,
    /// When Count next reaches Compare.
    pub(crate) timer_at: u64,
    entry_hi: u64,
    pub status: u32,
    pub cause: u32,
    pub epc: u64,
    config: u32,
    ll_address: u32,
    ll_bit: bool,
    watch: [u32; 2],
    x_context: u64,
    parity: u32,
    tag_lo: u32,
    error_epc: u64,
    /// What was last written to coprocessor 0, which its missing registers read as.
    last_written: u64,
    /// Coprocessor 2 is no more than this.
    cop2: u64,

    tlb: Tlb,
    caches: Caches,
    privilege: Privilege,
    /// Whether the mode's addresses have 64 bits.
    wide: bool,
    /// How much of memory can be reached through KSEG0 right away: all or, out of kernel mode,
    /// nothing.
    direct: u64,
    /// The I-cache line being run, by its address, and where in RDRAM it is.
    line: u64,
    line_at: usize,
}
snapshot!(Cpu {
    r: [u64; 64],
    hi: u64,
    lo: u64,
    pc: u64,
    next: u64,
    at: u64,
    slot: u8,
    branch_at: u64,
    f: [u64; 32],
    fcsr: u32,
    index: u32,
    random_from: u64,
    entry_lo: [u32; 2],
    context: u64,
    page_mask: u32,
    wired: u32,
    bad_address: u64,
    count_from: u64,
    compare: u32,
    timer_at: u64,
    entry_hi: u64,
    status: u32,
    cause: u32,
    epc: u64,
    config: u32,
    ll_address: u32,
    ll_bit: bool,
    watch: [u32; 2],
    x_context: u64,
    parity: u32,
    tag_lo: u32,
    error_epc: u64,
    last_written: u64,
    cop2: u64,
    tlb: Tlb,
    caches: Caches,
    line: u64,
    line_at: usize,
} skip { privilege, wide, direct });

/// Unmapped, cached memory.
const KSEG0: u64 = 0xFFFF_FFFF_8000_0000;
/// A line nothing is run from: only misaligned addresses where there is no memory have it.
const NO_LINE: u64 = 0x2000_0000_0000_0001;

impl Default for Cpu {
    fn default() -> Self {
        Self::new()
    }
}

impl Cpu {
    /// As the boot ROM leaves the CPU, at the start of the cartridge's boot code.
    pub fn new() -> Self {
        let mut cpu = Self {
            r: [0; 64],
            hi: 0,
            lo: 0,
            pc: 0,
            next: 0,
            at: 0,
            slot: 0,
            branch_at: 0,
            f: [0; 32],
            fcsr: 0x0100_0800,
            index: 0x3F,
            random_from: 0,
            entry_lo: [0; 2],
            context: 0x7F_FFF0,
            page_mask: 0,
            wired: 0,
            bad_address: !0,
            count_from: 0,
            compare: 0,
            timer_at: 1 << 33,
            entry_hi: 0,
            status: status::CU0 | status::CU1 | status::FR,
            cause: 0xB000_007C,
            epc: !0,
            config: 0x7006_E463,
            ll_address: !0,
            ll_bit: false,
            watch: [0; 2],
            x_context: 0,
            parity: 0,
            tag_lo: 0,
            error_epc: !0,
            last_written: 0,
            cop2: 0,
            tlb: Tlb::default(),
            caches: Caches::new(),
            privilege: Privilege::Kernel,
            wide: false,
            direct: 0,
            line: NO_LINE,
            line_at: 0,
        };
        cpu.mode_changed();
        cpu
    }

    pub fn jump(&mut self, to: u64) {
        self.pc = to;
        self.next = to.wrapping_add(4);
        self.slot = 0;
        self.line = NO_LINE;
    }

    /// Runs until `until`, with everything that comes up in the meantime.
    pub fn run(&mut self, bus: &mut Bus, until: u64) {
        self.run_by(bus, until, true);
    }

    /// `quick` says whether by `run_quick` where that can: tests go without, to compare.
    #[inline(always)]
    fn run_by(&mut self, bus: &mut Bus, until: u64, quick: bool) {
        while bus.now < until {
            bus.run_events();
            if bus.now >= self.timer_at {
                self.cause |= TIMER;
                self.timer_at += 1 << 33;
            }
            self.take_interrupt(bus);
            bus.stop_at = until.min(bus.next_event()).min(self.timer_at);
            while bus.now < bus.stop_at {
                if !quick || self.run_quick(bus) {
                    self.step(bus);
                }
            }
        }
    }

    fn take_interrupt(&mut self, bus: &Bus) {
        if bus.mi.line() {
            self.cause |= RCP_LINE;
        } else {
            self.cause &= !RCP_LINE;
        }
        let (ie, off) = (status::IE, status::EXL | status::ERL);
        if self.status & (ie | off) == ie && self.status & self.cause & 0xFF00 != 0 {
            // It comes before the next instruction, which is where it goes back to.
            self.at = self.pc;
            self.slot <<= 1;
            self.raise(Exception::Interrupt);
        }
    }

    /// Runs the next instruction, whichever it is.
    #[inline(never)]
    fn step(&mut self, bus: &mut Bus) {
        self.at = self.pc;
        self.slot <<= 1;
        let op = loop {
            if (self.pc ^ self.line) & !0x1C == 0 {
                let at = self.line_at | self.pc as usize & 0x1C;
                break bus.ram.op(at);
            }
            let (fetched, op) = self.fetch(bus);
            match fetched {
                Fetched::Line => {}
                Fetched::Op => break op,
                Fetched::Nothing => return,
            }
        };
        self.pc = self.next;
        self.next = self.pc.wrapping_add(4);
        bus.now += 1;
        self.execute(bus, op);
    }

    /// Takes an exception at the instruction in hand.
    fn raise(&mut self, exception: Exception) {
        self.raise_at(exception, 0x180);
    }

    fn raise_at(&mut self, exception: Exception, vector: u64) {
        let delayed = self.slot & 2 != 0;
        // The unit number stays only for an unusable coprocessor, which sets it after.
        self.cause = self.cause & 0xFF00 | self.cause & DELAY | (exception as u32) << 2;
        let mut vector = vector;
        if self.status & status::EXL == 0 {
            self.epc = if delayed { self.branch_at } else { self.at };
            self.cause = self.cause & !DELAY | if delayed { DELAY } else { 0 };
            self.status |= status::EXL;
        } else {
            vector = 0x180;
        }
        let base = if self.status & status::BEV != 0 { 0xFFFF_FFFF_BFC0_0200 } else { KSEG0 };
        self.jump(base + vector);
        self.mode_changed();
    }

    fn coprocessor_unusable(&mut self, unit: u32) {
        self.raise(Exception::Coprocessor);
        self.cause |= unit << 28;
    }

    /// Works out what follows from the status register's mode bits.
    pub fn mode_changed(&mut self) {
        let of = |bit: u32| self.status & bit != 0;
        (self.privilege, self.wide) = match self.status >> 3 & 3 {
            _ if of(status::EXL | status::ERL) => (Privilege::Kernel, of(status::KX)),
            0 => (Privilege::Kernel, of(status::KX)),
            1 => (Privilege::Supervisor, of(status::SX)),
            _ => (Privilege::User, of(status::UX)),
        };
        self.direct = if self.privilege == Privilege::Kernel { SIZE as u64 } else { 0 };
        self.line = NO_LINE;
    }

    /// Works out again what a state leaves out; whether the rest is as it can be.
    pub fn loaded(&mut self, now: u64) -> bool {
        let line = self.line;
        self.mode_changed();
        self.line = line;
        self.r[0] == 0
            && self.wired <= 63
            && self.line_at < SIZE
            && self.line_at & 31 == 0
            // A turn of the counter ahead, or just gone by.
            && self.timer_at.abs_diff(now) <= (1 << 33) + CLOCK
    }

    /// Forgets what was worked out from the TLB.
    fn mapping_changed(&mut self) {
        self.line = NO_LINE;
        self.tlb.forget();
    }
}
