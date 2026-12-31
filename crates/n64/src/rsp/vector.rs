//! The vector unit's sums: eight 16-bit lanes at once, with 48 bits of accumulator to each.
//! Written lane by lane, in shapes the compiler turns into the host's own vector instructions.

use intact_state::snapshot;

use super::Rsp;
use super::decode::{Kind, Op};

/// Eight lanes, the first one first.
pub type Vector = [u16; 8];

/// The accumulator and the flags.
#[derive(Clone, Debug, Default)]
pub struct Unit {
    /// Bits 0-15 of the accumulator.
    pub low: Vector,
    /// Bits 16-47.
    pub high: [i32; 8],
    // The flags are lanes too, all ones where they are set.
    /// VCO: the carries, and which lanes were not equal.
    pub carry: Vector,
    pub unequal: Vector,
    /// VCC: how the comparisons came out, and the clip tests' second answer.
    pub compare: Vector,
    pub clip: Vector,
    /// VCE: which lanes a clip test found at -1.
    pub minus_one: Vector,
    /// The upper half of the next reciprocal's input, where there is one.
    pub input: Option<u16>,
    pub output: u32,
}
snapshot!(Unit {
    low: Vector,
    high: [i32; 8],
    carry: Vector,
    unequal: Vector,
    compare: Vector,
    clip: Vector,
    minus_one: Vector,
    input: Option<u16>,
    output: u32,
});

/// An array lane by lane. A plain loop: `array::from_fn` keeps the compiler from taking the
/// lanes all at once.
#[inline(always)]
pub fn each<T: Copy + Default>(lane: impl Fn(usize) -> T) -> [T; 8] {
    let mut all = [T::default(); 8];
    for (i, to) in all.iter_mut().enumerate() {
        *to = lane(i);
    }
    all
}

/// The flags of eight lanes as bits, the first lane's lowest.
pub fn bits(flags: &Vector) -> u32 {
    (0..8).map(|i| (flags[i] as u32 & 1) << i).sum()
}

pub fn lanes(bits: u32) -> Vector {
    each(|i| flag(bits >> i & 1 != 0))
}

#[inline(always)]
fn flag(on: bool) -> u16 {
    (on as u16).wrapping_neg()
}

/// The flag of a number below 0.
#[inline(always)]
fn sign(value: u16) -> u16 {
    (value as i16 >> 15) as u16
}

#[inline(always)]
fn pick(flags: u16, yes: u16, no: u16) -> u16 {
    yes & flags | no & !flags
}

/// vt as the element field has it: whole, every second lane twice, every fourth four times, or
/// one lane for all.
#[inline(always)]
fn spread(v: &Vector, element: u32, to: &mut Vector) {
    match element & 15 {
        0 | 1 => *to = *v,
        n @ 2..=3 => {
            for (to, from) in to.as_chunks_mut::<2>().0.iter_mut().zip(v.as_chunks::<2>().0) {
                *to = [from[n as usize & 1]; 2];
            }
        }
        // Both lanes everywhere and then one or the other: steps the host has for all at once.
        n @ 4..=7 => {
            const FIRST_HALF: Vector = [0xFFFF, 0xFFFF, 0xFFFF, 0xFFFF, 0, 0, 0, 0];
            let (a, b) = (v[n as usize & 3], v[n as usize]);
            *to = each(|i| pick(FIRST_HALF[i], a, b));
        }
        n => *to = [v[n as usize & 7]; 8],
    }
}

/// Whether two signs differ, as a flag, and what is left between the numbers, or of their sizes if
/// so. It can't run over either way.
#[inline(always)]
fn rest(s: u16, t: u16) -> (u16, u16) {
    let apart = sign(s ^ t);
    // Less what is turned round by its bits and one.
    (apart, s.wrapping_sub((t ^ apart).wrapping_sub(apart)))
}

/// `s`, clipped to `t` above and `below` below, as the flags say.
#[inline(always)]
fn clipped(apart: u16, compare: u16, clip: u16, s: u16, t: u16, below: u16) -> u16 {
    pick(pick(apart, compare, clip), pick(apart, below, t), s)
}

// Products as bits 16-47 and the rest, which may run over into them.

