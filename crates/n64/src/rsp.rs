//! The RSP: a small MIPS with a vector unit, that works out of its own two memories.

mod decode;
mod divide;
mod memory;
#[cfg(test)]
mod tests;
mod vector;

pub use decode::{Kind, Op, decode};
pub use memory::Memory;

use intact_state::snapshot;

use memory::{read, write};
use vector::{Unit, Vector, bits, lanes};

use crate::CLOCK;
use crate::bus::NEVER;
use crate::dp::Dp;
use crate::mi::{Interrupt, Mi};
use crate::rdram::Rdram;
use crate::sp::{BROKE, HALTED, INTERRUPT_ON_BREAK, SINGLE_STEP, Sp};

/// CPU cycles the RSP falls behind by before it catches up on its own.
const SLICE: u64 = 512;

pub struct Rsp {
    /// When it has to catch up, in CPU cycles.
    pub next: u64,
    pub pc: u32,
    /// Where it goes after that: not the next word in a branch's delay slot.
    after: u32,
    /// The registers of the integer unit; the one past them takes what is written to r0.
    r: [u32; 64],
    v: [Vector; 32],
    unit: Unit,
    /// vt of the instruction in hand, as its element has it.
    spread: Vector,
    /// The end of the stretch it is on, in halves of CPU cycles: an instruction takes three of them.
    until: u64,
    /// Instructions left in it.
    left: u64,
    /// Its next program is the check in the 6105's boot code, still to come.
    pub checks: bool,
}
snapshot!(Rsp {
    next: u64,
    pc: u32,
    after: u32,
    r: [u32; 64],
    v: [Vector; 32],
    unit: Unit,
    spread: Vector,
    until: u64,
    left: u64,
    checks: bool,
});

/// What the 6105's boot code leaves in the RSP's registers. It takes its program for the RSP
/// apart with the boot ROM's words for a key, and those are not here; so the program is not run,
/// and this is what a run of it ends with. A game like Ocarina of Time looks at it with its first
/// task: where it is wrong, later tasks now and then write over its memory. The first counts how
/// long the cartridge's first megabyte takes, and may be 0x4C000 to 0x4FFFF. The rest it leaves is
/// left out, as Ocarina of Time doesn't look at it: three vectors that go by the game's first
/// instructions, some words in RDRAM and the semaphore.
const CHECKED: [(usize, u32); 3] = [(5, 0x4_E000), (3, 0x240), (11, 0x3D8)];
/// And two registers have words of the boot code itself, which is in the RSP's data memory: from
/// where in there.
const CHECKED_WORDS: [(usize, usize); 2] = [(4, 0x40), (6, 0x520)];

/// Cycles more that a round of a loop takes which waits for the semaphore: two until the branch
/// has what was read, and one for going back. The 6105's boot code measures a transfer by it. Each
/// read that finds it taken counts as such a round, whatever follows it.
const SEMAPHORE_WAIT: u64 = 3;

/// Where the program is while `run` has it: in the host's registers and not in memory.
#[derive(Clone, Copy)]
struct Flow {
    pc: u32,
    after: u32,
    left: u64,
}

/// What an instruction can reach outside the RSP.
pub struct Around<'a> {
    pub sp: &'a mut Sp,
    pub dp: &'a mut Dp,
    pub mi: &'a mut Mi,
    pub ram: &'a mut Rdram,
}

/// Does the same for many kinds, each with its kind as a constant: what is asked about it is
/// settled when this is compiled, and there is one jump for an instruction, not two. The braces
/// have the kinds done as they are; every kind is in one or the other, so none is checked for.
macro_rules! one_by_one {
    ($op:ident; { $($plain:tt)* } $($call:expr => $($kind:ident)*;)*) => {
        match $op.kind {
            $($plain)*
            $($(Kind::$kind => {
                let $op = Op { kind: Kind::$kind, ..$op };
                $call;
            })*)*
        }
    };
}

impl Rsp {
    pub fn new() -> Self {
        Self {
            next: NEVER,
            pc: 0,
            after: 4,
            r: [0; 64],
            v: [[0; 8]; 32],
            unit: Unit::default(),
            spread: [0; 8],
            until: 0,
            left: 0,
            checks: false,
        }
    }

    pub fn jump(&mut self, pc: u32) {
        self.pc = pc & 0xFFC;
        self.after = (self.pc + 4) & 0xFFC;
    }

