//! The quick ways against the plain ones: 48-bit sums lane by lane, bytes one by one, and waits
//! round by round.

use super::*;
use crate::rdram::Rdram;

/// Numbers with no order to them, but always the same; often such as sums run over with.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> u32 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (self.0 >> 32) as u32
    }

    fn lane(&mut self) -> u16 {
        match self.roll() % 4 {
            0 => [0, 1, 0x7FFF, 0x8000, 0x8001, 0xFFFF][self.roll() as usize % 6],
            _ => self.roll() as u16,
        }
    }

    fn vector(&mut self) -> Vector {
        std::array::from_fn(|_| self.lane())
    }

    /// An accumulator's upper 32 bits: as often as not near where it is clamped.
    fn high(&mut self) -> i32 {
        match self.roll() % 5 {
            0 => self.roll() as i32,
            // In range only by the lower half.
            4 => (self.roll() << 16 | [0x7FFF, 0x8000][self.roll() as usize % 2]) as i32,
            1 => [i32::MIN, i32::MAX, -0x8001, -0x8000, 0x7FFF, 0x8000][self.roll() as usize % 6],
            2 => self.roll() as i32 >> 15,
            _ => self.roll() as i16 as i32,
        }
    }
}

#[test]
fn multiplies_as_48_bits_would() {
    let mut dice = Dice(1);
    let mut memory = [0; 0x2000];
    for turn in 0..40_000 {
        // VMUDL, VMUDM, VMUDN, VMUDH, and those that add.
        let function = [4, 5, 6, 7, 12, 13, 14, 15][turn % 8];
        let element = dice.roll() & 15;
        let word = 0x4A00_0000 | element << 21 | 2 << 16 | 1 << 11 | 3 << 6 | function;
        let mut rsp = Rsp::new();
        (rsp.v[1], rsp.v[2]) = (dice.vector(), dice.vector());
        rsp.unit.low = dice.vector();
        rsp.unit.high = std::array::from_fn(|_| dice.high());
        let was = rsp.unit.clone();
        let mut flow = Flow { pc: 4, after: 8, left: 1 };
        assert!(rsp.execute(decode(word, 0), &mut flow, &mut memory));

        for i in 0..8 {
            let from = match element as usize {
                0..2 => i,
                n @ 2..4 => i & !1 | n & 1,
                n @ 4..8 => i & !3 | n & 3,
                n => n & 7,
            };
            let (s, t) = (rsp.v[1][i], rsp.v[2][from]);
            let (whole_s, whole_t) = (s as i64, t as i64);
            let (signed_s, signed_t) = (s as i16 as i64, t as i16 as i64);
            let product = match function & 3 {
                0 => (whole_s * whole_t) >> 16,
                1 => signed_s * whole_t,
                2 => whole_s * signed_t,
                _ => (signed_s * signed_t) << 16,
            };
            let before = match function & 8 {
                0 => 0,
                _ => (was.high[i] as i64) << 16 | was.low[i] as i64,
            };
            // It has 48 bits, the upper ones its sign.
            let sum = (before + product) << 16 >> 16;
            let middle = sum >> 16;
            let result = match function & 3 {
                1 | 3 => middle.clamp(-0x8000, 0x7FFF) as u16,
                _ if middle < -0x8000 => 0,
                _ if middle > 0x7FFF => 0xFFFF,
                _ => sum as u16,
            };
            let got = (rsp.unit.high[i], rsp.unit.low[i], rsp.v[3][i]);
            assert_eq!(got, (middle as i32, sum as u16, result), "{word:08X}: {s:X}, {t:X}");
        }
    }
}

#[test]
fn moves_rows_as_bytes() {
    let mut dice = Dice(2);
    let mut memory = [0; 0x2000];
    for byte in &mut memory {
        *byte = dice.roll() as u8;
    }
    // LBV, LSV, LLV and LDV, and the stores; each element, at places that go around the end too.
    for (way, element, at) in (0..8)
        .flat_map(|way| (0..16).map(move |element| (way, element)))
        .flat_map(|(way, element)| (0..24).map(move |at| (way, element, 0xFF4 + at)))
    {
        let (size, store) = (way & 3, way >= 4);
        let bits = if store { 0xE800_0000 } else { 0xC800_0000 };
        let word: u32 = bits | 1 << 21 | 2 << 16 | size << 11 | element << 7;
        let mut rsp = Rsp::new();
        rsp.r[1] = at;
        rsp.v[2] = dice.vector();
        let (before, mut expected) = (rsp.v[2], memory);
        let mut register = before.map(u16::to_be_bytes).concat();
        for i in 0..1 << size {
            let (in_memory, in_register) = ((at as usize + i) & 0xFFF, element as usize + i);
            if store {
                expected[in_memory] = register[in_register & 15];
            } else if in_register < 16 {
                register[in_register] = memory[in_memory];
            }
        }
        let mut flow = Flow { pc: 4, after: 8, left: 1 };
        assert!(rsp.execute(decode(word, 0), &mut flow, &mut memory));
        assert_eq!(rsp.v[2].map(u16::to_be_bytes).concat(), register, "{word:08X} at {at:X}");
        assert!(memory == expected, "{word:08X} at {at:X}");
    }
}

