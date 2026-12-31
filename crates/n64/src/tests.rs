use crate::cart::{Cart, Television};
use crate::cpu::float::{
    self, DIVISION, INEXACT, INVALID, OVERFLOW, Rules, UNDERFLOW, UNIMPLEMENTED,
};
use crate::rdp::scene;
use crate::{CLOCK, N64, Pad, RomError};

/// A megabyte of cartridge whose boot code is `code`, and which holds its own offsets from
/// 0x1000 on.
pub fn cartridge(code: &[u32]) -> Vec<u8> {
    let mut words = vec![0_u32; 0x4_0000];
    words[0] = 0x8037_1240;
    words[0x10..0x10 + code.len()].copy_from_slice(code);
    for (n, word) in words.iter_mut().enumerate().skip(0x400) {
        *word = n as u32 * 4;
    }
    words.into_iter().flat_map(u32::to_be_bytes).collect()
}

/// A console about to run `code` from RDRAM at 0x1000, in KSEG0.
pub fn running(code: &[u32]) -> N64 {
    let mut n64 = N64::new(cartridge(&[])).unwrap();
    put(&mut n64, 0x1000, code);
    n64.cpu.jump(0xFFFF_FFFF_8000_1000);
    n64
}

pub fn put(n64: &mut N64, at: usize, words: &[u32]) {
    for (n, word) in words.iter().enumerate() {
        n64.bus.ram.write(at + n * 4, word.to_be_bytes());
    }
}

fn word(n64: &N64, at: usize) -> u32 {
    u32::from_be_bytes(n64.bus.ram.peek(at))
}

pub fn frame(n64: &mut N64) {
    n64.run_frame([Some(Pad::default()), None, None, None]);
}

/// B to itself, and the NOP after it.
pub const STOP: [u32; 2] = [0x1000_FFFF, 0];

#[test]
fn boots_the_cartridges_own_code() {
    // SW r22, 0x100(r0) by way of LUI r8, 0x8000.
    let rom = cartridge(&[0x3C08_8000, 0xAD16_0100, STOP[0], STOP[1]]);
    let swapped = |by: usize, order: [usize; 4]| -> Vec<u8> {
        rom.chunks(by).flat_map(|word| order.map(|n| word[n])).collect()
    };
    for rom in [rom.clone(), swapped(4, [1, 0, 3, 2]), swapped(4, [3, 2, 1, 0])] {
        let mut n64 = N64::new(rom).unwrap();
        frame(&mut n64);
        // The seed of the common lock-out chip, for boot code nobody knows.
        assert_eq!(word(&n64, 0x100), 0x3F);
        assert_eq!(n64.cpu.pc & !7, 0xFFFF_FFFF_A400_0048);
    }
    assert_eq!(N64::new(vec![0; 0x2000]).err(), Some(RomError::NotARom));
}

#[test]
fn a_field_takes_a_sixtieth_of_a_second() {
    for (country, rate) in [(b'E', 59.83), (b'P', 49.92)] {
        let mut rom = cartridge(&STOP);
        rom[0x3E] = country;
        let mut n64 = N64::new(rom).unwrap();
        for _ in 0..60 {
            frame(&mut n64);
        }
        let measured = 60.0 * CLOCK as f64 / n64.bus.now as f64;
        assert!((measured - rate).abs() < 0.05, "{measured}");
        let (ticks, clock) = n64.timing();
        assert!((clock as f64 / ticks as f64 - measured).abs() < 0.01);
    }
    assert_eq!(Cart::new(cartridge(&[])).unwrap().television, Television::Ntsc);
}

#[test]
fn a_picture_has_its_place_on_the_tv() {
    let mut n64 = running(&STOP);
    // As most games have it, and one that leaves black above and below.
    for (rows, place) in [(0x25_01FF, [0, 3, 640, 474]), (0x55_01CF, [0, 51, 640, 378])] {
        n64.bus.write_word(0x0440_0024, 0x6C_02EC);
        n64.bus.write_word(0x0440_0028, rows);
        assert_eq!(n64.place(), place);
    }
    // One that starts left of the TV, and none.
    n64.bus.write_word(0x0440_0024, 0x44_02C4);
    assert_eq!(n64.place()[0], -40);
    assert_eq!(n64.place()[2], 640);
    n64.bus.write_word(0x0440_0024, 0);
    assert_eq!(n64.place()[2], 0);
}

#[test]
fn runs_code_written_over_code() {
    let mut n64 = running(&[
        0x3C08_8000, // LUI r8, 0x8000
        0x2409_0003, // ADDIU r9, r0, 3
        0x3C0A_256B, // LUI r10, 0x256B
        0x354A_0010, // ORI r10, r10, 0x10: the next instruction's code
        0x256B_0010, // ADDIU r11, r11, 0x10
        0x254A_0001, // ADDIU r10, r10, 1
        0xAD0A_1010, // SW r10, 0x1010(r8): over the ADDIU of r11
        0x2529_FFFF, // ADDIU r9, r9, -1
        0x1520_FFFB, // BNE r9, r0, back to the ADDIU of r11
        0,
        STOP[0],
        STOP[1],
    ]);
    n64.cpu.r[11] = 0;
    frame(&mut n64);
    assert_eq!(n64.cpu.r[11], 0x10 + 0x11 + 0x12);
}

#[test]
fn misses_in_the_tlb_have_their_own_vector() {
    let mut n64 = running(&[
        0x3C08_0040, // LUI r8, 0x0040
        0x8D09_0004, // LW r9, 4(r8)
        0xAD09_0008, // SW r9, 8(r8)
        STOP[0],
        STOP[1],
    ]);
    // The handler maps both pages of the pair to 2 MB, not dirty, and goes back.
    put(
        &mut n64,
        0,
        &[
            0x341A_801A, // ORI r26, r0, 0x801A
            0x409A_1000, // MTC0 r26, EntryLo0
            0x409A_1800, // MTC0 r26, EntryLo1
            0x277B_0001, // ADDIU r27, r27, 1
            0x4200_0006, // TLBWR
            0x4200_0018, // ERET
        ],
    );
    put(&mut n64, 0x180, &STOP);
    put(&mut n64, 0x20_0004, &[0x1234_5678]);
    frame(&mut n64);
    assert_eq!(n64.cpu.r[9], 0x1234_5678);
    assert_eq!(n64.cpu.r[27], 1);
    // The store found the page clean: exception 1, at the common vector.
    assert_eq!(n64.cpu.pc & !7, 0xFFFF_FFFF_8000_0180);
    assert_eq!(n64.cpu.cause >> 2 & 31, 1);
    assert_eq!(n64.cpu.epc, 0xFFFF_FFFF_8000_1008);
    assert_eq!(word(&n64, 0x20_0008), 0);
}

