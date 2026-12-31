//! The common instructions in the common case, with what changes at each of them in the host's
//! registers. Whatever is not here, or doesn't go as expected, is left to `Cpu::step` before
//! any of it is done.

use super::decode::{Kind, Op};
use super::{Cpu, KSEG0, status};
use crate::Bus;

#[inline(always)]
fn extend(value: u32) -> u64 {
    value as i32 as u64
}

/// Does the same for many kinds, each with its kind as a constant, so that what is asked about it
/// is settled when this is compiled. The braces have the kinds done as they are.
macro_rules! one_by_one {
    ($op:ident; { $($plain:tt)* } $($call:expr => $($kind:ident)*;)*) => {
        match $op.kind {
            $($(Kind::$kind => {
                let $op = Op { kind: Kind::$kind, ..$op };
                $call;
            })*)*
            $($plain)*
        }
    };
}

impl Cpu {
    /// Runs until `bus.stop_at`, or to an instruction that is for `step`: whether there is one.
    /// It is then to be done whatever the time, as fetching it may have been what took it.
    #[inline(always)]
    pub(super) fn run_quick(&mut self, bus: &mut Bus) -> bool {
        let stop_at = bus.stop_at;
        let direct = self.direct;
        let fpu = self.status & status::CU1 != 0;
        // The line in hand, and how far from it in RDRAM it is.
        let (mut line, mut away) = (self.line, (self.line_at as u64).wrapping_sub(self.line));
        let (mut at, mut pc, mut next, mut slot) = (self.at, self.pc, self.next, self.slot);
        let mut now = bus.now;
        let is_left = loop {
            if now >= stop_at {
                break false;
            }
            if (pc ^ line) & !0x1C != 0 {
                let physical = pc.wrapping_sub(KSEG0);
                if physical >= direct || physical & 3 != 0 {
                    break true;
                }
                now += self.caches.fetch(pc, physical as u32);
                line = pc & !0x1F;
                away = KSEG0.wrapping_neg();
            }
            let op = bus.ram.op(pc.wrapping_add(away) as usize);
            let mut then = next.wrapping_add(4);
            // One more behind, and not a branch yet.
            let mut slots = slot << 1;
            macro_rules! load {
                ($type:ty, |$value:ident| $then:expr) => {{
                    let address = self.address(op);
                    let physical = address.wrapping_sub(KSEG0);
                    if physical >= direct || physical as usize & (size_of::<$type>() - 1) != 0 {
                        break true;
                    }
                    now += self.caches.data(address, physical as u32, false);
                    let $value = <$type>::from_be_bytes(bus.ram.look(physical as usize));
                    $then;
                }};
            }
            macro_rules! store {
                ($value:expr) => {{
                    let address = self.address(op);
                    let physical = address.wrapping_sub(KSEG0);
                    let value = $value;
                    if physical >= direct || physical as usize & (size_of_val(&value) - 1) != 0 {
                        break true;
                    }
                    now += self.caches.data(address, physical as u32, true);
                    bus.ram.write(physical as usize, value.to_be_bytes());
                }};
            }
            macro_rules! go {
                ($to:expr) => {{
                    let to = $to;
                    // Waiting for an interrupt.
                    if to == pc {
                        break true;
                    }
                    then = to;
                    slots |= 1;
                    self.branch_at = pc;
                }};
            }
            macro_rules! branch {
                ($taken:expr) => {
                    if $taken {
                        go!(next.wrapping_add(extend(op.imm)));
                    } else {
                        slots |= 1;
                        self.branch_at = pc;
                    }
                };
            }
            macro_rules! likely {
                ($taken:expr) => {
                    if $taken {
                        go!(next.wrapping_add(extend(op.imm)));
                    } else {
                        break true;
                    }
                };
            }
            let rt = || self.r[op.rt as usize & 63];
            one_by_one!(op; {
                Kind::Nop => {}
                Kind::J => go!(next & !0xFFF_FFFF | op.imm as u64),
                Kind::Jal => {
                    go!(next & !0xFFF_FFFF | op.imm as u64);
                    self.r[31] = next.wrapping_add(4);
                }
                Kind::Jr => go!(self.r[op.rs as usize & 63]),
                Kind::Lb => load!(i8, |value| self.set(op, value as u64)),
                Kind::Lbu => load!(u8, |value| self.set(op, value as u64)),
                Kind::Lh => load!(i16, |value| self.set(op, value as u64)),
                Kind::Lhu => load!(u16, |value| self.set(op, value as u64)),
                Kind::Lw => load!(i32, |value| self.set(op, value as u64)),
                Kind::Ld => load!(u64, |value| self.set(op, value)),
                Kind::Sb => store!(rt() as u8),
                Kind::Sh => store!(rt() as u16),
                Kind::Sw => store!(rt() as u32),
                Kind::Sd => store!(rt()),
                Kind::Lwc1 if fpu => load!(u32, |value| self.set_word(op.rd, value)),
                Kind::Swc1 if fpu => store!(self.word(op.rt)),
                Kind::Mtc1 if fpu => self.set_word(op.rd, rt() as u32),
                Kind::Mfc1 if fpu => self.set(op, extend(self.word(op.rs))),
                Kind::AddS | Kind::SubS | Kind::MulS | Kind::CmpS | Kind::CvtWS if fpu => {
                    match self.single(op) {
                        Some(time) => now += time,
                        None => break true,
                    }
                }
                Kind::Bc1f if fpu => branch!(!self.condition()),
                Kind::Bc1t if fpu => branch!(self.condition()),
                _ => break true,
            }
                self.set(op, self.worked_out(op)) =>
                    Sll Srl Sra Addu Subu And Or Slt Sltu Addiu Slti Sltiu Andi Ori Xori Lui
                    Mflo Mfhi;
                branch!(self.holds(op)) => Beq Bne Blez Bgtz Bltz Bgez;
                likely!(self.holds(op)) => Beql Bnel Blezl Bgtzl Bltzl Bgezl;
            );
            at = pc;
            slot = slots;
            (pc, next) = (next, then);
            now += 1;
        };
        (self.line, self.line_at) = (line, line.wrapping_add(away) as usize);
        (self.at, self.pc, self.next, self.slot) = (at, pc, next, slot);
        bus.now = now;
        is_left
    }

