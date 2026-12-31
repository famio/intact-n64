//! What each instruction does.

use super::decode::{Kind, Op};
use super::{Cpu, Exception};
use crate::Bus;

/// Cycles past the first that the integer unit is busy with a product or a quotient.
const MULTIPLY: u64 = 4;
const MULTIPLY_LONG: u64 = 7;
const DIVIDE: u64 = 36;
const DIVIDE_LONG: u64 = 68;

#[inline(always)]
fn extend(value: u32) -> u64 {
    value as i32 as u64
}

impl Cpu {
    #[inline(always)]
    pub(super) fn set(&mut self, op: Op, value: u64) {
        self.r[op.rd as usize & 63] = value;
    }

    #[inline(always)]
    pub(super) fn address(&self, op: Op) -> u64 {
        self.r[op.rs as usize & 63].wrapping_add(extend(op.imm))
    }

    #[inline(always)]
    pub(super) fn execute(&mut self, bus: &mut Bus, op: Op) {
        let imm = extend(op.imm);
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
        match op.kind {
            Kind::Unknown => self.decode(bus),
            Kind::Nop => {}
            Kind::Reserved => self.raise(Exception::Reserved),

            Kind::Sll | Kind::Srl | Kind::Sra | Kind::Addu | Kind::Subu | Kind::And | Kind::Or
            | Kind::Slt | Kind::Sltu | Kind::Addiu | Kind::Slti | Kind::Sltiu | Kind::Andi
            | Kind::Ori | Kind::Xori | Kind::Lui | Kind::Mfhi | Kind::Mflo => {
                self.set(op, self.worked_out(op));
            }
            Kind::Beq | Kind::Bne | Kind::Blez | Kind::Bgtz | Kind::Bltz | Kind::Bgez => {
                self.branch(bus, op, self.holds(op));
            }

            Kind::Sllv => self.set(op, extend((rt!() as u32) << (rs!() & 31))),
            Kind::Srlv => self.set(op, extend(rt!() as u32 >> (rs!() & 31))),
            Kind::Srav => self.set(op, extend((rt!() as i64 >> (rs!() & 31)) as u32)),
            Kind::Dsll => self.set(op, rt!() << (op.imm & 63)),
            Kind::Dsrl => self.set(op, rt!() >> (op.imm & 63)),
            Kind::Dsra => self.set(op, (rt!() as i64 >> (op.imm & 63)) as u64),
            Kind::Dsllv => self.set(op, rt!() << (rs!() & 63)),
            Kind::Dsrlv => self.set(op, rt!() >> (rs!() & 63)),
            Kind::Dsrav => self.set(op, (rt!() as i64 >> (rs!() & 63)) as u64),

            Kind::Add => self.set_word_or_trap(op, (rs!() as i32).checked_add(rt!() as i32)),
            Kind::Sub => self.set_word_or_trap(op, (rs!() as i32).checked_sub(rt!() as i32)),
            Kind::Addi => self.set_word_or_trap(op, (rs!() as i32).checked_add(op.imm as i32)),
            Kind::Dadd => self.set_or_trap(op, (rs!() as i64).checked_add(rt!() as i64)),
            Kind::Dsub => self.set_or_trap(op, (rs!() as i64).checked_sub(rt!() as i64)),
            Kind::Daddi => self.set_or_trap(op, (rs!() as i64).checked_add(imm as i64)),
            Kind::Daddu => self.set(op, rs!().wrapping_add(rt!())),
            Kind::Dsubu => self.set(op, rs!().wrapping_sub(rt!())),
            Kind::Daddiu => self.set(op, rs!().wrapping_add(imm)),
            Kind::Xor => self.set(op, rs!() ^ rt!()),
            Kind::Nor => self.set(op, !(rs!() | rt!())),

            Kind::Mthi => self.hi = rs!(),
            Kind::Mtlo => self.lo = rs!(),
            Kind::Mult => {
                // The multiplier takes 35 bits of rt.
                let product = (rs!() as i64).wrapping_mul((rt!() as i64) << 29 >> 29);
                self.set_product(product as u64);
                bus.now += MULTIPLY;
            }
            Kind::Multu => {
                self.set_product(rs!() as u32 as u64 * rt!() as u32 as u64);
                bus.now += MULTIPLY;
            }
            Kind::Div => {
                let (a, b) = (rs!() as i32, rt!() as i32);
                // By zero: what the divider's steps come to.
                let by_zero = (if a < 0 { 1 } else { -1 }, a);
                let (quotient, rest) =
                    if b == 0 { by_zero } else { (a.wrapping_div(b), a.wrapping_rem(b)) };
                (self.lo, self.hi) = (quotient as u64, rest as u64);
                bus.now += DIVIDE;
            }
            Kind::Divu => {
                let (a, b) = (rs!() as u32, rt!() as u32);
                self.lo = extend(a.checked_div(b).unwrap_or(!0));
                self.hi = extend(a.checked_rem(b).unwrap_or(a));
                bus.now += DIVIDE;
            }
            Kind::Dmult => {
                let product = rs!() as i64 as i128 * rt!() as i64 as i128;
                (self.lo, self.hi) = (product as u64, (product >> 64) as u64);
                bus.now += MULTIPLY_LONG;
            }
            Kind::Dmultu => {
                let product = rs!() as u128 * rt!() as u128;
                (self.lo, self.hi) = (product as u64, (product >> 64) as u64);
                bus.now += MULTIPLY_LONG;
            }
            Kind::Ddiv => {
                let (a, b) = (rs!() as i64, rt!() as i64);
                let by_zero = (if a < 0 { 1 } else { -1 }, a);
                let (quotient, rest) =
                    if b == 0 { by_zero } else { (a.wrapping_div(b), a.wrapping_rem(b)) };
                (self.lo, self.hi) = (quotient as u64, rest as u64);
                bus.now += DIVIDE_LONG;
            }
            Kind::Ddivu => {
                self.lo = rs!().checked_div(rt!()).unwrap_or(!0);
                self.hi = rs!().checked_rem(rt!()).unwrap_or(rs!());
                bus.now += DIVIDE_LONG;
            }

            Kind::J => self.jump_after_slot(bus, self.jump_target(op)),
            Kind::Jal => {
                self.r[31] = self.next;
                self.jump_after_slot(bus, self.jump_target(op));
            }
            Kind::Jr => self.jump_after_slot(bus, rs!()),
            Kind::Jalr => {
                // Both may be the same register.
                let to = rs!();
                self.set(op, self.next);
                self.jump_after_slot(bus, to);
            }
            Kind::Beql | Kind::Bnel | Kind::Blezl | Kind::Bgtzl | Kind::Bltzl | Kind::Bgezl => {
                self.branch_likely(bus, op, self.holds(op));
            }
            // These link whether taken or not.
            Kind::Bltzal => {
                let taken = (rs!() as i64) < 0;
                self.r[31] = self.next;
                self.branch(bus, op, taken);
            }
            Kind::Bgezal => {
                let taken = rs!() as i64 >= 0;
                self.r[31] = self.next;
                self.branch(bus, op, taken);
            }
            Kind::Bltzall => {
                let taken = (rs!() as i64) < 0;
                self.r[31] = self.next;
                self.branch_likely(bus, op, taken);
            }
            Kind::Bgezall => {
                let taken = rs!() as i64 >= 0;
                self.r[31] = self.next;
                self.branch_likely(bus, op, taken);
            }

            Kind::Syscall => self.raise(Exception::Syscall),
            Kind::Break => self.raise(Exception::Breakpoint),
            Kind::Tge => self.trap(rs!() as i64 >= rt!() as i64),
            Kind::Tgeu => self.trap(rs!() >= rt!()),
            Kind::Tlt => self.trap((rs!() as i64) < rt!() as i64),
            Kind::Tltu => self.trap(rs!() < rt!()),
            Kind::Teq => self.trap(rs!() == rt!()),
            Kind::Tne => self.trap(rs!() != rt!()),
            Kind::Tgei => self.trap(rs!() as i64 >= imm as i64),
            Kind::Tgeiu => self.trap(rs!() >= imm),
            Kind::Tlti => self.trap((rs!() as i64) < imm as i64),
            Kind::Tltiu => self.trap(rs!() < imm),
            Kind::Teqi => self.trap(rs!() == imm),
            Kind::Tnei => self.trap(rs!() != imm),

            Kind::Lb => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, i8::from_be_bytes(value) as u64);
                }
            }
            Kind::Lbu => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, u8::from_be_bytes(value) as u64);
                }
            }
            Kind::Lh => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, i16::from_be_bytes(value) as u64);
                }
            }
            Kind::Lhu => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, u16::from_be_bytes(value) as u64);
                }
            }
            Kind::Lw => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, i32::from_be_bytes(value) as u64);
                }
            }
            Kind::Lwu => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, u32::from_be_bytes(value) as u64);
                }
            }
            Kind::Ld => {
                if let Some(value) = self.load(bus, self.address(op)) {
                    self.set(op, u64::from_be_bytes(value));
                }
            }
            Kind::Sb => {
                self.store::<1>(bus, self.address(op), rt!());
            }
            Kind::Sh => {
                self.store::<2>(bus, self.address(op), rt!());
            }
            Kind::Sw => {
                self.store::<4>(bus, self.address(op), rt!());
            }
            Kind::Sd => {
                self.store::<8>(bus, self.address(op), rt!());
            }
            Kind::Lwl => {
                let address = self.address(op);
                if let Some(word) = self.load_around::<4>(bus, address) {
                    let shift = (address & 3) * 8;
                    let kept = rt!() as u32 & !(!0 << shift);
                    self.set(op, extend((word as u32) << shift | kept));
                }
            }
            Kind::Lwr => {
                let address = self.address(op);
                if let Some(word) = self.load_around::<4>(bus, address) {
                    let shift = (!address & 3) * 8;
                    let mask = !0_u32 >> shift;
                    let merged = word as u32 >> shift | rt!() as u32 & !mask;
                    // Only a whole word reaches the upper half.
                    let upper = if shift == 0 { extend(merged) } else { rt!() };
                    self.set(op, upper & !0xFFFF_FFFF | merged as u64);
                }
            }
            Kind::Ldl => {
                let address = self.address(op);
                if let Some(value) = self.load_around::<8>(bus, address) {
                    let shift = (address & 7) * 8;
                    self.set(op, value << shift | rt!() & !(!0 << shift));
                }
            }
            Kind::Ldr => {
                let address = self.address(op);
                if let Some(value) = self.load_around::<8>(bus, address) {
                    let shift = (!address & 7) * 8;
                    self.set(op, value >> shift | rt!() & !(!0 >> shift));
                }
            }
            Kind::Swl => {
                let address = self.address(op);
                let shift = (address & 3) * 8;
                let mask = 0xFFFF_FFFF >> shift;
                self.store_around::<4>(bus, address, (rt!() & 0xFFFF_FFFF) >> shift, mask);
            }
            Kind::Swr => {
                let address = self.address(op);
                let shift = (!address & 3) * 8;
                self.store_around::<4>(bus, address, rt!() << shift, 0xFFFF_FFFF << shift);
            }
            Kind::Sdl => {
                let address = self.address(op);
                let shift = (address & 7) * 8;
                self.store_around::<8>(bus, address, rt!() >> shift, !0 >> shift);
            }
            Kind::Sdr => {
                let address = self.address(op);
                let shift = (!address & 7) * 8;
                self.store_around::<8>(bus, address, rt!() << shift, !0 << shift);
            }
            Kind::Ll => {
                let address = self.address(op);
                if let Some(value) = self.load(bus, address) {
                    self.set(op, i32::from_be_bytes(value) as u64);
                    self.link(address);
                }
            }
            Kind::Lld => {
                let address = self.address(op);
                if let Some(value) = self.load(bus, address) {
                    self.set(op, u64::from_be_bytes(value));
                    self.link(address);
                }
            }
            Kind::Sc => {
                if !self.ll_bit || self.store::<4>(bus, self.address(op), rt!()) {
                    self.set(op, self.ll_bit as u64);
                }
            }
            Kind::Scd => {
                if !self.ll_bit || self.store::<8>(bus, self.address(op), rt!()) {
                    self.set(op, self.ll_bit as u64);
                }
            }

            Kind::Cache
            | Kind::Mfc0
            | Kind::Dmfc0
            | Kind::Mtc0
            | Kind::Dmtc0
            | Kind::Tlbr
            | Kind::Tlbwi
            | Kind::Tlbwr
            | Kind::Tlbp
            | Kind::Eret
            | Kind::Cop0Nop
            | Kind::Cop0Reserved => self.cop0(bus, op),

            Kind::Mfc2 | Kind::Dmfc2 | Kind::Mtc2 | Kind::Cop2Reserved | Kind::Cop2Memory => {
                self.cop2(op);
            }

            _ => self.cop1(bus, op),
        }
    }

    /// Decodes the instruction just begun and begins it again. That can't be left to the next
    /// step: getting its line may have taken time past an event, and what has been decoded, which
    /// a state doesn't have, must not show in when things happen.
    #[cold]
    #[inline(never)]
    fn decode(&mut self, bus: &mut Bus) {
        bus.ram.decode(self.line_at | self.at as usize & 0x1C);
        self.next = self.pc;
        self.pc = self.at;
        self.slot >>= 1;
        bus.now -= 1;
        self.step(bus);
    }

    fn set_word_or_trap(&mut self, op: Op, value: Option<i32>) {
        self.set_or_trap(op, value.map(i64::from));
    }

    #[inline(always)]
    fn set_or_trap(&mut self, op: Op, value: Option<i64>) {
        match value {
            Some(value) => self.set(op, value as u64),
            None => self.raise(Exception::Overflow),
        }
    }

    fn set_product(&mut self, product: u64) {
        self.lo = extend(product as u32);
        self.hi = extend((product >> 32) as u32);
    }

    fn trap(&mut self, on: bool) {
        if on {
            self.raise(Exception::Trap);
        }
    }

    /// Within the delay slot's 256 MB.
    fn jump_target(&self, op: Op) -> u64 {
        self.pc & !0xFFF_FFFF | op.imm as u64
    }

    #[inline(always)]
    fn jump_after_slot(&mut self, bus: &mut Bus, to: u64) {
        self.slot |= 1;
        self.branch_at = self.at;
        self.next = to;
        if to == self.at {
            self.wait(bus);
        }
    }

    #[inline(always)]
    pub(super) fn branch(&mut self, bus: &mut Bus, op: Op, taken: bool) {
        self.slot |= 1;
        self.branch_at = self.at;
        if taken {
            self.jump_after_slot(bus, self.pc.wrapping_add(extend(op.imm)));
        }
    }

    #[inline(always)]
    pub(super) fn branch_likely(&mut self, bus: &mut Bus, op: Op, taken: bool) {
        if taken {
            self.jump_after_slot(bus, self.pc.wrapping_add(extend(op.imm)));
        } else {
            // The slot goes by unused.
            self.pc = self.next;
            self.next = self.pc.wrapping_add(4);
            bus.now += 1;
        }
    }

    /// A branch to itself: with nothing in its delay slot it goes round until an interrupt, so
    /// time can go straight to the next event.
    #[cold]
    #[inline(never)]
    fn wait(&mut self, bus: &mut Bus) {
        let slot = self.line_at + (self.pc as usize & 0x1C);
        if self.pc & !0x1F == self.line && bus.ram.word(slot) == 0 && bus.now < bus.stop_at {
            // A whole number of turns, of two cycles each.
            bus.now += (bus.stop_at - bus.now) & !1;
        }
    }

    fn link(&mut self, address: u64) {
        self.ll_bit = true;
        // The load went through, so this does.
        self.ll_address = self.physical(address) >> 4;
    }

    /// The VR4300 has no coprocessor 2, but a latch where its registers would be.
    #[inline(never)]
    fn cop2(&mut self, op: Op) {
        if self.status & super::status::CU2 == 0 {
            return self.coprocessor_unusable(2);
        }
        match op.kind {
            Kind::Mfc2 => self.set(op, extend(self.cop2 as u32)),
            Kind::Dmfc2 => self.set(op, self.cop2),
            Kind::Mtc2 => self.cop2 = self.r[op.rt as usize & 63],
            Kind::Cop2Reserved => {
                self.raise(Exception::Reserved);
                self.cause |= 2 << 28;
            }
            _ => {}
        }
    }
}
