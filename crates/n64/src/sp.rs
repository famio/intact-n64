//! The RSP's side of the bus: its two memories, the DMA to and from them, and its registers.

use intact_state::snapshot;

use crate::CLOCK;
use crate::bus::NEVER;
use crate::mi::{Interrupt, Mi};
use crate::rdram::{Rdram, SIZE};
use crate::rsp::{Memory, Op, decode};

/// The status register's bits.
pub const HALTED: u32 = 1;
pub const BROKE: u32 = 1 << 1;
pub const SINGLE_STEP: u32 = 1 << 5;
pub const INTERRUPT_ON_BREAK: u32 = 1 << 6;
/// The first of eight signals between the processors.
const SIGNALS: u32 = 7;

/// A transfer between RDRAM and the RSP's memories.
#[derive(Clone, Copy, Default)]
struct Transfer {
    memory: u32,
    dram: u32,
    /// Bytes a row less one, rows less one, and what is skipped in RDRAM after each.
    length: u32,
    to_dram: bool,
}
snapshot!(Transfer {
    memory: u32,
    dram: u32,
    length: u32,
    to_dram: bool,
});

pub struct Sp {
    /// When the transfer in hand is over.
    pub next: u64,
    /// 4 KB of data, then 4 KB of code.
    pub memory: Box<[u8; 0x2000]>,
    /// The code taken apart, as far as it has run.
    ops: Box<[Op; 0x400]>,
    /// What each word of the code was before it last changed, and that taken apart: games go back
    /// and forth between two pieces of code.
    before: Box<[(u32, Op); 0x400]>,
    /// Where the next transfer goes, as written.
    memory_at: u32,
    dram: u32,
    /// Where the last one ends, which is what reads give after it.
    memory_now: u32,
    dram_now: u32,
    running: Option<Transfer>,
    waiting: Option<Transfer>,
    last_length: u32,
    pub status: u32,
    semaphore: bool,
}
snapshot!(Sp {
    next: u64,
    memory: Box<[u8; 0x2000]>,
    memory_at: u32,
    dram: u32,
    memory_now: u32,
    dram_now: u32,
    running: Option<Transfer>,
    waiting: Option<Transfer>,
    last_length: u32,
    status: u32,
    semaphore: bool,
} skip { ops, before });

impl Sp {
    pub fn new() -> Self {
        Self {
            next: NEVER,
            memory: Box::new([0; 0x2000]),
            ops: Box::new([Op::UNKNOWN; 0x400]),
            before: Box::new([(0, Op::UNKNOWN); 0x400]),
            memory_at: 0,
            dram: 0,
            memory_now: 0,
            dram_now: 0,
            running: None,
            waiting: None,
            last_length: 0xFF8,
            status: HALTED,
            semaphore: false,
        }
    }

    /// The instruction at `pc`, or `Op::UNKNOWN` until `decode` was there.
    #[inline(always)]
    pub fn op(&self, pc: u32) -> Op {
        self.ops[(pc as usize / 4) & 0x3FF]
    }

    /// All of them, and the memories: no store of the RSP's own reaches the code.
    pub fn parts(&mut self) -> (&[Op; 0x400], &mut Memory) {
        (&self.ops, &mut self.memory)
    }

    #[cold]
    #[inline(never)]
    pub fn decode(&mut self, pc: u32) {
        let at = pc as usize & 0xFFC;
        self.ops[at / 4] = decode(self.word(0x1000 + at), pc);
    }

    fn word(&self, at: usize) -> u32 {
        u32::from_be_bytes(self.memory[at..at + 4].try_into().unwrap())
    }

    pub fn read_memory(&self, address: u32) -> u32 {
        self.word(address as usize & 0x1FFC)
    }

    pub fn write_memory(&mut self, address: u32, value: u32) {
        let at = address as usize & 0x1FFC;
        self.memory[at..at + 4].copy_from_slice(&value.to_be_bytes());
        if at >= 0x1000 {
            self.ops[(at / 4) & 0x3FF] = Op::UNKNOWN;
        }
    }