    /// Whether a state left it as it can be, `halted` or not.
    pub fn sane(&self, halted: bool, now: u64) -> bool {
        let soon = self.next.abs_diff(now) <= SLICE && (self.until / 2).abs_diff(now) <= CLOCK;
        self.pc <= 0xFFC && self.after <= 0xFFC && self.left == 0 && {
            if halted { self.next == NEVER } else { soon }
        }
    }

    /// Halts with what the 6105's program leaves, at the first start after a cold boot with that
    /// chip: its boot code does nothing else with the RSP before.
    pub fn check(&mut self, sp: &mut Sp) {
        if std::mem::take(&mut self.checks) {
            for (register, value) in CHECKED {
                self.r[register] = value;
            }
            for (register, at) in CHECKED_WORDS {
                self.r[register] = u32::from_be_bytes(sp.memory[at..at + 4].try_into().unwrap());
            }
            sp.status |= HALTED | BROKE;
        }
    }

    /// Lets it go at `now`.
    pub fn start(&mut self, now: u64) {
        self.until = now * 2;
        self.next = now + SLICE;
    }

    /// Runs up to `now`, or until it halts. An instruction a cycle: a guess that has neither the
    /// pairs it can do at once nor the waits for results.
    pub fn run(&mut self, now: u64, around: &mut Around) {
        while around.sp.status & HALTED == 0 {
            self.left = (now * 2).saturating_sub(self.until) / 3;
            if around.sp.queued() {
                // The next transfer copies once the one in hand is over: not before, nor after.
                around.sp.settle(self.until / 2, around.ram);
                let over = around.sp.next.saturating_mul(2).saturating_sub(self.until);
                self.left = self.left.min(over.div_ceil(3));
            }
            if self.left == 0 {
                break;
            }
            if around.sp.status & SINGLE_STEP != 0 {
                self.left = 1;
                around.sp.status |= HALTED;
            }
            self.until += self.left * 3;
            let mut flow = Flow { pc: self.pc, after: self.after, left: self.left };
            while flow.left != 0 {
                let (ops, memory) = around.sp.parts();
                if let Some((op, pc)) = self.inside(ops, memory, &mut flow) {
                    self.outside(op, pc, &mut flow, around);
                }
            }
            (self.pc, self.after, self.left) = (flow.pc, flow.after, flow.left);
        }
        self.next = if around.sp.status & HALTED != 0 { NEVER } else { now + SLICE };
    }

    /// Has `run` look again at what the RSP is to do.
    fn pause(&mut self, flow: &mut Flow) {
        self.until -= flow.left * 3;
        flow.left = 0;
    }

    /// The time an instruction is done at, in CPU cycles.
    fn now(&self, flow: &Flow) -> u64 {
        (self.until - flow.left * 3) / 2
    }

    #[inline(always)]
    fn set(&mut self, op: Op, value: u32) {
        self.r[op.rd as usize & 63] = value;
    }

    #[inline(always)]
    fn branch(&mut self, op: Op, flow: &mut Flow, taken: bool) {
        // Linking ones link either way; to the rest rd is nowhere.
        self.set(op, flow.after);
        if taken {
            flow.after = op.imm;
        }
    }

    /// Runs with nothing but the RSP's own registers and memories, which stay at hand: up to the
    /// end of the stretch, or to an instruction that takes more. That one is still to be done.
    #[inline(always)]
    fn inside(
        &mut self,
        ops: &[Op; 0x400],
        memory: &mut Memory,
        flow: &mut Flow,
    ) -> Option<(Op, u32)> {
        let mut at = *flow;
        let left_to_do = loop {
            at.left -= 1;
            let pc = at.pc;
            let op = ops[(pc as usize / 4) & 0x3FF];
            at.pc = at.after;
            at.after = (at.after + 4) & 0xFFC;
            if !self.execute(op, &mut at, memory) {
                break Some((op, pc));
            }
            if at.left == 0 {
                break None;
            }
        };
        *flow = at;
        left_to_do
    }

    /// Leaves out the rounds of a loop that only waits for a transfer, where `op` at `pc` has just
    /// read that there is one: a branch back to it, and nothing after that. Until it is over every
    /// round is the same, so the last one is taken for this.
    fn wait(&mut self, op: Op, pc: u32, flow: &mut Flow, sp: &Sp) {
        let next = [(pc + 4) & 0xFFC, (pc + 8) & 0xFFC];
        let branch = sp.op(next[0]);
        let waits = [flow.pc, flow.after] == next
            && (branch.kind, branch.imm) == (Kind::Bne, pc)
            && (branch.rs, branch.rt) == (op.rd, 0)
            && sp.op(next[1]).kind == Kind::Nop;
        if waits {
            // In halves of cycles: it reads the same as long as it is not yet over then.
            let now = self.until - flow.left * 3;
            let rounds = (sp.next.saturating_mul(2) - 1).saturating_sub(now) / 9;
            let rounds = rounds.min(flow.left / 3);
            flow.left -= rounds * 3;
            if rounds != 0 {
                // What the branches leave where nothing reads it, but states have it.
                self.set(branch, (pc + 12) & 0xFFC);
            }
        }
    }