/// Of two fractions.
#[inline(always)]
fn fractions(s: u16, t: u16) -> (i32, u32) {
    let product = s as i16 as i32 * t as i16 as i32;
    (product >> 15, (product << 1) as u16 as u32)
}

#[inline(always)]
fn split(product: i32) -> (i32, u32) {
    (product >> 16, product as u16 as u32)
}

#[inline(always)]
fn high(s: u16, t: u16) -> (i32, u32) {
    (s as i16 as i32 * t as i16 as i32, 0)
}

// Products as they are: 32 bits hold them, even once the accumulator's low part is added.

#[inline(always)]
fn low(s: u16, t: u16) -> i32 {
    ((s as u32 * t as u32) >> 16) as i32
}

/// Of a number and a fraction, in this order.
#[inline(always)]
fn middle(s: u16, t: u16) -> i32 {
    s as i16 as i32 * t as i32
}

// What of the accumulator goes to vd.

#[inline(always)]
fn clamp(value: i32) -> u16 {
    value.clamp(-0x8000, 0x7FFF) as u16
}

#[inline(always)]
fn signed(high: i32, _: u16) -> u16 {
    clamp(high)
}

#[inline(always)]
fn unsigned(high: i32, _: u16) -> u16 {
    match high {
        ..0 => 0,
        0..0x8000 => high as u16,
        _ => 0xFFFF,
    }
}

/// The low part, as long as the parts above it are but its sign.
#[inline(always)]
fn fraction(high: i32, low: u16) -> u16 {
    // The host clamps all lanes at once, and does not compare as fast.
    let clamped = clamp(high);
    pick(flag(clamped as i16 as i32 == high), low, !sign(clamped))
}

/// As MPEG wants its coefficients.
#[inline(always)]
fn coefficient(high: i32) -> u16 {
    clamp(high >> 1) & 0xFFF0
}

// Each a function and one loop for all of it: of many small ones, or with the lanes known from
// where they are called, the compiler makes no vectors.
impl Unit {
    /// VCL: the lower halves' clip test, after VCH has done the upper halves'.
    #[inline(never)]
    fn clip_low(&mut self, s: &Vector, t: &Vector) {
        let was = self.clone();
        for i in 0..8 {
            let (s, t, apart, unequal) = (s[i], t[i], was.carry[i], was.unequal[i]);
            let sum = s.wrapping_add(t);
            let (zero, no_carry) = (flag(sum == 0), flag(sum >= s));
            let below = pick(was.minus_one[i], zero | no_carry, zero & no_carry);
            // Where the upper halves had it settled, it stays.
            let compare = pick(apart & !unequal, below, was.compare[i]);
            let clip = pick(apart | unequal, was.clip[i], flag(s >= t));
            (self.compare[i], self.clip[i]) = (compare, clip);
            self.low[i] = clipped(apart, compare, clip, s, t, t.wrapping_neg());
        }
        (self.carry, self.unequal, self.minus_one) = ([0; 8], [0; 8], [0; 8]);
    }

    /// VCH: clips vs to vt either way.
    #[inline(never)]
    fn clip_high(&mut self, s: &Vector, t: &Vector) {
        for i in 0..8 {
            let (s, t) = (s[i], t[i]);
            let (apart, rest) = rest(s, t);
            let minus_one = apart & flag(rest == 0xFFFF);
            let compare = pick(apart, sign(rest) | flag(rest == 0), sign(t));
            let clip = pick(apart, sign(t), !sign(rest));
            (self.compare[i], self.clip[i]) = (compare, clip);
            (self.carry[i], self.minus_one[i]) = (apart, minus_one);
            self.unequal[i] = flag(rest != 0) & !minus_one;
            self.low[i] = clipped(apart, compare, clip, s, t, t.wrapping_neg());
        }
    }

    /// VCR: the same for numbers in ones' complement.
    #[inline(never)]
    fn clip_ones(&mut self, s: &Vector, t: &Vector) {
        for i in 0..8 {
            let (s, t) = (s[i], t[i]);
            let (apart, rest) = rest(s, t);
            let compare = pick(apart, sign(rest), sign(t));
            let clip = pick(apart, sign(t), !sign(rest));
            (self.compare[i], self.clip[i]) = (compare, clip);
            self.low[i] = clipped(apart, compare, clip, s, t, !t);
        }
        (self.carry, self.unequal, self.minus_one) = ([0; 8], [0; 8], [0; 8]);
    }
}

