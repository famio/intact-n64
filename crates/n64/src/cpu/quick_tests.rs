//! The quick way against the plain one, on programs with no sense to them.

use intact_state::Snapshot;

use super::{Cpu, status};
use crate::N64;
use crate::tests::{draw, put, running};

struct Dice(u64);

impl Dice {
    fn roll(&mut self, sides: u32) -> u32 {
        self.0 = self.0.wrapping_mul(0x5851_F42D_4C95_7F2D).wrapping_add(0x1405_7B7E_F767_814F);
        (self.0 >> 33) as u32 % sides
    }

    fn of<T: Copy>(&mut self, all: &[T]) -> T {
        all[self.roll(all.len() as u32) as usize]
    }
}

/// Words of program.
const LENGTH: u32 = 512;
const PROGRAM: u32 = 0x8000_1000;
const PROGRAM_AT: usize = 0x1000;
/// The status register's mode bits.
const USER: u32 = 2 << 3;

/// An instruction, mostly one of those with a quick way. r1 to r15 are for anything, r16 to r19
/// point to data, r20 into the program, r21 past the caches, and r22 to where nothing is.
fn instruction(dice: &mut Dice) -> u32 {
    let any = |dice: &mut Dice| dice.roll(16);
    let (a, b, c) = (any(dice), any(dice), any(dice));
    let half = dice.of(&[0, 1, 0x7FFF, 0x8000, 0xFFFF, dice.0 as u32 >> 16 & 0xFFFF]);
    // Short ways only, or most of the program never runs.
    let near = dice.of(&[1, 2, 3, 5, 9, 0xFFFF, 0xFFFE, 0xFFFC, 0xFFF0]);
    match dice.roll(20) {
        0..5 => {
            // All of SPECIAL but system calls, traps and the registers' jumps.
            let function = dice.of(&[
                0, 2, 3, 4, 6, 7, 16, 17, 18, 19, 24, 25, 26, 33, 35, 36, 37, 38, 39, 42, 43, 32,
                34, 45, 47, 56, 60,
            ]);
            a << 21 | b << 16 | c << 11 | dice.roll(32) << 6 | function
        }
        5..9 => dice.of(&[8, 9, 9, 9, 10, 11, 12, 13, 14, 15, 25]) << 26 | a << 21 | b << 16 | half,
        9..13 => {
            // Loads and stores of all sizes, often misaligned; a few for single registers.
            let base = dice.of(&[16, 16, 17, 18, 19, 19, 20, 21, 22]);
            let code = dice.of(&[
                32, 33, 35, 36, 37, 39, 55, 40, 41, 43, 63, 34, 38, 42, 46, 49, 49, 57, 57, 53, 61,
            ]);
            let offset = dice.roll(64) << dice.roll(4) & dice.of(&[!0, !7, !7, !7]);
            code << 26 | base << 21 | b << 16 | offset
        }
        13..15 => dice.of(&[4, 5, 6, 7, 20, 21, 22, 23]) << 26 | a << 21 | b << 16 | near,
        // REGIMM's.
        15 => 1 << 26 | a << 21 | dice.of(&[0, 1, 2, 3, 16, 17]) << 16 | near,
        16 => {
            let to = (PROGRAM & 0xFFF_FFFF) / 4 + dice.roll(LENGTH);
            dice.of(&[2 << 26 | to, 3 << 26 | to, 31 << 21 | 8, 20 << 21 | 8, 20 << 21 | c << 11 | 9])
        }
        17 | 18 => {
            // Singles, a few of the others, and the compares.
            let function = dice.of(&[0, 0, 1, 1, 2, 2, 3, 5, 6, 7, 36, 13, 33, 50, 60, 62]);
            let format = dice.of(&[16, 16, 16, 16, 17, 20]);
            let function = if format == 20 { 32 } else { function };
            17 << 26 | format << 21 | a << 16 | b << 11 | c << 6 | function
        }
        _ => {
            let near = dice.of(&[1, 2, 3, 5]);
            dice.of(&[
                // MFC1, MTC1, CTC1 to the FCSR; BC1F and its like; MTC0 to Status, for less FPU.
                17 << 26 | b << 16 | a << 11,
                17 << 26 | 4 << 21 | b << 16 | a << 11,
                17 << 26 | 8 << 21 | dice.0 as u32 >> 8 & 3 << 16 | near,
                17 << 26 | 6 << 21 | (b & 3) << 16 | 31 << 11,
                16 << 26 | 4 << 21 | (24 + (a & 1)) << 16 | 12 << 11,
                0,
            ])
        }
    }
}