/// A loop that waits for transfers has to take the same time whether its rounds are left out or
/// not: here it is, and another as long that is not known as one.
#[test]
fn waits_no_longer_for_leaving_it_out() {
    let program = |nothing: u32, register: u32| {
        [
            0x4080_0000, // MTC0 r0, SP_MEM_ADDR
            0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
            0x4083_1000, // MTC0 r3, SP_RD_LEN
            0x4083_1000, // MTC0 r3, SP_RD_LEN: waits for the first
            0x4004_0000 | register << 11, // MFC0 r4, SP_DMA_FULL or SP_DMA_BUSY
            0x1480_FFFE, // BNE r4, r0, the last
            nothing,
            0x20A5_0001, // ADDI r5, r5, 1
            0x0800_0400, // J 0
            0,
        ]
    };
    // In what steps it runs: by itself, by what the CPU looks at, and by odd ones.
    for (register, length, step) in [5, 6]
        .into_iter()
        .flat_map(|register| [7, 0x3F, 0xFFF].map(|length| (register, length)))
        .flat_map(|(register, length)| [1, 7, 512, 5000].map(|step| (register, length, step)))
    {
        // SLL r0, r0, 0, and ORI r6, r0, 0.
        let [mut quick, mut plain] = [0, 0x3406_0000].map(|nothing| {
            let (mut sp, mut rsp) = (Sp::new(), Rsp::new());
            for (n, word) in program(nothing, register).into_iter().enumerate() {
                sp.write_memory(0x1000 + n as u32 * 4, word);
            }
            sp.status = 0;
            (rsp.r[2], rsp.r[3]) = (0x4000, length);
            rsp.start(0);
            (sp, rsp, Dp::new(), Mi::default(), Rdram::new())
        });
        for now in (step..40_000).step_by(step as usize) {
            for (sp, rsp, dp, mi, ram) in [&mut quick, &mut plain] {
                rsp.run(now, &mut Around { sp, dp, mi, ram });
            }
            let seen = |(sp, rsp, ..): &(Sp, Rsp, Dp, Mi, Rdram)| {
                (rsp.pc, rsp.after, rsp.until, rsp.r[4], rsp.r[5], rsp.r[32], sp.next)
            };
            assert_eq!(seen(&quick), seen(&plain), "{register} {length} {step} {now}");
        }
        assert!(quick.1.r[5] > 5);
    }
}

/// That the rounds are left out can't be seen from outside, but in how long it takes.
#[test]
fn leaves_out_the_rounds_of_a_wait() {
    // What is left of 1000 instructions after the MFC0 at 0x10, which goes on at `then`.
    let left = |code: [u32; 3], then: [u32; 2]| {
        let mut sp = Sp::new();
        for (n, word) in code.into_iter().enumerate() {
            sp.write_memory(0x1010 + n as u32 * 4, word);
            sp.decode(0x10 + n as u32 * 4);
        }
        let mut rsp = Rsp::new();
        // One by one that would be cycles 0 to 1500, and the transfer is over at 900: the last
        // round to see it starts with instruction 597, at 895.5.
        (rsp.until, sp.next) = (3000, 900);
        let mut flow = Flow { pc: then[0], after: then[1], left: 1000 };
        rsp.wait(sp.op(0x10), 0x10, &mut flow, &sp);
        assert_eq!([flow.pc, flow.after], then);
        flow.left
    };
    let (on, asks, back) = ([0x14, 0x18], 0x4004_3000, 0x1480_FFFE);
    // MFC0 r4, SP_DMA_BUSY; BNE r4, r0, the last; NOP
    assert_eq!(left([asks, back, 0], on), 1000 - 597);
    // The MFC0 in the delay slot of a branch, or of one that is in another's itself.
    for then in [[0x40, 0x44], [0x14, 0x40], [0x40, 0x18]] {
        assert_eq!(left([asks, back, 0], then), 1000, "{then:X?}");
    }
    // BEQ; a BNE to the one before or after; one of r5; one of r4 and r5.
    for branch in [0x1080_FFFE, 0x1480_FFFD, 0x1480_FFFF, 0x14A0_FFFE, 0x1485_FFFE] {
        assert_eq!(left([asks, branch, 0], on), 1000, "{branch:08X}");
    }
    // ADDI r5, r5, 1 after the branch.
    assert_eq!(left([asks, back, 0x20A5_0001], on), 1000);
}
