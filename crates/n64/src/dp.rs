//! The RDP's registers, and the commands' way to it. It draws a list as soon as the one before
//! is over, as far as a console would get in a frame, and says so when the console would.

use intact_state::snapshot;

use crate::CLOCK;
use crate::bus::NEVER;
use crate::mi::{Interrupt, Mi};
use crate::rdp::Rdp;
use crate::rdram::Rdram;

/// The status register's bits.
const FROM_DMEM: u32 = 1;
const FREEZE: u32 = 1 << 1;
const FLUSH: u32 = 1 << 2;
const CLOCKED: u32 = 1 << 3;
const PIPE_BUSY: u32 = 1 << 5;
const COMMANDS_BUSY: u32 = 1 << 6;
const READY: u32 = 1 << 7;
const DMA_BUSY: u32 = 1 << 8;
/// A start and an end that wait for the list before to be over.
const END_VALID: u32 = 1 << 9;
const START_VALID: u32 = 1 << 10;

/// How far ahead it draws, in CPU cycles.
const AHEAD: u64 = CLOCK / 60;

pub struct Dp {
    /// When it has something to do: to say that it is through, or to go on.
    pub next: u64,
    /// When it is through with what it is to say the end of.
    over: u64,
    pub rdp: Rdp,
    start: u32,
    /// Up to where it has taken commands.
    current: u32,
    end: u32,
    /// The end that waits.
    next_end: u32,
    status: u32,
    /// When its clock was at 0, in its own cycles.
    clock_from: u64,
    /// Until when what it was given keeps it busy, in CPU cycles.
    busy: u64,
}
snapshot!(Dp {
    next: u64,
    over: u64,
    rdp: Rdp,
    start: u32,
    current: u32,
    end: u32,
    next_end: u32,
    status: u32,
    clock_from: u64,
    busy: u64,
});

/// The RCP's cycles by the CPU's: two to three.
fn cycles(now: u64) -> u64 {
    now * 2 / 3
}

impl Dp {
    pub fn new() -> Self {
        Self {
            next: NEVER,
            over: NEVER,
            rdp: Rdp::new(),
            start: 0,
            current: 0,
            end: 0,
            next_end: 0,
            status: READY,
            clock_from: 0,
            busy: 0,
        }
    }

    /// Works out again what a state leaves out; whether the rest is as it can be.
    pub fn loaded(&mut self, now: u64) -> bool {
        let soon = |time: u64| time < now + (1 << 40);
        self.rdp.loaded()
            && [self.start, self.current, self.end, self.next_end]
                .iter()
                .all(|at| at & !0xFF_FFF8 == 0)
            && self.clock_from <= cycles(now)
            && soon(self.busy)
            && (self.over == NEVER || soon(self.over))
    }

    /// The registers the RSP and the CPU see both.
    pub fn read(&self, register: u32, now: u64) -> u32 {
        match register & 7 {
            0 => self.start,
            1 => self.end,
            2 => self.current,
            3 if self.free(now) => self.status,
            3 => self.status | COMMANDS_BUSY | DMA_BUSY,
            4 => cycles(now).wrapping_sub(self.clock_from) as u32 & 0xFF_FFFF,
            // How long its parts were busy, which is not kept.
            _ => 0,
        }
    }

    pub fn write(&mut self, register: u32, value: u32, now: u64) {
        match register & 7 {
            0 if self.status & START_VALID == 0 => {
                self.start = value & 0xFF_FFF8;
                self.status |= START_VALID;
            }
            1 => {
                let value = value & 0xFF_FFF8;
                self.status |= CLOCKED | PIPE_BUSY;
                if self.status & START_VALID == 0 {
                    self.end = value;
                    return;
                }
                self.next_end = value;
                self.status |= END_VALID;
                if self.free(now) {
                    self.take_next();
                }
            }
            3 => {
                for (clear, bit) in [(0, FROM_DMEM), (2, FREEZE), (4, FLUSH)] {
                    match value >> clear & 3 {
                        1 => self.status &= !bit,
                        2 => self.status |= bit,
                        _ => {}
                    }
                }
                if value & 1 << 9 != 0 {
                    self.clock_from = cycles(now);
                }
            }
            _ => {}
        }
    }

    /// Whether a console would be through with all commands by now: they are drawn before.
    fn free(&self, now: u64) -> bool {
        self.current >= self.end && self.busy <= now
    }

    /// Goes on to the list that waits.
    fn take_next(&mut self) {
        (self.current, self.end) = (self.start, self.next_end);
        self.status &= !(START_VALID | END_VALID);
    }

    /// Takes the commands there are, after a write to a register: out of RDRAM, or out of the
    /// RSP's data memory. If they keep it busy for long, the rest has to wait.
    pub fn run(&mut self, now: u64, data: &[u8], ram: &mut Rdram, mi: &mut Mi) {
        let frozen = self.status & FREEZE != 0;
        loop {
            if frozen {
                break;
            }
            if self.free(now) && self.status & END_VALID != 0 {
                self.take_next();
            }
            if self.current >= self.end || self.busy >= now + AHEAD {
                break;
            }
            let at = self.current as usize;
            let word = if self.status & FROM_DMEM != 0 {
                let at = at & 0xFF8;
                data[at..at + 8].try_into().unwrap()
            } else {
                ram.read(at)
            };
            self.current += 8;
            let done = self.rdp.take(u64::from_be_bytes(word), ram);
            self.busy = self.busy.max(now) + (self.rdp.time() * 3).div_ceil(2);
            if done {
                // One still on its way comes at once.
                if self.over != NEVER {
                    mi.raise(Interrupt::Dp);
                }
                self.over = self.busy;
            }
        }
        self.next = self.over.min(match () {
            _ if frozen => NEVER,
            _ if self.current < self.end => now + AHEAD / 2,
            _ if self.status & END_VALID != 0 => self.busy,
            _ => NEVER,
        });
    }

    /// Does what `next` was for.
    pub fn wake(&mut self, now: u64, data: &[u8], ram: &mut Rdram, mi: &mut Mi) {
        if self.over <= now {
            // What was up to there is on the screen.
            self.over = NEVER;
            if self.current >= self.end {
                self.status &= !(CLOCKED | PIPE_BUSY);
            }
            mi.raise(Interrupt::Dp);
        }
        self.run(now, data, ram, mi);
    }
}
