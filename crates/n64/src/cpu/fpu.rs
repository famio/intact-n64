//! Coprocessor 1: the FPU's registers, and its instructions' way through `float`.

use super::decode::{AS_SET, Kind, Op};
use super::float::{self, Float, Outcome, Rules, UNIMPLEMENTED};
use super::{Cpu, Exception, status};
use crate::Bus;

/// The FCSR's compare result, and the bit that flushes tiny results.
const CONDITION: u32 = 1 << 23;
const FLUSH: u32 = 1 << 24;
const CAUSES: u32 = 0x3F << 12;
/// What can be written: all fields but the unused bits.
const WRITABLE: u32 = 0x0183_FFFF;

/// Cycles past the first, by operation, as NEC's manual has them.
const ADD: u64 = 2;
const MULTIPLY_S: u64 = 4;
const MULTIPLY_D: u64 = 7;
const DIVIDE_S: u64 = 28;
const DIVIDE_D: u64 = 57;
const CONVERT: u64 = 4;

/// What goes into the registers' 64 bits, and comes out of them.
trait Held: Copy {
    fn hold(self) -> u64;
    fn from_held(bits: u64) -> Self;
}

macro_rules! held {
    ($($type:ty, |$value:ident| $hold:expr, |$bits:ident| $from:expr;)*) => {
        $(impl Held for $type {
            #[inline(always)]
            fn hold(self) -> u64 {
                let $value = self;
                $hold
            }
            #[inline(always)]
            fn from_held($bits: u64) -> Self {
                $from
            }
        })*
    };
}

// A single or a word clears the upper half.
held! {
    f32, |value| value.to_bits() as u64, |bits| f32::from_bits(bits as u32);
    f64, |value| value.to_bits(), |bits| f64::from_bits(bits);
    i32, |value| value as u32 as u64, |bits| bits as i32;
    i64, |value| value as u64, |bits| bits as i64;
}

/// An outcome as the registers have it.
#[inline(always)]
fn held<T: Held>((value, causes): Outcome<T>) -> Outcome<u64> {
    (value.hold(), causes)
}

impl Cpu {
    fn full(&self) -> bool {
        self.status & status::FR != 0
    }

    /// The first operand. With only 16 registers of 64 bits, its number's lowest bit is not
    /// looked at; the second operand's and the result's are.
    #[inline(always)]
    fn fs<T: Held>(&self, op: Op) -> T {
        T::from_held(self.f[self.long(op.rs)])
    }

    #[inline(always)]
    fn ft<T: Held>(&self, op: Op) -> T {
        T::from_held(self.f[op.rt as usize & 31])
    }

    fn rules(&self) -> Rules {
        Rules { mode: self.fcsr & 3, flush: self.fcsr & FLUSH != 0 && self.fcsr >> 7 & 3 == 0 }
    }

    /// Writes an operation's result down, or takes the exception it caused.
    #[inline(always)]
    fn conclude<T: Held>(&mut self, op: Op, (value, causes): Outcome<T>) {
        self.fcsr &= !CAUSES;
        if causes != 0 && !self.note(causes) {
            return;
        }
        self.f[op.rd as usize & 31] = value.hold();
    }

    /// Whether the operation goes on after these causes.
    fn note(&mut self, causes: u32) -> bool {
        self.fcsr |= causes << 12;
        // There is no way to not trap on what is not implemented.
        if causes & (self.fcsr >> 7 & 0x1F | UNIMPLEMENTED) != 0 {
            self.raise(Exception::Float);
            return false;
        }
        self.fcsr |= causes << 2;
        true
    }

    #[inline(always)]
    fn sum<F: Float + Held>(&mut self, bus: &mut Bus, op: Op, minus: bool) {
        let (a, b): (F, F) = (self.fs(op), self.ft(op));
        let rules = self.rules();
        bus.now += ADD;
        let outcome = if minus { float::sub(a, b, rules) } else { float::add(a, b, rules) };
        self.conclude(op, outcome);
    }

    #[inline(always)]
    fn compare<F: Float + Held>(&mut self, op: Op) {
        let (holds, causes) = float::compare::<F>(self.fs(op), self.ft(op), op.imm);
        self.fcsr &= !CAUSES;
        if causes == 0 || self.note(causes) {
            self.fcsr = self.fcsr & !CONDITION | if holds { CONDITION } else { 0 };
        }
    }