    /// The registers the RSP and the CPU see both.
    pub fn register(&mut self, register: u32, now: u64, ram: &mut Rdram) -> u32 {
        self.settle(now, ram);
        match register & 7 {
            0 => self.places(now).0,
            1 => self.places(now).1,
            2 | 3 => self.last_length,
            4 => self.status | self.waiting.map_or(0, |_| 8) | self.running.map_or(0, |_| 4),
            5 => self.waiting.is_some() as u32,
            6 => self.running.is_some() as u32,
            // Reading it takes it.
            _ => std::mem::replace(&mut self.semaphore, true) as u32,
        }
    }

    pub fn set_register(
        &mut self,
        register: u32,
        value: u32,
        now: u64,
        ram: &mut Rdram,
        mi: &mut Mi,
    ) {
        self.settle(now, ram);
        match register & 7 {
            0 => self.memory_at = value & 0x1FF8,
            1 => self.dram = value & 0xFF_FFF8,
            n @ 2..=3 => {
                let transfer = Transfer {
                    memory: self.memory_at,
                    dram: self.dram,
                    length: value & 0xFF8F_FFF8,
                    to_dram: n == 3,
                };
                if self.running.is_none() {
                    self.start(transfer, now, ram);
                } else {
                    self.waiting = Some(transfer);
                }
            }
            4 => self.write_status(value, mi),
            7 => self.semaphore = false,
            _ => {}
        }
    }

    /// Two bits for each thing: one clears it, the next sets it; both together do nothing.
    fn write_status(&mut self, value: u32, mi: &mut Mi) {
        let mut set = |clear: u32, bit: u32| match value >> clear & 3 {
            1 => self.status &= !bit,
            2 => self.status |= bit,
            _ => {}
        };
        set(0, HALTED);
        set(5, SINGLE_STEP);
        set(7, INTERRUPT_ON_BREAK);
        for signal in 0..8 {
            set(9 + signal * 2, 1 << (SIGNALS + signal));
        }
        if value & 1 << 2 != 0 {
            self.status &= !BROKE;
        }
        match value >> 3 & 3 {
            1 => mi.drop(Interrupt::Sp),
            2 => mi.raise(Interrupt::Sp),
            _ => {}
        }
    }

    /// Where the transfer in hand has got to in both memories, or where the last one ended.
    fn places(&self, now: u64) -> (u32, u32) {
        let Some(Transfer { memory, dram, length, .. }) = self.running else {
            return (self.memory_now, self.dram_now);
        };
        let row = (length & 0xFFF | 7) + 1;
        let rows = (length >> 12 & 0xFF) + 1;
        let left = (self.next - now) as u32 * 2 / 3 * 8;
        let done = (row * rows).saturating_sub(left) & !7;
        let skipped = done / row * (length >> 20);
        (memory & 0x1000 | (memory + done) & 0xFF8, (dram + done + skipped) & 0xFF_FFF8)
    }

    /// Copies a transfer, all at once; it is over once the bus had the time for it.
    fn start(&mut self, transfer: Transfer, now: u64, ram: &mut Rdram) {
        let row = (transfer.length & 0xFFF | 7) + 1;
        let rows = (transfer.length >> 12 & 0xFF) + 1;
        let skip = transfer.length >> 20;
        let bank = transfer.memory & 0x1000;
        let (mut memory, mut dram) = (transfer.memory, transfer.dram);
        for n in 0..rows {
            // Nothing is skipped after the last.
            if n != 0 {
                dram = (dram + skip) & 0xFF_FFF8;
            }
            for _ in 0..row / 8 {
                // It wraps within the one memory.
                let at = (bank | memory & 0xFF8) as usize;
                let bytes: &mut [u8; 8] = (&mut self.memory[at..at + 8]).try_into().unwrap();
                let inside = (dram as usize) < SIZE;
                if transfer.to_dram {
                    if inside {
                        ram.write(dram as usize, *bytes);
                    }
                } else {
                    let new = if inside { ram.read(dram as usize) } else { [0; 8] };
                    let old = std::mem::replace(bytes, new);
                    if bank != 0 && new != old {
                        self.code_changed(at, old, new);
                    }
                }
                memory += 8;
                dram = (dram + 8) & 0xFF_FFF8;
            }
        }
        self.memory_now = bank | memory & 0xFF8;
        self.dram_now = dram;
        self.last_length = transfer.length & 0xFF80_0000 | 0xFF8;
        self.running = Some(transfer);
        // Eight bytes an RCP cycle, and some to get going: a guess.
        self.next = now + ((row * rows / 8) as u64 + 12) * 3 / 2;
    }