impl Rsp {
    #[inline(always)]
    fn inputs(&mut self, op: Op) -> (Vector, Vector) {
        // Through memory, whole: lanes that go through registers one by one stay so.
        spread(&self.v[op.rt as usize & 31], op.imm, &mut self.spread);
        (self.v[op.rs as usize & 31], self.spread)
    }

    #[inline(always)]
    fn multiply(
        &mut self,
        op: Op,
        product: impl Fn(u16, u16) -> (i32, u32),
        result: impl Fn(i32, u16) -> u16,
    ) {
        let (s, t) = self.inputs(op);
        self.unit.low = each(|i| product(s[i], t[i]).1 as u16);
        self.unit.high = each(|i| {
            let (high, low) = product(s[i], t[i]);
            high.wrapping_add((low >> 16) as i32)
        });
        self.v[op.rd as usize & 31] = each(|i| result(self.unit.high[i], self.unit.low[i]));
    }

    /// And adds it to what is there.
    #[inline(always)]
    fn accumulate(
        &mut self,
        op: Op,
        product: impl Fn(u16, u16) -> (i32, u32),
        result: impl Fn(i32, u16) -> u16,
    ) {
        let (s, t) = self.inputs(op);
        let unit = &mut self.unit;
        let lows: [u32; 8] = each(|i| product(s[i], t[i]).1 + unit.low[i] as u32);
        let highs: [i32; 8] = each(|i| product(s[i], t[i]).0.wrapping_add(unit.high[i]));
        unit.low = each(|i| lows[i] as u16);
        unit.high = each(|i| highs[i].wrapping_add((lows[i] >> 16) as i32));
        self.v[op.rd as usize & 31] = each(|i| result(self.unit.high[i], self.unit.low[i]));
    }

    /// `multiply` for products in one piece. What goes to vd is one of its halves: a product alone
    /// needs no clamping.
    #[inline(always)]
    fn multiply_whole(
        &mut self,
        op: Op,
        product: impl Fn(u16, u16) -> i32,
        result: impl Fn(i32) -> u16,
    ) {
        let (s, t) = self.inputs(op);
        let products: [i32; 8] = each(|i| product(s[i], t[i]));
        self.unit.low = each(|i| products[i] as u16);
        self.unit.high = each(|i| products[i] >> 16);
        self.v[op.rd as usize & 31] = each(|i| result(products[i]));
    }

    /// `accumulate` for products in one piece.
    #[inline(always)]
    fn accumulate_whole(
        &mut self,
        op: Op,
        product: impl Fn(u16, u16) -> i32,
        result: impl Fn(i32, u16) -> u16,
    ) {
        let (s, t) = self.inputs(op);
        let unit = &mut self.unit;
        let sums: [i32; 8] = each(|i| product(s[i], t[i]) + unit.low[i] as i32);
        unit.low = each(|i| sums[i] as u16);
        unit.high = each(|i| unit.high[i].wrapping_add(sums[i] >> 16));
        self.v[op.rd as usize & 31] = each(|i| result(self.unit.high[i], self.unit.low[i]));
    }

    /// VRNDP and VRNDN: adds vt where the accumulator is of the one sign. An odd vs, as a
    /// number, has it go to the middle part.
    fn round(&mut self, op: Op, negative: bool) {
        let (_, t) = self.inputs(op);
        let odd = op.rs & 1 != 0;
        let unit = &mut self.unit;
        for (i, t) in t.into_iter().enumerate() {
            if (unit.high[i] < 0) == negative {
                let add = t as i16 as i32;
                let (high, low) = if odd { (add, 0) } else { split(add) };
                let low = low + unit.low[i] as u32;
                unit.low[i] = low as u16;
                unit.high[i] = unit.high[i].wrapping_add(high).wrapping_add((low >> 16) as i32);
            }
        }
        self.v[op.rd as usize & 31] = each(|i| clamp(self.unit.high[i]));
    }