    /// The instructions that reach past the RSP.
    #[inline(never)]
    fn outside(&mut self, op: Op, pc: u32, flow: &mut Flow, around: &mut Around) {
        let imm = op.imm;
        let rt = self.r[op.rt as usize & 63];
        match op.kind {
            Kind::Unknown => {
                around.sp.decode(pc);
                *flow = Flow { pc, after: flow.pc, left: flow.left + 1 };
            }
            Kind::Break => {
                around.sp.status |= HALTED | BROKE;
                if around.sp.status & INTERRUPT_ON_BREAK != 0 {
                    around.mi.raise(Interrupt::Sp);
                }
                self.pause(flow);
            }

            Kind::Mfc0 => {
                let now = self.now(flow);
                let value = match imm {
                    0..8 => around.sp.register(imm, now, around.ram),
                    _ => around.dp.read(imm - 8, now),
                };
                if imm == 7 && value != 0 {
                    // What goes past the end of the stretch is off the next one.
                    let here = SEMAPHORE_WAIT.min(flow.left);
                    flow.left -= here;
                    self.until += (SEMAPHORE_WAIT - here) * 3;
                }
                // The two that say whether a transfer is on.
                if matches!(imm, 5 | 6) && value != 0 {
                    self.wait(op, pc, flow, around.sp);
                }
                self.set(op, value);
            }
            Kind::Mtc0 => {
                let now = self.now(flow);
                match imm {
                    0..8 => {
                        around.sp.set_register(imm, rt, now, around.ram, around.mi);
                        // It may have halted itself, or have a transfer to wait for.
                        self.pause(flow);
                    }
                    _ => {
                        around.dp.write(imm - 8, rt, now);
                        around.dp.run(now, &around.sp.memory[..], around.ram, around.mi);
                    }
                }
            }
            _ => {}
        }
    }