#[test]
fn interrupts_once_a_field() {
    let mut n64 = running(&STOP);
    // Counts, clears the VI's interrupt and goes back.
    put(&mut n64, 0x180, &[0x277B_0001, 0x3C1A_A440, 0xAF40_0010, 0x4200_0018]);
    let mi = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0430_0000 + at, value);
    mi(&mut n64, 12, 1 << 7);
    n64.bus.write_word(0x0440_000C, 0x200);
    n64.cpu.status |= 0x401;
    for _ in 0..10 {
        frame(&mut n64);
    }
    assert_eq!(n64.cpu.r[27], 10);
}

#[test]
fn rounds_the_ways_the_fcsr_says() {
    let rules = |mode| Rules { mode, flush: false };
    let third = [0, 1, 2, 3].map(|mode| float::div(1.0_f32, 3.0, rules(mode)));
    assert_eq!(third.map(|(x, _)| x.to_bits() & 0xF), [0xB, 0xA, 0xB, 0xA]);
    assert!(third.iter().all(|&(_, causes)| causes == INEXACT));
    // Too small to see in the sum, but for the direction.
    let sum = [0, 1, 2, 3].map(|mode| float::add(1.0_f64, -1e-300, rules(mode)).0);
    let below = 1.0_f64.next_down();
    assert_eq!(sum, [1.0, below, 1.0, below]);
    let huge = [0, 1, 2, 3].map(|mode| float::mul(f32::MAX, 2.0, rules(mode)));
    let most = (f32::MAX, OVERFLOW | INEXACT);
    let infinite = (f32::INFINITY, OVERFLOW | INEXACT);
    assert_eq!(huge, [infinite, most, infinite, most]);
    assert_eq!(float::sub(1.0_f32, 1.0, rules(3)).0.to_bits(), 1 << 31);
    assert_eq!(float::div(-1.0_f32, 0.0, rules(0)), (f32::NEG_INFINITY, DIVISION));
}

#[test]
fn leaves_denormals_to_software() {
    let least = f32::MIN_POSITIVE;
    let rules = |mode, flush| Rules { mode, flush };
    assert_eq!(float::add(least / 2.0, 1.0, rules(0, true)).1, UNIMPLEMENTED);
    assert_eq!(float::mul(least, 0.5, rules(0, false)).1, UNIMPLEMENTED);
    let flushed = [0, 1, 2, 3].map(|mode| float::mul(least, 0.5, rules(mode, true)));
    assert_eq!(flushed.map(|(x, _)| x), [0.0, 0.0, least, 0.0]);
    assert!(flushed.iter().all(|&(_, causes)| causes == UNDERFLOW | INEXACT));
    // So is what only the rounding makes the least normal number.
    let almost = float::div(least, 1.0_f32.next_up(), rules(2, true));
    assert_eq!(almost, (least, UNDERFLOW | INEXACT));
    assert_eq!(float::div(least, 1.0_f32.next_up(), rules(2, false)).1, UNIMPLEMENTED);
    // The kinds of NaN are the other way round from today's.
    assert_eq!(float::add(f32::from_bits(0x7F80_0001), 1.0, rules(0, true)).1, UNIMPLEMENTED);
    let (nan, causes) = float::add(f32::from_bits(0x7FC0_0000), 1.0, rules(0, true));
    assert_eq!((nan.to_bits(), causes), (0x7FBF_FFFF, INVALID));
}

#[test]
fn copies_from_the_cartridge() {
    let mut n64 = running(&STOP);
    let pi = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0460_0000 + at, value);
    pi(&mut n64, 0, 0x2000);
    pi(&mut n64, 4, 0x1000_2000);
    pi(&mut n64, 12, 0x1FF);
    assert_eq!(n64.bus.read_word(0x0460_0010) & 1, 1);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0460_0010), 8);
    assert!((0..0x80).all(|n| word(&n64, 0x2000 + n * 4) == 0x2000 + n as u32 * 4));
    assert_eq!(word(&n64, 0x2200), 0);
    assert_eq!(n64.bus.read_word(0x0460_0004), 0x1000_2200);
    // Reads by halves: the second half of a word comes from the next one.
    assert_eq!(n64.bus.read_word(0x1000_2000), 0x2000);
    put(&mut n64, 0x3000, &[0; 4]);
    // To an address of 6 more than a multiple of 8: the first block of 128 loses six bytes.
    pi(&mut n64, 0, 0x3006);
    pi(&mut n64, 4, 0x1000_2000);
    pi(&mut n64, 12, 0xF);
    frame(&mut n64);
    assert_eq!([word(&n64, 0x3004), word(&n64, 0x3008)], [0, 0x2000_0000]);
    assert_eq!([word(&n64, 0x300C), word(&n64, 0x3010)], [0x2004_0000, 0]);
}

#[test]
fn copies_rows_into_the_rsps_memory() {
    let mut n64 = running(&STOP);
    put(&mut n64, 0x4000, &(0..16).collect::<Vec<_>>());
    let sp = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0404_0000 + at, value);
    // Two rows of 8 bytes, 16 left out in between, to the data memory's last eight bytes and
    // around to its first.
    sp(&mut n64, 0, 0xFF8);
    sp(&mut n64, 4, 0x4000);
    sp(&mut n64, 8, 16 << 20 | 1 << 12 | 7);
    assert_ne!(n64.bus.sp.next, u64::MAX);
    assert_eq!(n64.bus.read_word(0x0400_0FFC), 1);
    assert_eq!(n64.bus.read_word(0x0400_0000), 6);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0404_0018), 0);
}

/// Puts a program in the RSP's memory and lets it go, to give an interrupt at its BREAK.
fn start_rsp(n64: &mut N64, code: &[u32]) {
    for (n, word) in code.iter().enumerate() {
        n64.bus.write_word(0x0400_1000 + n as u32 * 4, *word);
    }
    n64.bus.write_word(0x0408_0000, 0);
    n64.bus.write_word(0x0404_0010, 1 | 1 << 8);
}

const BREAK: u32 = 0xD;

/// Its program for the RSP is not there to run; what it leaves is, and only that once.
#[test]
fn the_6105s_check_is_passed_without_its_program() {
    let mut n64 = running(&STOP);
    n64.bus.rsp.checks = true;
    n64.bus.write_word(0x0400_0040, 0x1234_5678);
    // SW r4, 0(r0); SW r5, 4(r0); then a BREAK.
    let code = [0xAC04_0000, 0xAC05_0004, BREAK];
    start_rsp(&mut n64, &code);
    assert_eq!(n64.bus.read_word(0x0404_0010) & 3, 3);
    start_rsp(&mut n64, &code);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0400_0000), 0x1234_5678);
    assert!((0x4_C000..0x5_0000).contains(&n64.bus.read_word(0x0400_0004)));
}