    /// VMACQ: brings the accumulator one step nearer to zero where its bit 21 is off.
    fn oddify(&mut self, op: Op) {
        for high in &mut self.unit.high {
            if *high & 0x20 == 0 {
                *high -= (*high >> 6).signum() * 0x20;
            }
        }
        self.v[op.rd as usize & 31] = each(|i| coefficient(self.unit.high[i]));
    }

    /// For what gives vd and the accumulator's low part the same.
    #[inline(always)]
    fn both(&mut self, op: Op, result: Vector) {
        self.unit.low = result;
        self.v[op.rd as usize & 31] = result;
    }

    /// Of vs and vt, lane by lane.
    #[inline(always)]
    fn logic(&mut self, op: Op, result: impl Fn(u16, u16) -> u16) {
        let (s, t) = self.inputs(op);
        self.both(op, each(|i| result(s[i], t[i])));
    }

    /// VADD and VSUB: with the carry, and clamped.
    #[inline(always)]
    fn sum(&mut self, op: Op, sum: impl Fn(i32, i32, i32) -> i32) {
        let (s, t) = self.inputs(op);
        let carry = std::mem::take(&mut self.unit.carry);
        self.unit.unequal = [0; 8];
        let sums: [i32; 8] = each(|i| {
            sum(s[i] as i16 as i32, t[i] as i16 as i32, (carry[i] & 1) as i32)
        });
        self.unit.low = each(|i| sums[i] as u16);
        self.v[op.rd as usize & 31] = each(|i| clamp(sums[i]));
    }

    /// VLT, VEQ, VNE and VGE: `result` has the lanes, and whether they were unequal and carried
    /// before, all as flags. The lane of vs goes on where it holds.
    #[inline(always)]
    fn compare(&mut self, op: Op, result: impl Fn(i16, i16, u16, u16) -> u16) {
        let (s, t) = self.inputs(op);
        let unit = &mut self.unit;
        unit.compare =
            each(|i| result(s[i] as i16, t[i] as i16, unit.unequal[i], unit.carry[i]));
        (unit.clip, unit.carry, unit.unequal) = ([0; 8], [0; 8], [0; 8]);
        self.both(op, each(|i| pick(self.unit.compare[i], s[i], t[i])));
    }

    /// VCL, VCH and VCR.
    #[inline(always)]
    fn clip(&mut self, op: Op, test: impl Fn(&mut Unit, &Vector, &Vector)) {
        spread(&self.v[op.rt as usize & 31], op.imm, &mut self.spread);
        test(&mut self.unit, &self.v[op.rs as usize & 31], &self.spread);
        self.v[op.rd as usize & 31] = self.unit.low;
    }

    /// Puts a value in one lane: vs is its number. The accumulator gets vt as it is spread.
    pub(super) fn set_lane(&mut self, op: Op, value: u16) {
        spread(&self.v[op.rt as usize & 31], op.imm, &mut self.unit.low);
        self.v[op.rd as usize & 31][op.rs as usize & 7] = value;
    }

    /// VMOV.
    pub(super) fn move_lane(&mut self, op: Op) {
        let (_, t) = self.inputs(op);
        self.set_lane(op, t[op.rs as usize & 7]);
    }