/// Gives a console another program, and what it needs, and starts it somewhere.
fn shuffle(n64: &mut N64, dice: &mut Dice) {
    for n in 0..LENGTH {
        put(n64, PROGRAM_AT + n as usize * 4, &[instruction(dice)]);
    }
    put(n64, PROGRAM_AT + LENGTH as usize * 4, &[(2 << 26) | (PROGRAM & 0xFFF_FFFF) / 4, 0]);
    // Lines of a picture to draw, where r16 points: 320 pixels of 16 bits, filled with one color.
    let color = 0x37 << 56 | dice.roll(!0) as u64;
    let fill = [0x2D00_0000_0050_03C0, 0x3F10_013F_0000_8000, 0x2F30_0000_0000_0000, color];
    draw(n64, &[&fill[..], &[0x364F_C00C_0000_0000]].concat());
    if dice.roll(4) != 0 {
        // What isn't known yet goes the plain way the first time.
        for n in 0..LENGTH as usize {
            n64.bus.ram.decode(PROGRAM_AT + n * 4);
        }
    }
    // Exceptions go on after what they came at: MFC0 r26, EPC; ADDIU r26, r26, 4; MTC0 r26, EPC;
    // ERET. Those of the TLB have a place of their own.
    for vector in [0, 0x180] {
        put(n64, vector, &[0x401A_7000, 0x275A_0004, 0x409A_7000, 0x4200_0018]);
    }
    let cpu = &mut n64.cpu;
    for n in 1..16 {
        let bits = (dice.roll(!0) as u64) << 32 | dice.roll(!0) as u64;
        cpu.r[n] = dice.of(&[0, 1, !0, 3, 0x7FFF_FFFF, bits as i32 as u64, bits]);
    }
    for value in &mut cpu.f {
        let one = |dice: &mut Dice| {
            let single = f32::from_bits(0x3000_0000 + dice.roll(0x2000_0000)).to_bits();
            dice.of(&[0, 0x3F80_0000, 0xC040_0000, 0x7FC0_0000, 1, 0x7F7F_FFFF, single, single])
        };
        *value = (one(dice) as u64) << 32 | one(dice) as u64;
    }
    // All of RDRAM is at address 0 too, by the TLB; in user mode that is the only way to it.
    cpu.tlb.write(0, 0x01FF_E000, 0, [0x1F, 0x4_001F]);
    cpu.mapping_changed();
    let (base, mode) = dice.of(&[(PROGRAM, 0), (PROGRAM, 0), (0x1000, 0), (0x1000, USER)]);
    let away = PROGRAM - base;
    let to = |address: u32| address as i32 as u64;
    // r17 is a cache's size past r16; r19 points to the program itself.
    let near = 0x8000_8000 - dice.of(&[0, away]);
    let places = [near, near + 0x2000, 0x8040_0000 - away, base, base, 0xA000_8000, 0x7000_0000];
    for (n, place) in places.into_iter().enumerate() {
        cpu.r[16 + n] = to(place + if n == 4 { dice.roll(LENGTH) * 4 } else { 0 });
    }
    // Seldom not a place for an instruction at all.
    cpu.r[20] += dice.of(&[0, 0, 0, 0, 2]);
    // The FPU as games have it, with all registers or half of them; and off.
    let on = status::CU0 | status::CU1 | mode;
    let of = dice.of(&[on, on | status::FR]);
    (cpu.r[24], cpu.r[25]) = (of as u64, (of & dice.of(&[!0, !status::CU1])) as u64);
    cpu.status = dice.of(&[of, of, of & !status::CU1]);
    cpu.mode_changed();
    // How to round, and what is flushed or traps; none of the causes, which would trap at once.
    cpu.fcsr = dice.of(&[0, 1 << 24, dice.0 as u32 >> 5 & 0x0180_0FFF]);
    cpu.jump(to(base + dice.roll(LENGTH) * 4));
    // Now and then a store is to be repeated.
    n64.bus.mi.repeat = dice.of(&[None, None, None, Some(15)]);
}

fn seen(cpu: &Cpu) -> Vec<u8> {
    let mut bytes = vec![];
    cpu.save_to(&mut bytes);
    bytes
}

#[test]
fn quick_and_plain_come_to_the_same() {
    // The same dice for both.
    let [mut quick, mut plain] = [0; 2].map(|_| (running(&[]), Dice(1)));
    for (n64, _) in [&mut quick, &mut plain] {
        n64.put_off_drawing(true);
    }
    let mut dice = Dice(7);
    let (mut put_off, mut drawn) = (0, 0);
    for round in 0..4000 {
        for (n64, dice) in [&mut quick, &mut plain] {
            shuffle(n64, dice);
        }
        let mut until = quick.0.bus.now;
        let owed = quick.0.bus.ram.owes();
        put_off += owed as u32;
        for _ in 0..8 {
            // Also in steps so short that a line's way from memory is longer.
            until += dice.of(&[1, 2, 3, 20, 77, 500]);
            quick.0.cpu.run_by(&mut quick.0.bus, until, true);
            plain.0.cpu.run_by(&mut plain.0.bus, until, false);
            assert_eq!(quick.0.bus.now, plain.0.bus.now, "{round}");
            assert_eq!(quick.0.cpu.pc, plain.0.cpu.pc, "{round}");
            assert!(seen(&quick.0.cpu) == seen(&plain.0.cpu), "{round}");
        }
        drawn += (owed && !quick.0.bus.ram.owes()) as u32;
        if round % 200 == 0 {
            let [quick, plain] = [&quick, &plain].map(|(n64, _)| {
                let mut state = vec![];
                n64.save_state(&mut state);
                state
            });
            assert!(quick == plain, "{round}");
        }
    }
    // It comes to both: programs that touch what is still to be drawn, and those that don't.
    assert!(put_off > 1000 && (1000..put_off - 1000).contains(&drawn), "{put_off} {drawn}");
}