/// By the RDP's clock, and over many of the stretches that the RSP runs in.
#[test]
fn asking_for_a_taken_semaphore_costs_the_rsp_time() {
    let mut n64 = running(&STOP);
    start_rsp(
        &mut n64,
        &[
            0x4002_6000, // MFC0 r2, the clock
            0x4001_3800, // MFC0 r1, the semaphore, which takes it
            0x2405_4E20, // ADDIU r5, r0, 20000
            0x4003_3800, // MFC0 r3, the semaphore
            0x20A5_FFFF, // ADDI r5, r5, -1
            0x14A0_FFFD, // BNEZ r5, back to the MFC0
            0,
            0x4004_6000, // MFC0 r4, the clock
            0xAC02_0000, // SW r2, 0(r0)
            0xAC04_0004, // SW r4, 4(r0)
            BREAK,
        ],
    );
    frame(&mut n64);
    let [from, to] = [0x0400_0000, 0x0400_0004].map(|at| n64.bus.read_word(at));
    // Four instructions a round and what waiting costs; taking it costs nothing more.
    assert_eq!(to - from, 3 + 20000 * (4 + 3));
}

/// The code's loads take the quick way or the plain one, by where they are from; and the first
/// time always the plain one.
#[test]
fn a_game_may_look_at_a_pixel_that_is_still_to_be_drawn() {
    for upper in [0x8010, 0xA010] {
        let mut n64 = running(&[
            0x3C08_0000 | upper, // LUI r8, the picture
            0x8509_0010,         // LH r9, 0x10(r8)
            0x1000_FFFE,         // B to the LH, and on
            0,
        ]);
        n64.put_off_drawing(true);
        let bus = &mut n64.bus;
        for word in [
            0x3F << 56 | 2 << 51 | 319 << 32 | 0x10_0000,
            0x2D << 56 | 320 << 14 | 240 << 2,
            0x2F << 56 | 3 << 52,
            0x37 << 56 | 0x1234_1234,
            0x36 << 56 | 319 << 46 | 239 << 34,
        ] {
            bus.dp.rdp.take(word, &mut bus.ram);
        }
        assert!(n64.bus.ram.owes());
        let until = n64.bus.now + 400;
        n64.cpu.run(&mut n64.bus, until);
        assert_eq!(n64.cpu.r[9], 0x1234);
        assert!(n64.bus.ram.owes());
    }
}

#[test]
fn runs_the_rsps_program() {
    let mut n64 = running(&STOP);
    put(&mut n64, 0x4000, &[0x0001_0002, 0x7FFF_8000, 0, 0xFFFF_0005]);
    start_rsp(
        &mut n64,
        &[
            // 16 bytes from 0x4000 to 0x100.
            0x2001_0100, // ADDI r1, r0, 0x100
            0x2002_4000, // ADDI r2, r0, 0x4000
            0x2003_000F, // ADDI r3, r0, 15
            0x4081_0000, // MTC0 r1, SP_MEM_ADDR
            0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
            0x4083_1000, // MTC0 r3, SP_RD_LEN
            // Until that is over.
            0x4004_3000, // MFC0 r4, SP_DMA_BUSY
            0x1480_FFFE, // BNE r4, r0, the last
            0x20A5_0001, // ADDI r5, r5, 1
            0xC821_2000, // LQV v1, 0(r1)
            0x4B21_0890, // VADD v2, v1, v1[1]
            0xE822_2000, // SQV v2, 0(r1)
            // And back, to 0x4010.
            0x2042_0010, // ADDI r2, r2, 0x10
            0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
            0x4083_1800, // MTC0 r3, SP_WR_LEN
            0xAC05_0000, // SW r5, 0(r0)
            BREAK,
            0xAC00_0000, // SW r0, 0(r0), which it must not get to
        ],
    );
    assert_eq!(n64.bus.read_word(0x0404_0010) & 3, 0);
    frame(&mut n64);
    let sums = [0x4010, 0x4014, 0x4018, 0x401C].map(|at| word(&n64, at));
    assert_eq!(sums, [0x0003_0004, 0x7FFF_8002, 0x0002_0002, 0x0001_0007]);
    // Halted by the BREAK, which counts.
    assert_eq!(n64.bus.read_word(0x0404_0010), 0x43);
    assert_eq!(n64.bus.read_word(0x0408_0000), 0x44);
    assert_eq!(n64.bus.mi.pending & 1, 1);
    // It had to wait, but not for long.
    assert!((2..20).contains(&n64.bus.read_word(0x0400_0000)));
}

#[test]
fn starts_the_rsps_second_transfer_in_time() {
    let mut n64 = running(&STOP);
    put(&mut n64, 0x4000, &[1, 2, 3, 4]);
    let mut code = vec![
        0x2002_4000, // ADDI r2, r0, 0x4000
        0x2003_0007, // ADDI r3, r0, 7
        0x4080_0000, // MTC0 r0, SP_MEM_ADDR
        0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
        0x4083_1000, // MTC0 r3, SP_RD_LEN
        0x2042_0008, // ADDI r2, r2, 8
        0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
        0x4083_1000, // MTC0 r3, SP_RD_LEN
    ];
    // Over what the first brings; and it never asks whether they are over.
    code.extend([0; 60]);
    code.extend([0x8C04_0000, 0xAC04_0100, BREAK]); // LW r4, 0(r0); SW r4, 0x100(r0)
    start_rsp(&mut n64, &code);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0400_0100), 3);
}

#[test]
fn estimates_reciprocals_as_the_rsp() {
    let mut n64 = running(&STOP);
    // 3, and -0x10000 in two halves: 1/x, 1/sqrt(x), and 1/x of all 32 bits.
    n64.bus.write_word(0x0400_0000, 0x0003_FFFF);
    n64.bus.write_word(0x0400_0004, 0);
    start_rsp(
        &mut n64,
        &[
            0xC801_2000, // LQV v1, 0(r0)
            0x4B01_00B0, // VRCP v2[0], v1[0]
            0x4B01_08B2, // VRCPH v2[1], v1[0]
            0x4B01_10B4, // VRSQ v2[2], v1[0]
            0x4B21_18B6, // VRSQH v2[3], v1[1]
            0x4B41_20B1, // VRCPL v2[4], v1[2]
            0x4B01_28B2, // VRCPH v2[5], v1[0]
            0xE802_2001, // SQV v2, 0x10(r0)
            BREAK,
        ],
    );
    frame(&mut n64);
    let results = [0x10, 0x14, 0x18].map(|at| n64.bus.read_word(0x0400_0000 + at));
    // 2^31 / 3 and 2^31 / sqrt(3), the lower half first, to 17 bits; and !(2^31 / 0xFFFF), which
    // the table has a little large.
    assert_eq!(results, [0xA000_2AAA, 0x8000_49E6, 0x7FDF_FFFF]);
}