    /// Whether the instruction is done: it isn't, and nothing is, if it takes `outside`.
    #[inline(always)]
    fn execute(&mut self, op: Op, flow: &mut Flow, memory: &mut Memory) -> bool {
        let imm = op.imm;
        // Only where one is wanted, as each instruction asks for the least it can.
        macro_rules! rs {
            () => {
                self.r[op.rs as usize & 63]
            };
        }
        macro_rules! rt {
            () => {
                self.r[op.rt as usize & 63]
            };
        }
        macro_rules! address {
            () => {
                rs!().wrapping_add(imm)
            };
        }
        one_by_one!(op; {
            Kind::Unknown | Kind::Break | Kind::Mfc0 | Kind::Mtc0 => return false,
            Kind::Nop => {}
            Kind::Sll => self.set(op, rt!() << (imm & 31)),
            Kind::Srl => self.set(op, rt!() >> (imm & 31)),
            Kind::Sra => self.set(op, (rt!() as i32 >> (imm & 31)) as u32),
            Kind::Sllv => self.set(op, rt!() << (rs!() & 31)),
            Kind::Srlv => self.set(op, rt!() >> (rs!() & 31)),
            Kind::Srav => self.set(op, (rt!() as i32 >> (rs!() & 31)) as u32),
            Kind::Add => self.set(op, rs!().wrapping_add(rt!())),
            Kind::Sub => self.set(op, rs!().wrapping_sub(rt!())),
            Kind::And => self.set(op, rs!() & rt!()),
            Kind::Or => self.set(op, rs!() | rt!()),
            Kind::Xor => self.set(op, rs!() ^ rt!()),
            Kind::Nor => self.set(op, !(rs!() | rt!())),
            Kind::Slt => self.set(op, ((rs!() as i32) < rt!() as i32) as u32),
            Kind::Sltu => self.set(op, (rs!() < rt!()) as u32),
            Kind::Addi => self.set(op, address!()),
            Kind::Slti => self.set(op, ((rs!() as i32) < imm as i32) as u32),
            Kind::Sltiu => self.set(op, (rs!() < imm) as u32),
            Kind::Andi => self.set(op, rs!() & imm),
            Kind::Ori => self.set(op, rs!() | imm),
            Kind::Xori => self.set(op, rs!() ^ imm),
            Kind::Lui => self.set(op, imm),

            Kind::J | Kind::Jal => self.branch(op, flow, true),
            Kind::Jr => flow.after = rs!() & 0xFFC,
            Kind::Jalr => {
                // Both may be the same register.
                let to = rs!() & 0xFFC;
                self.set(op, flow.after);
                flow.after = to;
            }
            Kind::Beq => self.branch(op, flow, rs!() == rt!()),
            Kind::Bne => self.branch(op, flow, rs!() != rt!()),
            Kind::Blez => self.branch(op, flow, rs!() as i32 <= 0),
            Kind::Bgtz => self.branch(op, flow, rs!() as i32 > 0),
            Kind::Bltz | Kind::Bltzal => self.branch(op, flow, (rs!() as i32) < 0),
            Kind::Bgez | Kind::Bgezal => self.branch(op, flow, rs!() as i32 >= 0),

            Kind::Lb => {
                let [byte] = read(memory, address!());
                self.set(op, byte as i8 as u32);
            }
            Kind::Lbu => {
                let [byte] = read(memory, address!());
                self.set(op, byte as u32);
            }
            Kind::Lh => {
                let half = i16::from_be_bytes(read(memory, address!()));
                self.set(op, half as u32);
            }
            Kind::Lhu => {
                let half = u16::from_be_bytes(read(memory, address!()));
                self.set(op, half as u32);
            }
            Kind::Lw => {
                let word = u32::from_be_bytes(read(memory, address!()));
                self.set(op, word);
            }
            Kind::Sb => write(memory, address!(), [rt!() as u8]),
            Kind::Sh => write(memory, address!(), (rt!() as u16).to_be_bytes()),
            Kind::Sw => write(memory, address!(), rt!().to_be_bytes()),

            Kind::Mfc2 => {
                let v = &self.v[op.rs as usize & 31];
                let byte = |at: u32| v[(at as usize / 2) & 7].to_be_bytes()[at as usize & 1];
                let half = i16::from_be_bytes([byte(imm), byte(imm + 1)]);
                self.set(op, half as u32);
            }
            Kind::Mtc2 => {
                let v = &mut self.v[op.rd as usize & 31];
                let lane = (imm as usize / 2) & 7;
                if imm & 1 == 0 {
                    v[lane] = rt!() as u16;
                } else {
                    v[lane] = v[lane] & 0xFF00 | rt!() as u16 >> 8;
                    // The lower byte is lost past the end.
                    if lane < 7 {
                        v[lane + 1] = v[lane + 1] & 0xFF | (rt!() as u16) << 8;
                    }
                }
            }
            Kind::Cfc2 => {
                let unit = &self.unit;
                let value = match op.rs & 3 {
                    0 => bits(&unit.carry) | bits(&unit.unequal) << 8,
                    1 => bits(&unit.compare) | bits(&unit.clip) << 8,
                    _ => bits(&unit.minus_one),
                };
                self.set(op, value as i16 as u32);
            }
            Kind::Ctc2 => {
                let unit = &mut self.unit;
                match op.rd & 3 {
                    0 => (unit.carry, unit.unequal) = (lanes(rt!()), lanes(rt!() >> 8)),
                    1 => (unit.compare, unit.clip) = (lanes(rt!()), lanes(rt!() >> 8)),
                    _ => unit.minus_one = lanes(rt!()),
                }
            }

            Kind::Ltv => self.load_diagonal(memory, op),
            Kind::Stv => self.store_diagonal(memory, op),
            Kind::Vmov => self.move_lane(op),
            Kind::Vrcp | Kind::Vrcpl | Kind::Vrcph | Kind::Vrsq | Kind::Vrsql | Kind::Vrsqh => {
                self.divide(op);
            }
        }
            self.load_vector(memory, op) =>
                Lbv Lsv Llv Ldv Lqv Lrv Lpv Luv Lhv Lfv;
            self.store_vector(memory, op) =>
                Sbv Ssv Slv Sdv Sqv Srv Spv Suv Shv Sfv Swv;
            self.calculate(op) =>
                Vmulf Vmulu Vrndp Vmulq Vmudl Vmudm Vmudn Vmudh
                Vmacf Vmacu Vrndn Vmacq Vmadl Vmadm Vmadn Vmadh
                Vadd Vsub Vabs Vaddc Vsubc Vsar Vlt Veq Vne Vge Vcl Vch Vcr Vmrg
                Vand Vnand Vor Vnor Vxor Vnxor Vzero;
        );
        true
    }
}