    #[inline(always)]
    pub(super) fn calculate(&mut self, op: Op) {
        match op.kind {
            Kind::Vmulf => self.multiply(op, rounded, signed),
            Kind::Vmulu => self.multiply(op, rounded, unsigned),
            Kind::Vmulq => self.multiply(op, coefficients, |high, _| coefficient(high)),
            Kind::Vmudl => self.multiply_whole(op, low, |product| product as u16),
            Kind::Vmudm => self.multiply_whole(op, middle, |product| (product >> 16) as u16),
            Kind::Vmudn => self.multiply_whole(op, |s, t| middle(t, s), |product| product as u16),
            Kind::Vmudh => self.multiply(op, high, signed),
            Kind::Vmacf => self.accumulate(op, fractions, signed),
            Kind::Vmacu => self.accumulate(op, fractions, unsigned),
            Kind::Vmadl => self.accumulate_whole(op, low, fraction),
            Kind::Vmadm => self.accumulate_whole(op, middle, signed),
            Kind::Vmadn => self.accumulate_whole(op, |s, t| middle(t, s), fraction),
            Kind::Vmadh => self.accumulate(op, high, signed),
            Kind::Vrndp => self.round(op, false),
            Kind::Vrndn => self.round(op, true),
            Kind::Vmacq => self.oddify(op),

            Kind::Vadd => self.sum(op, |s, t, carry| s + t + carry),
            Kind::Vsub => self.sum(op, |s, t, carry| s - t - carry),
            Kind::Vabs => {
                let (s, t) = self.inputs(op);
                self.unit.low = each(|i| {
                    let sign = (s[i] as i16).signum();
                    t[i].wrapping_mul(sign as u16)
                });
                // Only -0x8000 has no counterpart.
                self.v[op.rd as usize & 31] = each(|i| {
                    let over = (s[i] as i16) < 0 && t[i] == 0x8000;
                    self.unit.low[i].wrapping_sub(over as u16)
                });
            }
            Kind::Vaddc => {
                let (s, t) = self.inputs(op);
                let sum: Vector = each(|i| s[i].wrapping_add(t[i]));
                self.unit.carry = each(|i| flag(sum[i] < s[i]));
                self.unit.unequal = [0; 8];
                self.both(op, sum);
            }
            Kind::Vsubc => {
                let (s, t) = self.inputs(op);
                self.unit.carry = each(|i| flag(s[i] < t[i]));
                self.unit.unequal = each(|i| flag(s[i] != t[i]));
                self.both(op, each(|i| s[i].wrapping_sub(t[i])));
            }
            Kind::Vsar => {
                let unit = &self.unit;
                self.v[op.rd as usize & 31] = match op.imm {
                    8 => each(|i| (unit.high[i] >> 16) as u16),
                    9 => each(|i| unit.high[i] as u16),
                    10 => unit.low,
                    _ => [0; 8],
                };
            }

            Kind::Vlt => self.compare(op, |s, t, unequal, carry| {
                flag(s < t) | flag(s == t) & unequal & carry
            }),
            Kind::Vge => self.compare(op, |s, t, unequal, carry| {
                flag(s > t) | flag(s == t) & !(unequal & carry)
            }),
            // Where it holds they are the same, and where not vt goes on.
            Kind::Veq => self.compare(op, |s, t, unequal, _| flag(s == t) & !unequal),
            Kind::Vne => self.compare(op, |s, t, unequal, _| flag(s != t) | unequal),
            Kind::Vcl => self.clip(op, Unit::clip_low),
            Kind::Vch => self.clip(op, Unit::clip_high),
            Kind::Vcr => self.clip(op, Unit::clip_ones),
            Kind::Vmrg => {
                let (s, t) = self.inputs(op);
                (self.unit.carry, self.unit.unequal) = ([0; 8], [0; 8]);
                self.both(op, each(|i| pick(self.unit.compare[i], s[i], t[i])));
            }

            Kind::Vand => self.logic(op, |s, t| s & t),
            Kind::Vnand => self.logic(op, |s, t| !(s & t)),
            Kind::Vor => self.logic(op, |s, t| s | t),
            Kind::Vnor => self.logic(op, |s, t| !(s | t)),
            Kind::Vxor => self.logic(op, |s, t| s ^ t),
            Kind::Vnxor => self.logic(op, |s, t| !(s ^ t)),
            Kind::Vzero => {
                self.logic(op, u16::wrapping_add);
                self.v[op.rd as usize & 31] = [0; 8];
            }
            _ => unreachable!(),
        }
    }
}

/// VMULF and VMULU round what they put in vd.
#[inline(always)]
fn rounded(s: u16, t: u16) -> (i32, u32) {
    let (high, low) = fractions(s, t);
    (high, low + 0x8000)
}

/// VMULQ rounds toward zero, in the upper parts only.
#[inline(always)]
fn coefficients(s: u16, t: u16) -> (i32, u32) {
    let (product, _) = high(s, t);
    (if product < 0 { product + 31 } else { product }, 0)
}