#[test]
fn plays_one_buffer_after_the_other() {
    let mut n64 = running(&STOP);
    put(&mut n64, 0x5000, &(0..0x400).collect::<Vec<_>>());
    let ai = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0450_0000 + at, value);
    ai(&mut n64, 16, 1519); // Some 32 kHz.
    ai(&mut n64, 8, 1);
    for from in [0x5000, 0x5800] {
        ai(&mut n64, 0, from);
        ai(&mut n64, 4, 0x800);
    }
    assert_eq!(n64.bus.read_word(0x0450_000C) >> 30, 3);
    // 512 samples are 16 ms: a little less than a field.
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0450_000C) >> 30, 1);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0450_000C) >> 30, 0);
    assert_eq!(n64.bus.ai.rate() as u32, 32_027);
    // Three fields' worth, in which the right side only goes up, by the same each time, and then
    // is silent.
    frame(&mut n64);
    let mut out = Vec::new();
    n64.drain_audio(&mut out);
    assert!((out.len() as i32 - 3 * 2 * 802).abs() < 8, "{}", out.len());
    assert!(out.iter().step_by(2).all(|&left| left == 0.0));
    let right: Vec<f32> = out.into_iter().skip(1).step_by(2).collect();
    let top = right.iter().position(|&side| side > 1022.5 / 32768.0).unwrap();
    let step = 32_027.0 / 48_000.0 / 32768.0;
    for pair in right[8..top].windows(2) {
        assert!((pair[1] - pair[0] - step).abs() < step / 100.0, "{pair:?}");
    }
    assert!((1532..1540).contains(&top), "{top}");
    assert!(right[top + 8..].iter().all(|&side| side == 0.0));
}

#[test]
fn a_new_rate_leaves_no_gap() {
    let mut n64 = running(&STOP);
    // With silence after each.
    for at in [0x5000, 0x5800] {
        put(&mut n64, at, &[0x4000_4000; 0x100]);
    }
    let ai = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0450_0000 + at, value);
    let mut out = Vec::new();
    ai(&mut n64, 16, 3000);
    for (at, value) in [(8, 1), (0, 0x5000), (4, 0x400), (0, 0x5800), (4, 0x400)] {
        ai(&mut n64, at, value);
    }
    // Far faster at any moment of a sample; the last buffer's end is silent.
    let mut now = n64.bus.now;
    for n in 0..150 {
        now += 7919;
        n64.cpu.run(&mut n64.bus, now);
        ai(&mut n64, 16, if n % 2 == 0 { 400 } else { 3000 });
    }
    n64.bus.ai.run(n64.bus.now, &mut n64.bus.ram);
    n64.drain_audio(&mut out);
    let end = out.iter().rposition(|&side| side > 0.49).unwrap();
    assert!(out[16..end].iter().all(|&side| side > 0.49));
}

#[test]
fn moves_a_buffer_after_one_that_ends_on_a_carry() {
    let mut n64 = running(&STOP);
    put(&mut n64, 0x5E00, &[0x4000_4000; 0x80]);
    put(&mut n64, 0x8000, &[0x4000_4000; 0x80]);
    for (at, value) in [(16, 1519), (8, 1), (0, 0x5E00), (4, 0x200), (0, 0x6000), (4, 0x200)] {
        n64.bus.write_word(0x0450_0000 + at, value);
    }
    frame(&mut n64);
    let mut out = Vec::new();
    n64.drain_audio(&mut out);
    // What is at 0x6000 is silent.
    assert!(out[16..2 * 375].iter().all(|side| (side - 0.5).abs() < 0.001));
}

#[test]
fn asks_the_controllers() {
    let mut n64 = running(&STOP);
    // What is there, and what is pressed, on the first port; the same of the second.
    let mut packet = [0_u8; 64];
    packet[..8].copy_from_slice(&[0xFF, 1, 4, 1, 0, 0, 0, 0]);
    packet[8..14].copy_from_slice(&[1, 3, 0, 0, 0, 0]);
    packet[14] = 0xFE;
    packet[63] = 1;
    for (n, byte) in packet.into_iter().enumerate() {
        n64.bus.ram.write(0x6000 + n, [byte]);
    }
    n64.bus.si.pads = [Some(Pad { buttons: 0x9001, stick: (80, -80) }), None, None, None];
    let si = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0480_0000 + at, value);
    si(&mut n64, 0, 0x6000);
    si(&mut n64, 0x10, 0);
    si(&mut n64, 0, 0x6100);
    si(&mut n64, 4, 0);
    assert_eq!(n64.bus.ram.read(0x6100), [0xFF, 1, 4, 1, 0x90, 1, 80, 176]);
    assert_eq!(n64.bus.ram.read(0x6108), [1, 0x83, 0]);
}

/// What a copy of `length` bytes to `to` leaves around there, of a cartridge that holds each
/// byte's own offset: how many bytes, and which are not `n` at `n`.
fn copied(to: u32, length: u32) -> (usize, Vec<(usize, u8)>) {
    let mut rom = cartridge(&[]);
    (0..0x1000).for_each(|n| rom[0x2000 + n] = n as u8);
    let mut n64 = N64::new(rom).unwrap();
    n64.cpu.jump(0xFFFF_FFFF_A400_0040);
    n64.bus.sp.memory[0x40..0x44].copy_from_slice(&STOP[0].to_be_bytes());
    n64.bus.sp.memory[0x44..0x48].fill(0);
    (0..0x1000).for_each(|n| n64.bus.ram.write(0x1_0000 + n, [0xAA]));
    n64.bus.write_word(0x0460_0000, to);
    n64.bus.write_word(0x0460_0004, 0x1000_2000);
    n64.bus.write_word(0x0460_000C, length - 1);
    frame(&mut n64);
    let bytes: Vec<u8> = (0..0x200).map(|n| n64.bus.ram.read::<1>(to as usize + n)[0]).collect();
    let end = bytes.iter().rposition(|&byte| byte != 0xAA).map_or(0, |n| n + 1);
    let off = (0..end).filter(|&n| bytes[n] != n as u8).map(|n| (n, bytes[n])).collect();
    (end, off)
}

#[test]
fn copies_to_the_end_of_a_page() {
    // As nemu64-test found it on a console.
    assert_eq!(copied(0x1_07C6, 50), (44, vec![]));
    assert_eq!(copied(0x1_07C6, 66).1, (52..58).map(|n| (n, 0xAA)).collect::<Vec<_>>());
    // In a page's last eight bytes there is a second hole, and the rest moves up.
    let (end, off) = copied(0x1_07FC, 224);
    assert_eq!(end, 228);
    let moved = (128..132).map(|n| (n, 0xAA)).chain((132..228).map(|n| (n, n as u8 - 4)));
    assert_eq!(off, (0..4).map(|n| (n, 0xAA)).chain(moved).collect::<Vec<_>>());
}

#[test]
fn a_transfer_takes_time_by_its_pages_halfwords_and_blocks() {
    let mut n64 = running(&STOP);
    // 65 halfwords, in one page, and one of them in a second block.
    n64.bus.write_word(0x0460_000C, 129);
    let now = n64.bus.now;
    let cycles = (0x40 + 1) + 65 * (0x12 + 1 + 3 + 1) + 2 * 30;
    assert_eq!(n64.bus.pi.next - now, cycles * 3 / 2);
}