    #[inline(always)]
    pub(super) fn cop1(&mut self, bus: &mut Bus, op: Op) {
        if self.status & status::CU1 == 0 {
            return self.coprocessor_unusable(1);
        }
        let mode = if op.imm == AS_SET { self.fcsr & 3 } else { op.imm };
        let rt = self.r[op.rt as usize & 63];
        match op.kind {
            Kind::Lwc1 => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set_word(op.rd, u32::from_be_bytes(value));
                }
            }
            Kind::Swc1 => {
                let value = self.word(op.rt) as u64;
                self.store::<4>(bus, self.address(op), value);
            }
            Kind::Ldc1 => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.f[self.long(op.rd)] = u64::from_be_bytes(value);
                }
            }
            Kind::Sdc1 => {
                let value = self.f[self.long(op.rt)];
                self.store::<8>(bus, self.address(op), value);
            }
            Kind::Mfc1 => self.r[op.rd as usize & 63] = self.word(op.rs) as i32 as u64,
            Kind::Dmfc1 => self.r[op.rd as usize & 63] = self.f[self.long(op.rs)],
            Kind::Mtc1 => self.set_word(op.rd, rt as u32),
            Kind::Dmtc1 => self.f[self.long(op.rd)] = rt,
            Kind::Cfc1 => {
                // The FPU's revision, and its control and status register.
                let value = match op.rs {
                    0 => 0xA00,
                    31 => self.fcsr,
                    _ => 0,
                };
                self.r[op.rd as usize & 63] = value as i32 as u64;
            }
            Kind::Ctc1 if op.rd == 31 => {
                self.fcsr = rt as u32 & WRITABLE;
                let enabled = self.fcsr >> 7 & 0x1F | UNIMPLEMENTED;
                if self.fcsr >> 12 & 0x3F & enabled != 0 {
                    self.raise(Exception::Float);
                }
            }
            Kind::Ctc1 => {}
            Kind::Bc1f => self.branch(bus, op, !self.condition()),
            Kind::Bc1t => self.branch(bus, op, self.condition()),
            Kind::Bc1fl => self.branch_likely(bus, op, !self.condition()),
            Kind::Bc1tl => self.branch_likely(bus, op, self.condition()),

            Kind::AddS => self.sum::<f32>(bus, op, false),
            Kind::SubS => self.sum::<f32>(bus, op, true),
            Kind::AddD => self.sum::<f64>(bus, op, false),
            Kind::SubD => self.sum::<f64>(bus, op, true),
            Kind::MulS => {
                bus.now += MULTIPLY_S;
                self.conclude(op, float::mul::<f32>(self.fs(op), self.ft(op), self.rules()));
            }
            Kind::MulD => {
                bus.now += MULTIPLY_D;
                self.conclude(op, float::mul::<f64>(self.fs(op), self.ft(op), self.rules()));
            }
            Kind::DivS => {
                bus.now += DIVIDE_S;
                self.conclude(op, float::div::<f32>(self.fs(op), self.ft(op), self.rules()));
            }
            Kind::DivD => {
                bus.now += DIVIDE_D;
                self.conclude(op, float::div::<f64>(self.fs(op), self.ft(op), self.rules()));
            }
            Kind::SqrtS => {
                bus.now += DIVIDE_S;
                self.conclude(op, float::sqrt::<f32>(self.fs(op), self.rules()));
            }
            Kind::SqrtD => {
                bus.now += DIVIDE_D;
                self.conclude(op, float::sqrt::<f64>(self.fs(op), self.rules()));
            }
            Kind::AbsS => self.conclude(op, float::set_sign::<f32>(self.fs(op), false)),
            Kind::AbsD => self.conclude(op, float::set_sign::<f64>(self.fs(op), false)),
            Kind::NegS => {
                let value: f32 = self.fs(op);
                self.conclude(op, float::set_sign(value, !value.negative()));
            }
            Kind::NegD => {
                let value: f64 = self.fs(op);
                self.conclude(op, float::set_sign(value, !value.negative()));
            }
            // A move is no arithmetic: all 64 bits, and the causes stay.
            Kind::MovS | Kind::MovD => self.f[op.rd as usize & 31] = self.fs(op),
            Kind::CmpS => self.compare::<f32>(op),
            Kind::CmpD => self.compare::<f64>(op),

            Kind::CvtSD => {
                bus.now += CONVERT - 3;
                self.conclude(op, float::narrow(self.fs(op), self.rules()));
            }
            Kind::CvtDS => self.conclude(op, float::widen(self.fs(op))),
            Kind::CvtSW => {
                bus.now += CONVERT;
                let value: i32 = self.fs(op);
                self.conclude(op, float::single_of(value as i64, self.rules()));
            }
            Kind::CvtDW => {
                bus.now += CONVERT;
                let value: i32 = self.fs(op);
                self.conclude(op, float::double_of(value as i64, self.rules()));
            }
            Kind::CvtSL => {
                bus.now += CONVERT;
                let value: i64 = self.fs(op);
                if float::long_fits(value) {
                    self.conclude(op, float::single_of(value, self.rules()));
                } else {
                    self.conclude(op, (0.0_f32, UNIMPLEMENTED));
                }
            }
            Kind::CvtDL => {
                bus.now += CONVERT;
                let value: i64 = self.fs(op);
                if float::long_fits(value) {
                    self.conclude(op, float::double_of(value, self.rules()));
                } else {
                    self.conclude(op, (0.0_f64, UNIMPLEMENTED));
                }
            }
            Kind::CvtWS | Kind::CvtLS => {
                bus.now += CONVERT;
                let value: f32 = self.fs(op);
                self.make_whole(op, value as f64, value.is_denormal(), mode);
            }
            Kind::CvtWD | Kind::CvtLD => {
                bus.now += CONVERT;
                let value: f64 = self.fs(op);
                self.make_whole(op, value, value.is_denormal(), mode);
            }
            // The FPU's own way to say it knows no such instruction.
            _ => self.conclude(op, (0_u64, UNIMPLEMENTED)),
        }
    }

    #[inline(always)]
    pub(super) fn condition(&self) -> bool {
        self.fcsr & CONDITION != 0
    }

    /// The common ones for singles, unless they come to an exception: then nothing is done. How
    /// long it takes past the first cycle.
    #[inline(always)]
    pub(super) fn single(&mut self, op: Op) -> Option<u64> {
        let rules = self.rules();
        let (a, b): (f32, f32) = (self.fs(op), self.ft(op));
        let ((result, causes), time) = match op.kind {
            Kind::AddS => (held(float::add(a, b, rules)), ADD),
            Kind::SubS => (held(float::sub(a, b, rules)), ADD),
            Kind::MulS => (held(float::mul(a, b, rules)), MULTIPLY_S),
            Kind::CvtWS => {
                let mode = if op.imm == AS_SET { self.fcsr & 3 } else { op.imm };
                (held(float::to_word(a as f64, a.is_denormal(), mode)), CONVERT)
            }
            _ => {
                let (holds, causes) = float::compare(a, b, op.imm);
                ((if holds { CONDITION as u64 } else { 0 }, causes), 0)
            }
        };
        if causes & (self.fcsr >> 7 & 0x1F | UNIMPLEMENTED) != 0 {
            return None;
        }
        self.fcsr = self.fcsr & !CAUSES | causes << 12 | causes << 2;
        if op.kind == Kind::CmpS {
            self.fcsr = self.fcsr & !CONDITION | result as u32;
        } else {
            self.f[op.rd as usize & 31] = result;
        }
        Some(time)
    }

    fn make_whole(&mut self, op: Op, value: f64, denormal: bool, mode: u32) {
        if matches!(op.kind, Kind::CvtWS | Kind::CvtWD) {
            self.conclude(op, float::to_word(value, denormal, mode));
        } else {
            self.conclude(op, float::to_long(value, denormal, mode));
        }
    }

    /// The register that holds a doubleword of this number: with 16 registers, an even one.
    #[inline(always)]
    fn long(&self, register: u8) -> usize {
        // Masked first, so that the compiler takes it out of an `Op` in one step.
        let register = register as usize & 31;
        register & (0x1E | self.full() as usize)
    }

    /// A register's word: with 16 registers, an odd number is the upper half of the one before.
    #[inline(always)]
    pub(super) fn word(&self, register: u8) -> u32 {
        let value = self.f[self.long(register)];
        if !self.full() && register & 1 != 0 { (value >> 32) as u32 } else { value as u32 }
    }

    /// The other half stays as it is.
    #[inline(always)]
    pub(super) fn set_word(&mut self, register: u8, word: u32) {
        let upper = !self.full() && register & 1 != 0;
        let at = self.long(register);
        let old = self.f[at];
        self.f[at] = if upper {
            (word as u64) << 32 | old & 0xFFFF_FFFF
        } else {
            old & !0xFFFF_FFFF | word as u64
        };
    }
}

impl Held for u64 {
    fn hold(self) -> u64 {
        self
    }
    fn from_held(bits: u64) -> Self {
        bits
    }
}
