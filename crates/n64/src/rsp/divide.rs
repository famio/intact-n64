//! Reciprocals and those of square roots: a table's first guess, for programs to refine.

use super::Rsp;
use super::decode::{Kind, Op};

/// 1/x for x of 1 to 2 in 512 steps: the 16 bits after the leading one of a result between a
/// half and one. One itself does not fit.
const RECIPROCALS: [u16; 512] = {
    let mut table = [0xFFFF; 512];
    let mut i = 1;
    while i < 512 {
        // Cut short, but for the last of 256 parts: two entries, 241 and 273, are that near.
        table[i] = ((((1_u64 << 34) / (512 + i as u64) + 1) >> 8) - 0x1_0000) as u16;
        i += 1;
    }
    table
};

/// 1/sqrt(x) likewise in 256 steps, for x of 1 to 2 and then of 2 to 4.
const ROOTS: [u16; 512] = {
    let mut table = [0xFFFF; 512];
    let mut i = 1;
    while i < 512 {
        let d = (256 + (i as u64 & 255)) << (i >> 8);
        table[i] = (((1_u64 << 42) / d).isqrt() - 0x1_0000) as u16;
        i += 1;
    }
    table
};

fn estimate(input: u32, root: bool) -> u32 {
    let value = input as i32;
    match value {
        0 => return 0x7FFF_FFFF,
        -0x8000 => return 0xFFFF_0000,
        _ => {}
    }
    // The negation leaves the last step out for all but small numbers.
    let size = if value < -0x8000 { !input } else { value.unsigned_abs() };
    let zeros = size.leading_zeros();
    // The bits after the leading one.
    let rest = size << zeros << 1;
    let result = if root {
        let entry = ROOTS[((zeros as usize & 1 ^ 1) << 8) | (rest >> 24) as usize];
        (0x1_0000 | entry as u32) << 14 >> ((31 - zeros) / 2)
    } else {
        (0x1_0000 | RECIPROCALS[(rest >> 23) as usize] as u32) << 14 >> (31 - zeros)
    };
    if value < 0 { !result } else { result }
}

impl Rsp {
    pub(super) fn divide(&mut self, op: Op) {
        let input = self.v[op.rt as usize & 31][op.imm as usize & 7];
        let result = match op.kind {
            // The upper halves: of the last result, and of the next input.
            Kind::Vrcph | Kind::Vrsqh => {
                self.unit.input = Some(input);
                (self.unit.output >> 16) as u16
            }
            _ => {
                let long = matches!(op.kind, Kind::Vrcpl | Kind::Vrsql);
                let input = match self.unit.input.take() {
                    Some(high) if long => (high as u32) << 16 | input as u32,
                    _ => input as i16 as u32,
                };
                let root = matches!(op.kind, Kind::Vrsq | Kind::Vrsql);
                self.unit.output = estimate(input, root);
                self.unit.output as u16
            }
        };
        self.set_lane(op, result);
    }
}