#[test]
fn the_first_megabyte_takes_as_long_as_the_boot_code_expects() {
    let mut n64 = running(&STOP);
    let length = 0x10_0000;
    n64.bus.write_word(0x0460_0000, 0x1000);
    n64.bus.write_word(0x0460_0004, 0x1000_0000);
    n64.bus.write_word(0x0460_000C, length - 1);
    // Two RCP cycles make three of the CPU's.
    let cycles = (n64.bus.pi.next - n64.bus.now) * 2 / 3;
    assert_eq!(n64.bus.read_word(0x0460_0010) & 1, 1);
    // A wait for each page of 512 bytes, and a pulse and a release for each halfword.
    let length = length as u64;
    let bus = length / 512 * (0x40 + 1) + length / 2 * (0x12 + 1 + 3 + 1);
    let blocks = length / 128;
    assert!((bus + blocks * 24..=bus + blocks * 37).contains(&cycles), "{cycles}");
}

#[test]
fn a_busy_dma_takes_no_orders_and_ends_at_the_memorys_end() {
    let mut n64 = running(&STOP);
    let pi = |n64: &mut N64, at: u32, value: u32| n64.bus.write_word(0x0460_0000 + at, value);
    pi(&mut n64, 0, 0x7F_FFF8);
    pi(&mut n64, 4, 0x1000_2000);
    pi(&mut n64, 12, 0x1FF);
    pi(&mut n64, 0, 0);
    assert_eq!(n64.bus.read_word(0x0460_0010), 5);
    // A load by the CPU in the meantime does not lead it astray.
    assert_eq!(n64.bus.read_word(0x1000_5000), 0x5000);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0460_0010), 12);
    assert_eq!(word(&n64, 0x7F_FFFC), 0x2004);
    // Not over the exception handlers, which the address would wrap round to.
    assert_eq!(word(&n64, 0), 0);
}

#[test]
fn a_jump_to_nowhere_says_where() {
    // JR r8, whose delay slot drops the line being run.
    let mut n64 = running(&[0x0100_0008, 0x4080_2800]);
    put(&mut n64, 0x180, &STOP);
    n64.cpu.r[8] = !0;
    frame(&mut n64);
    assert_eq!(n64.cpu.epc, !0);
    assert_eq!(n64.cpu.cause >> 2 & 31, 4);
}

#[test]
fn weaves_an_interlaced_pictures_fields() {
    // Both where the first line's address is a multiple of two lines and where it is not.
    for base in [0x10_0000, 0x10_0200] {
        let mut n64 = running(&STOP);
        for y in 0..480 {
            let line = [(y as u16 + 1) << 1; 1].map(u16::to_be_bytes)[0];
            n64.bus.ram.write(base + y * 1280, line);
        }
        let registers = [
            (0, 0x42),
            (2, 1280),
            (6, 524),
            (7, 0xC15),
            (9, 0x6C_02EC),
            (10, 0x23_0203),
            (12, 0x400),
            (13, 0x400),
        ];
        for (n, value) in registers {
            n64.bus.write_word(0x0440_0000 + n * 4, value);
        }
        for field in 0..6 {
            n64.bus.write_word(0x0440_0004, (base + field % 2 * 1280) as u32);
            frame(&mut n64);
            let (picture, size) = n64.picture();
            assert_eq!(size, (640, 480));
            // The very first field may still be a line off.
            if field > 0 {
                assert_eq!([picture[0][2], picture[640][2]], [8, 16], "field {field}");
            }
        }
        // A field the game is late with, and one after.
        for (field, y) in [(6, 1), (7, 1), (8, 0), (9, 1)] {
            n64.bus.write_word(0x0440_0004, (base + y * 1280) as u32);
            frame(&mut n64);
            let first = n64.picture().0[0][2];
            assert_eq!(first == 8, field != 6, "field {field}");
        }
    }
}

/// A picture of 320 x 240 at 0x10_0000, of 32 bits, with 8 more red each pixel and 16 more green
/// each line, shown as the registers `set` have it.
fn shown(set: &[(u32, u32)]) -> (Vec<[u8; 4]>, (usize, usize)) {
    let mut n64 = running(&STOP);
    for at in 0..320 * 240 {
        let (x, y) = (at % 320, at / 320);
        let pixel = [(x * 8) as u8, (y * 16) as u8, 9, 0xE0];
        n64.bus.ram.write(0x10_0000 + at * 4, pixel);
    }
    let usual = [(0, 3), (1, 0x10_0000), (2, 320), (6, 525), (9, 0x6C_02EC), (10, 0x25_01FF)];
    for &(n, value) in usual.iter().chain(&[(12, 0x200), (13, 0x400)]).chain(set) {
        n64.bus.write_word(0x0440_0000 + n * 4, value);
    }
    frame(&mut n64);
    let (picture, size) = n64.picture();
    (picture.to_vec(), size)
}

#[test]
fn the_tvs_pixels_lie_between_the_pictures() {
    let at = |(picture, (width, _)): &(Vec<[u8; 4]>, (usize, usize)), x: usize, y: usize| {
        [0, 1, 2].map(|part| picture[y * width + x][part])
    };
    let usual = shown(&[]);
    assert_eq!(usual.1, (640, 237));
    assert_eq!([0, 1, 2, 3].map(|x| at(&usual, x, 1)[0]), [0, 4, 8, 12]);
    // The last has none after it to go on to.
    assert_eq!([638, 639].map(|x| at(&usual, x, 0)[0]), [248, 248]);
    assert_eq!(at(&usual, 0, 2), [0, 32, 9]);
    // From half a pixel on, and three quarters of a line.
    let moved = shown(&[(12, 0x200_0200), (13, 0x300_0400)]);
    assert_eq!([at(&moved, 0, 0), at(&moved, 1, 1)], [[4, 12, 9], [8, 28, 9]]);
    // Without mixing.
    let plain = shown(&[(0, 0x303), (12, 0x200_0200), (13, 0x300_0400)]);
    assert_eq!([at(&plain, 0, 0), at(&plain, 1, 1)], [[0, 0, 9], [8, 16, 9]]);
    assert_eq!(at(&shown(&[(0, 0x0B)]), 8, 0), [90, 0, 48]);
    // One field between the other's lines, from the same picture.
    let laced = shown(&[(0, 0x43), (6, 524)]);
    assert_eq!(laced.1, (640, 474));
    assert_eq!([0, 1, 2].map(|y| at(&laced, 0, y)[1]), [0, 8, 16]);
    // The same bit, but fields a whole number of lines long.
    assert_eq!(shown(&[(0, 0x43)]).1, (640, 237));
}

#[test]
fn keeps_no_more_sound_than_a_little() {
    let mut n64 = running(&STOP);
    n64.bus.write_word(0x0450_0008, 1);
    for _ in 0..4 {
        n64.bus.write_word(0x0450_0004, 0x3_FFF8);
        n64.bus.write_word(0x0450_0004, 0x3_FFF8);
        frame(&mut n64);
    }
    for _ in 0..200 {
        frame(&mut n64);
    }
    let mut out = Vec::new();
    // A game that has not set a rate yet has silence at the host's.
    let mut silent = running(&STOP);
    frame(&mut silent);
    silent.drain_audio(&mut out);
    assert!((out.len() as i32 - 2 * 802).abs() < 8, "{}", out.len());
    out.clear();
    n64.drain_audio(&mut out);
    assert!((0x1_0000..=0x2_0000).contains(&out.len()), "{}", out.len());
}