    /// What an instruction gives that needs nothing but registers.
    #[inline(always)]
    pub(super) fn worked_out(&self, op: Op) -> u64 {
        let imm = extend(op.imm);
        let rs = || self.r[op.rs as usize & 63];
        let rt = || self.r[op.rt as usize & 63];
        match op.kind {
            Kind::Sll => extend((rt() as u32) << (op.imm & 31)),
            Kind::Srl => extend(rt() as u32 >> (op.imm & 31)),
            // Bits above the word do move in.
            Kind::Sra => extend((rt() as i64 >> (op.imm & 31)) as u32),
            Kind::Addu => extend((rs() as u32).wrapping_add(rt() as u32)),
            Kind::Subu => extend((rs() as u32).wrapping_sub(rt() as u32)),
            Kind::Addiu => extend((rs() as u32).wrapping_add(op.imm)),
            Kind::And => rs() & rt(),
            Kind::Or => rs() | rt(),
            Kind::Andi => rs() & op.imm as u64,
            Kind::Ori => rs() | op.imm as u64,
            Kind::Xori => rs() ^ op.imm as u64,
            Kind::Lui => imm,
            Kind::Slt => ((rs() as i64) < rt() as i64) as u64,
            Kind::Sltu => (rs() < rt()) as u64,
            Kind::Slti => ((rs() as i64) < imm as i64) as u64,
            Kind::Sltiu => (rs() < imm) as u64,
            Kind::Mfhi => self.hi,
            Kind::Mflo => self.lo,
            _ => unreachable!(),
        }
    }

    /// Whether a branch is taken.
    #[inline(always)]
    pub(super) fn holds(&self, op: Op) -> bool {
        let rs = self.r[op.rs as usize & 63];
        let rt = || self.r[op.rt as usize & 63];
        match op.kind {
            Kind::Beq | Kind::Beql => rs == rt(),
            Kind::Bne | Kind::Bnel => rs != rt(),
            Kind::Blez | Kind::Blezl => rs as i64 <= 0,
            Kind::Bgtz | Kind::Bgtzl => rs as i64 > 0,
            Kind::Bltz | Kind::Bltzl => (rs as i64) < 0,
            Kind::Bgez | Kind::Bgezl => rs as i64 >= 0,
            _ => unreachable!(),
        }
    }
}