    /// Finds what the two words of code now at `at` are, if they were there before.
    fn code_changed(&mut self, at: usize, old: [u8; 8], new: [u8; 8]) {
        let words = |bytes: [u8; 8]| {
            let both = u64::from_be_bytes(bytes);
            [(both >> 32) as u32, both as u32]
        };
        for (n, (old, new)) in words(old).into_iter().zip(words(new)).enumerate() {
            if old != new {
                let at = (at / 4 + n) & 0x3FF;
                let was = std::mem::replace(&mut self.before[at], (old, self.ops[at]));
                self.ops[at] = if was.0 == new { was.1 } else { Op::UNKNOWN };
            }
        }
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self, now: u64) -> bool {
        let fits = |transfer: &Transfer| {
            transfer.memory & !0x1FF8 == 0
                && transfer.dram & !0xFF_FFF8 == 0
                && transfer.length & !0xFF8F_FFF8 == 0
        };
        self.running.iter().chain(&self.waiting).all(fits)
            && self.memory_at & !0x1FF8 == 0
            && self.dram & !0xFF_FFF8 == 0
            && self.running.is_some() == (self.next != NEVER)
            && (self.running.is_some() || self.waiting.is_none())
            && (self.next == NEVER || self.next.abs_diff(now) < CLOCK)
    }

    /// Whether a transfer waits for the one in hand.
    pub fn queued(&self) -> bool {
        self.waiting.is_some()
    }

    /// Ends the transfers that are over by `now`.
    pub fn settle(&mut self, now: u64, ram: &mut Rdram) {
        while self.next <= now {
            let over = std::mem::replace(&mut self.next, NEVER);
            self.running = None;
            if let Some(transfer) = self.waiting.take() {
                self.start(transfer, over, ram);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Code comes and goes by transfers, stores and states: what is known of it has to be what
    /// is there, and stays known where the same comes back.
    #[test]
    fn knows_the_code_that_is_there() {
        let (mut sp, mut ram) = (Sp::new(), Rdram::new());
        // Three programs in places of their own, alike in most words: a store, or a branch.
        let code = |program: u32, n: u32| match n % 4 {
            0 => 0x2000_0000 | program << 16 | n,
            1 if program == 2 => 0,
            _ => 0x1000_0000 | n,
        };
        for program in 0..3 {
            for n in 0..0x400 {
                let at = (program * 0x1000 + n * 4) as usize;
                ram.write(at, code(program, n).to_be_bytes());
            }
        }
        let known = |sp: &Sp| {
            let mut known = 0;
            for pc in (0..0x1000).step_by(4) {
                let op = format!("{:?}", sp.op(pc));
                if op != format!("{:?}", Op::UNKNOWN) {
                    assert_eq!(op, format!("{:?}", decode(sp.word(0x1000 + pc as usize), pc)));
                    known += 1;
                }
            }
            known
        };
        let mut copy = |sp: &mut Sp, program: u32, to: u32, bytes: u32| {
            let transfer = Transfer {
                memory: 0x1000 | to,
                dram: program * 0x1000 + to,
                length: bytes - 1,
                to_dram: false,
            };
            sp.start(transfer, 0, &mut ram);
            known(sp)
        };
        let run = |sp: &mut Sp| (0..0x1000).step_by(4).for_each(|pc| sp.decode(pc));

        copy(&mut sp, 0, 0, 0x1000);
        run(&mut sp);
        assert_eq!(copy(&mut sp, 0, 0, 0x1000), 0x400);
        assert_eq!(copy(&mut sp, 1, 0x100, 0x200), 0x400 - 0x20);
        assert_eq!(copy(&mut sp, 0, 0x100, 0x200), 0x400);
        // The word stored in between is not known, nor what came for it until it is run.
        sp.write_memory(0x1108, 0x2003_0000);
        assert_eq!(copy(&mut sp, 2, 0x100, 0x200), 0x400 - 0x41);
        sp.decode(0x100);
        assert_eq!(copy(&mut sp, 1, 0x100, 0x200), 0x400 - 0x21);
        assert_eq!(copy(&mut sp, 2, 0x100, 0x200), 0x400 - 0x40);
    }
}