/// 32 bits a pixel, 16 pixels a line, at 0x10_0000.
const SHORT_LINES: u64 = 0xFF18_000F_0010_0000;
/// One cycle, no dither.
const PLAIN: u64 = 0xEF00_00F0_0000_0000;
const SYNC_FULL: u64 = 0x29 << 56;

/// Has the RDP take commands from RDRAM.
pub fn draw(n64: &mut N64, commands: &[u64]) {
    for (n, command) in commands.iter().enumerate() {
        n64.bus.ram.write(0x2000 + n * 8, command.to_be_bytes());
    }
    n64.bus.write_word(0x0410_0000, 0x2000);
    n64.bus.write_word(0x0410_0004, 0x2000 + commands.len() as u32 * 8);
}

fn pixel(n64: &N64, x: usize, y: usize) -> u32 {
    word(n64, 0x10_0000 + (y * 16 + x) * 4)
}

/// A shaded triangle that is a square, 16 x 16 at the picture's corner.
fn square(shade: u64) -> [u64; 12] {
    let mut words = [0; 12];
    words[0] = 0x0C80_0000_0000_0000 | 64 << 32 | 64 << 16;
    words[1] = 16 << 48;
    words[3] = 16 << 48;
    words[4] = shade;
    words
}

#[test]
fn draws_from_dram_and_from_dmem() {
    let mut n64 = running(&STOP);
    // Fills (1, 2) to (3, 4), ends and all.
    let fill =
        [SHORT_LINES, 0x2D00_0000_0004_0040, 0xEF30_0000_0000_0000, 0xF700_0000_1234_5678,
         0xF600_C010_0000_4008, SYNC_FULL];
    draw(&mut n64, &fill);
    let inside = |x: usize, y: usize| (1..=3).contains(&x) && (2..=4).contains(&y);
    let right = |n64: &N64| {
        (0..256).all(|n| {
            let (x, y) = (n % 16, n / 16);
            pixel(n64, x, y) == if inside(x, y) { 0x1234_5678 } else { 0 }
        })
    };
    assert!(right(&n64));
    // Its busy bit, and the interrupt once it is over.
    assert_eq!(n64.bus.read_word(0x0410_000C) & 0x20, 0x20);
    assert_eq!(n64.bus.read_word(0x0430_0008) & 0x20, 0);
    frame(&mut n64);
    assert_eq!(n64.bus.read_word(0x0410_000C) & 0x20, 0);
    assert_eq!(n64.bus.read_word(0x0430_0008) & 0x20, 0x20);

    for n in 0..256 {
        n64.bus.ram.write(0x10_0000 + n * 4, [0; 4]);
    }
    // Around the end of the RSP's memory.
    for (n, command) in fill.iter().enumerate() {
        let at = 0x0400_0000 | (0xFF0 + n as u32 * 8) & 0xFFF;
        n64.bus.write_word(at, (command >> 32) as u32);
        n64.bus.write_word(at + 4, *command as u32);
    }
    n64.bus.write_word(0x0410_000C, 2);
    n64.bus.write_word(0x0410_0000, 0xFF0);
    n64.bus.write_word(0x0410_0004, 0xFF0 + fill.len() as u32 * 8);
    assert!(right(&n64));
}

#[test]
fn blends_as_a_console_does() {
    // What libdragon's tests expect of a console: a shade of (FF, 0, FF) and alpha 7F, mixed
    // with a green fog by the shade's alpha, then with the blend color by its own alpha, FF.
    let mut n64 = running(&STOP);
    let two_cycles = 1 << 52 | 1 << 14;
    let blender = 2 << 26 | 3 << 22 | 2 << 20;
    // Both cycles give the shade, with an alpha of one.
    let combiner = 0xFC00_0000_0000_0000 | shade_combiner();
    let mut list = vec![SHORT_LINES, 0x2D00_0000_0004_0040, PLAIN | two_cycles | blender];
    list.extend([combiner, 0xF800_0000_00FF_00FF, 0xF900_0000_0000_FFFF]);
    list.extend(square(0x00FF_0000_00FF_007F));
    list.push(SYNC_FULL);
    draw(&mut n64, &list);
    for n in 0..256 {
        assert_eq!(pixel(&n64, n % 16, n / 16), 0x7787_77E0, "{n}");
    }
}

/// `(0 - 0) * 0 + shade` for the colors and `(0 - 0) * 0 + 1` for alpha, twice.
fn shade_combiner() -> u64 {
    let first = 8 << 52 | 8 << 28 | 16 << 47 | 4 << 15 | 7 << 44 | 7 << 12 | 7 << 41 | 6 << 9;
    let second = 8 << 37 | 8 << 24 | 16 << 32 | 4 << 6 | 7 << 21 | 7 << 3 | 7 << 18 | 6;
    first | second
}

#[test]
fn covers_an_edge_in_part() {
    let mut n64 = running(&STOP);
    // The right edge goes a pixel further each line, and starts at (4, 0). Coverage adds up in
    // what 32 bits have for alpha.
    let mut triangle = square(0x00FF_00FF_00FF_00FF);
    triangle[3] = 4 << 48 | 1 << 16;
    let mut list = vec![SHORT_LINES, 0x2D00_0000_0004_0040, PLAIN | 1 << 3];
    list.push(0xFC00_0000_0000_0000 | shade_combiner());
    list.extend(triangle);
    list.push(SYNC_FULL);
    draw(&mut n64, &list);
    for y in 0..12 {
        for x in 0..16 {
            // Two of the eight points of the pixel on the edge, and one less is written.
            let there = if x < y + 4 { 0xE0 } else { (x == y + 4) as u32 * 0x20 };
            assert_eq!(pixel(&n64, x, y) & 0xFF, there, "({x}, {y})");
        }
    }
}

#[test]
fn keeps_what_is_drawn_for_another_to_draw() {
    let mut n64 = running(&STOP);
    let mut list = vec![SHORT_LINES, 0x2D00_0000_0004_0040, PLAIN];
    list.push(0xFC00_0000_0000_0000 | shade_combiner());
    list.extend(square(0x00FF_00FF_00FF_00FF));
    list.extend(square(0x00FF_00FF_00FF_00FF));
    // Other modes, another place.
    list.extend([0xEF30_0000_0000_0000, 0xFF18_000F_0011_0000, 0xF600_C010_0000_4008, SYNC_FULL]);
    draw(&mut n64, &list);
    frame(&mut n64);
    assert!(n64.scene().is_none());

    n64.keep_scene(true);
    draw(&mut n64, &list);
    frame(&mut n64);
    let scene = n64.scene().unwrap();
    assert!(scene.fresh);
    assert_eq!((scene.draws.len(), scene.states.len()), (3 * scene::DRAW, 2 * scene::STATE));
    let batches: Vec<_> = scene.batches.iter().map(|b| (b.color, b.first, b.count)).collect();
    assert_eq!(batches, [(0x10_0000, 0, 2), (0x11_0000, 2, 1)]);

    // It goes on from what was taken, but not over a state.
    draw(&mut n64, &list[..16]);
    frame(&mut n64);
    let scene = n64.scene().unwrap();
    assert_eq!((scene.fresh, scene.draws.len()), (false, scene::DRAW));
    let mut state = Vec::new();
    n64.save_state(&mut state);
    n64.load_state(&state).unwrap();
    assert!(n64.scene().unwrap().fresh);
}

#[test]
fn knows_a_picture_that_was_drawn() {
    let mut n64 = running(&STOP);
    for (n, value) in [(0, 3), (1, 0x10_0000), (2, 16), (6, 525), (9, 0x6C_02EC), (10, 0x25_01FF),
        (12, 0x200), (13, 0x400)] {
        n64.bus.write_word(0x0440_0000 + n * 4, value);
    }
    let drawn = |n64: &mut N64| {
        frame(n64);
        n64.scan().unwrap().drawn
    };
    let fill = [SHORT_LINES, 0x2D00_0000_0004_03C0, 0xEF30_0000_0000_0000, 0xF603_C3BC_0000_0000,
        SYNC_FULL];
    draw(&mut n64, &fill);
    assert!(drawn(&mut n64));
    // The game's own hand goes over half of it.
    (0..2).for_each(|page| put(&mut n64, 0x10_0100 + page * 0x1000, &[1]));
    assert!(!drawn(&mut n64));
    draw(&mut n64, &fill);
    assert!(drawn(&mut n64));
}

#[test]
fn hides_what_is_further_away() {
    let mut n64 = running(&STOP);
    let depth = 0x3E00_0000_0012_0000;
    let fills = |at: u64, color: u64| {
        [0xFF10_000F_0000_0000 | at, 0xEF30_0000_0000_0000, 0xF700_0000_0000_0000 | color,
         0xF603_C03C_0000_0000]
    };
    let mut list = vec![0x2D00_0000_0004_0040, depth];
    list.extend(fills(0x12_0000, 0xFFFC_FFFC));
    // Depths from the primitive color's own, compared and written.
    let modes = PLAIN | 1 << 2 | 1 << 4 | 1 << 5;
    list.extend([SHORT_LINES, modes, 0xFC00_0000_0000_0000 | shade_combiner()]);
    for (z, shade) in [(0x4000_u64, 0x00FF_0000_0000_00FF), (0x5000, 0x0000_00FF_0000_00FF)] {
        list.push(0xEE00_0000_0000_0000 | z << 16);
        list.extend(square(shade));
    }
    draw(&mut n64, &list);
    assert_eq!(pixel(&n64, 7, 7) >> 8, 0xFF_0000);
    frame(&mut n64);
    let mut list = vec![0xEE00_0000_3000_0000];
    list.extend(square(0x0000_0000_00FF_00FF));
    draw(&mut n64, &list);
    assert_eq!(pixel(&n64, 7, 7) >> 8, 0x00_00FF);
}

/// The first texel as it is.
fn texel_combiner() -> u64 {
    // In place of the shade, and of one for alpha.
    shade_combiner() ^ (5 << 15 | 5 << 6 | 7 << 9 | 7) | 0xFC << 56
}

/// Has 16 bytes from 0x3000 on as the start of texture memory, and 16 colors after them, whose
/// red is their number, at 0x100 words there. Of these the sixth is transparent.
fn load(n64: &mut N64) -> Vec<u64> {
    put(n64, 0x3000, &[0x0123_4567, 0x89AB_CDEF, 0x0801_1001, 0x1801_2001]);
    for n in 0..16 {
        n64.bus.ram.write(0x3010 + n * 2, ((n as u16) << 11 | (n != 5) as u16).to_be_bytes());
    }
    vec![
        0x2D00_0000_0004_0040,
        0xFD10_0000_0000_3000,
        0xF510_0000_0700_0000,
        0xF300_0000_0700_7000,
        0xFD10_0000_0000_3010,
        0xF500_0100_0700_0000,
        0xF000_0000_0703_C000,
        texel_combiner(),
    ]
}

#[test]
fn looks_colors_up_in_a_table() {
    let mut n64 = running(&STOP);
    let mut list = load(&mut n64);
    // 4 bits a texel, 16 a line; with the table on.
    list.extend([0xF540_0200_0000_0000, 0xF200_0000_0003_C000]);
    list.extend([SHORT_LINES, PLAIN | 3 << 42 | 1 << 47]);
    list.extend([0xE404_0004_0000_0000, 0x0400_0400]);
    // The same in copy cycles on a picture of 16 bits, without what is transparent.
    list.extend([0xFF10_000F_0012_0000, 0xEF20_8000_0000_0001]);
    list.extend([0xE403_C000_0000_0000, 0x1000_0400, SYNC_FULL]);
    draw(&mut n64, &list);
    for n in 0..16 {
        let red = (n << 3 | n >> 2) as u32;
        assert_eq!(pixel(&n64, n, 0) >> 8, red << 16, "{n}");
        let copied = u16::from_be_bytes(n64.bus.ram.read(0x12_0000 + n * 2));
        assert_eq!(copied, if n == 5 { 0 } else { (n as u16) << 11 | 1 }, "{n}");
    }
}

#[test]
fn repeats_mirrors_and_clamps() {
    // The bits of a tile for S: a mask of 4 texels, mirrored; the mask alone; and clamped to 4.
    let ways: [(u64, [u8; 12]); 3] = [
        (1 << 8 | 2 << 4, [0, 1, 2, 3, 3, 2, 1, 0, 0, 1, 2, 3]),
        (2 << 4, [0, 1, 2, 3, 0, 1, 2, 3, 0, 1, 2, 3]),
        (1 << 9 | 4 << 4, [0, 1, 2, 3, 3, 3, 3, 3, 3, 3, 3, 3]),
    ];
    for (way, texels) in ways {
        let mut n64 = running(&STOP);
        let mut list = load(&mut n64);
        list.extend([0xF540_0200_0000_0000 | way, 0xF200_0000_0000_C000]);
        list.extend([SHORT_LINES, PLAIN | 3 << 42 | 1 << 47]);
        list.extend([0xE403_0004_0000_0000, 0x0400_0400]);
        draw(&mut n64, &list);
        let got = std::array::from_fn(|x| (pixel(&n64, x, 0) >> 27) as u8);
        assert_eq!(got, texels, "{way:X}");
    }
}

#[test]
fn neighbors_share_no_pixel() {
    // Two triangles with a common edge from (3, 0) to the lower right, each adding to what is
    // there, make a square.
    let mut left = square(0x0010_0010_0010_00FF);
    left[3] = 3 << 48 | 0x999A;
    let mut right = square(0x0010_0010_0010_00FF);
    right[0] &= !(1 << 55);
    (right[2], right[3]) = (16 << 48, 3 << 48 | 0x999A);
    let modes = PLAIN | 1 << 22 | 2 << 18 | 1 << 14 | 1 << 6;
    let mut n64 = running(&STOP);
    let mut list = vec![SHORT_LINES, 0x2D00_0000_0004_0040, modes];
    list.push(0xFC00_0000_0000_0000 | shade_combiner());
    list.extend(left);
    list.extend(right);
    draw(&mut n64, &list);
    for n in 0..256 {
        assert_eq!(pixel(&n64, n % 16, n / 16) >> 8, 0x0F_0F0F, "{n}");
    }
}

#[test]
fn leaves_what_takes_long_for_later() {
    let mut n64 = running(&STOP);
    let mut list = vec![SHORT_LINES, 0x2D00_0000_00FF_CFFC, 0xEF30_0000_0000_0000];
    list.extend([0xF6FF_CFFC_0000_0000; 20]);
    list.push(SYNC_FULL);
    draw(&mut n64, &list);
    let end = n64.bus.read_word(0x0410_0004);
    assert!(n64.bus.read_word(0x0410_0008) < end);
    let mut frames = 0;
    while n64.bus.read_word(0x0430_0008) & 0x20 == 0 {
        frame(&mut n64);
        frames += 1;
    }
    assert!((3..10).contains(&frames), "{frames}");
    assert_eq!(n64.bus.read_word(0x0410_0008), end);
}

/// A console with everything in the middle of something: the CPU counts, the RSP multiplies and
/// copies, the RDP has a list for many fields, and sound plays, with more to come.
pub fn busy() -> N64 {
    // LUI r8, 0x8000; LW r9, 0x7000(r8); ADDIU r9, r9, 1; SW r9, 0x7000(r8); B the LW.
    let mut n64 =
        running(&[0x3C08_8000, 0x8D09_7000, 0x2529_0001, 0xAD09_7000, 0x1000_FFFC, 0]);
    start_rsp(
        &mut n64,
        &[
            0x2001_0100, // ADDI r1, r0, 0x100
            0x2002_6000, // ADDI r2, r0, 0x6000
            0x2003_000F, // ADDI r3, r0, 15
            0x20A5_0001, // ADDI r5, r5, 1
            0x4885_1000, // MTC2 r5, v2[0]
            0x4B02_1088, // VMACF v2, v2, v2[0]
            0xE822_2000, // SQV v2, 0(r1)
            0x4081_0000, // MTC0 r1, SP_MEM_ADDR
            0x4082_0800, // MTC0 r2, SP_DRAM_ADDR
            0x4083_1800, // MTC0 r3, SP_WR_LEN
            0x0800_0403, // J 0x100C
            0,
        ],
    );
    let picture = [(0, 2), (4, 0x10_0000), (8, 320), (0x24, 0x6C_02EC), (0x28, 0x23_0203)];
    let scales = [(0x30, 0x200), (0x34, 0x400)];
    for (at, value) in picture.into_iter().chain(scales) {
        n64.bus.write_word(0x0440_0000 + at, value);
    }
    put(&mut n64, 0x3_0000, &(0..0x4000).map(|n| n * 0x1_0003).collect::<Vec<_>>());
    let sound = [(16, 1519), (8, 1), (0, 0x3_0000), (4, 0x4008), (0, 0x3_4008), (4, 0x4000)];
    for (at, value) in sound {
        n64.bus.write_word(0x0450_0000 + at, value);
    }
    // 320 pixels of 16 bits a line; the environment's color, another each time.
    let color = 5 << 15 | 5 << 9 | 5 << 6 | 5;
    let mut list = vec![0xFF10_013F_0010_0000, 0x2D00_0000_0050_03C0];
    list.extend([0xFC00_0000_0000_0000 | color, PLAIN | 1 << 3]);
    for n in 0..100 {
        let color = 0xFB00_0000_0000_00FF + n * 0x0305_0700;
        list.extend([color, 0xF650_03C0_0000_0000 | n << 14]);
    }
    list.push(SYNC_FULL);
    draw(&mut n64, &list);
    n64
}

#[test]
fn a_list_waits_for_the_one_before() {
    let mut n64 = running(&STOP);
    let slow = [0xFF18_000F_0020_0000, 0x2D00_0000_00FF_CFFC, 0xEF30_0000_0000_0000];
    let mut list = slow.to_vec();
    list.extend([0xF6FF_CFFC_0000_0000; 20]);
    let fill = |at: u64, color: u64| {
        [0xFF18_000F_0000_0000 | at, 0xF700_0000_0000_0000 | color, 0xF600_C00C_0000_0000]
    };
    list.extend(fill(0x10_0000, 0x1234_5678));
    draw(&mut n64, &list);
    for (n, command) in fill(0x11_0000, 0x9ABC_DEF0).iter().chain([&SYNC_FULL]).enumerate() {
        n64.bus.ram.write(0x3000 + n * 8, command.to_be_bytes());
    }
    // Busy with the first, and holding the second.
    assert_eq!(n64.bus.read_word(0x0410_000C) & 0x760, 0x160);
    n64.bus.write_word(0x0410_0000, 0x3000);
    n64.bus.write_word(0x0410_0004, 0x3020);
    assert_eq!(n64.bus.read_word(0x0410_000C) & 0x760, 0x760);
    assert!(n64.bus.read_word(0x0410_0008) < 0x3000);
    (0..10).for_each(|_| frame(&mut n64));
    assert_eq!([word(&n64, 0x10_0000), word(&n64, 0x11_0000)], [0x1234_5678, 0x9ABC_DEF0]);
    assert_eq!(n64.bus.read_word(0x0410_000C) & 0x760, 0);
    assert_eq!(n64.bus.read_word(0x0410_0008), 0x3020);
}

#[test]
fn draws_nothing_past_the_memorys_end() {
    let mut n64 = running(&STOP);
    // 8 bits a pixel, from 8 bytes before the end on.
    let list = [0xFF48_000F_007F_FFF8, 0x2D00_0000_0004_0040, 0xEF30_0000_0000_0000,
        0xF700_0000_FFFF_FFFF, 0xF603_C03C_0000_4000];
    draw(&mut n64, &list);
    assert_eq!(n64.bus.ram.read(0x7F_FFF8), [0, 255, 255, 255, 255, 255, 255, 255]);
    assert!((0..0x100).all(|at| n64.bus.ram.read(at) == [0]));
}

#[test]
fn says_how_far_a_transfer_is() {
    let mut n64 = running(&STOP);
    n64.bus.write_word(0x0404_0000, 0);
    n64.bus.write_word(0x0404_0004, 0x8000);
    n64.bus.write_word(0x0404_0008, 0xFFF);
    let places: Vec<u32> = (0..100).map(|_| n64.bus.read_word(0x0404_0000)).collect();
    // It ends where it began.
    let most = (0..100).max_by_key(|&n| places[n]).unwrap();
    assert!(places[..=most].is_sorted() && places[most] > 0xE00);
    assert!(places[most + 1..].iter().all(|&at| at == 0));
    assert_eq!(n64.bus.read_word(0x0404_0000), 0);
    assert_eq!(n64.bus.read_word(0x0404_0004), 0x9000);
}
