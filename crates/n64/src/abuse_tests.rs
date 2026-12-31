//! ROMs, saves and states made up at random: a console runs them or refuses them, and never panics
//! or hangs. `ABUSE_ROUNDS=20000 cargo test --release abuse` tries more, and `ABUSE_SEED` others.

use crate::{Accessory, CLOCK_SAVE, GamePak, N64, Pad, split_clock};

/// Marsaglia's xorshift.
struct Dice(u64);

impl Dice {
    fn roll(&mut self) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 8) as usize
    }

    fn word(&mut self) -> u32 {
        self.roll() as u32
    }

    fn one_in(&mut self, n: usize) -> bool {
        self.roll().is_multiple_of(n)
    }

    fn pick<T: Copy>(&mut self, from: &[T]) -> T {
        from[self.roll() % from.len()]
    }

    /// A number like those that make trouble: small, large, or with one bit.
    fn odd(&mut self) -> u32 {
        match self.roll() % 8 {
            0 => 0,
            1 => !0,
            2 => 1 << (self.roll() % 32),
            3 => (1_u32 << (self.roll() % 32)).wrapping_sub(1),
            4 => self.word() % 256,
            5 => self.word() & 0x7F_FFF8,
            _ => self.word(),
        }
    }

    fn fill(&mut self, bytes: &mut [u8]) {
        bytes.fill_with(|| self.roll() as u8);
    }
}

/// Where the RCP's registers are and how many bytes of them there are; the memories of the RSP
/// and the PIF; and what is on the cartridge's bus.
const PLACES: [(u32, u32); 16] = [
    (0x0400_0000, 0x2000),
    (0x0404_0000, 0x20),
    (0x0404_0000, 0x20),
    (0x0408_0000, 8),
    (0x0410_0000, 0x20),
    (0x0410_0000, 0x20),
    (0x0430_0000, 0x10),
    (0x0440_0000, 0x38),
    (0x0450_0000, 0x18),
    (0x0460_0000, 0x34),
    (0x0470_0000, 0x20),
    (0x0480_0000, 0x1C),
    (0x0500_0000, 0x1000),
    (0x0800_0000, 0x2_0000),
    (0x1000_0000, 0x4_0000),
    (0x1FC0_07C0, 0x40),
];

/// Code for the CPU: mostly loads and stores to registers, so that it gets somewhere, and else
/// anything.
fn program(dice: &mut Dice, words: usize) -> Vec<u32> {
    let mut code = Vec::with_capacity(words + 8);
    while code.len() < words {
        let (from, length) = dice.pick(&PLACES);
        let at = from + (dice.word() % length & !3);
        let [upper, lower] = [at + 0x8000 >> 16, at & 0xFFFF];
        let value = dice.odd();
        let register = 8 + dice.word() % 8;
        match dice.roll() % 16 {
            // LUI r1; LUI r2; ORI r2; SW r2.
            0..=7 => code.extend([
                0x3C01_A000 | upper,
                0x3C02_0000 | value >> 16,
                0x3442_0000 | value & 0xFFFF,
                0xAC22_0000 | lower,
            ]),
            // LUI r1; a load of any size.
            8..=9 => {
                let load = dice.pick(&[0x20, 0x21, 0x23, 0x24, 0x25, 0x27, 0x37]);
                code.extend([0x3C01_A000 | upper, load << 26 | 1 << 21 | register << 16 | lower]);
            }
            // To a register of the system's part, or its orders: the TLB's, and ERET.
            10 => code.push(0x4080_0000 | register << 16 | (dice.word() % 32) << 11),
            11 => code.push(0x4200_0000 | dice.pick(&[1, 2, 6, 8, 24])),
            // The FPU's.
            12 => code.push(0x4400_0000 | dice.word() & 0x03FF_FFFF),
            13 => code.push(0xBC00_0000 | dice.word() & 0x03FF_FFFF),
            14 => code.push(dice.word() & 0x03FF_FFFF),
            _ => code.push(dice.word()),
        }
    }
    // B to somewhere before, and what follows it.
    code.extend([0x1000_0000 | (dice.roll() % words) as u32 ^ 0xFFFF, 0]);
    code
}

/// Code for the RSP: its registers and vector unit more than chance alone has them.
fn vectors(dice: &mut Dice) -> u32 {
    let word = dice.word();
    match dice.roll() % 8 {
        // Of the vector unit.
        0..=2 => 0x4A00_0000 | word & 0x01FF_FFFF,
        // Its loads and stores.
        3 => 0xC800_0000 | word & 0x03FF_FFFF,
        4 => 0xE800_0000 | word & 0x03FF_FFFF,
        // The registers it shares with the CPU, but for those that halt it or start the RDP.
        5 => 0x4000_0000 | word & 0x001F_0000 | dice.pick(&[0, 1, 2, 3, 4, 7, 8, 11, 12]) << 11,
        // ORI.
        6 => 0x3400_0000 | word & 0x03FF_FFFF,
        _ => word,
    }
}

/// Commands for the RDP: such as set it up, and shapes that may be within its picture.
fn list(dice: &mut Dice, words: usize) -> Vec<u64> {
    let mut list = Vec::with_capacity(words + 24);
    while list.len() < words {
        let word = (dice.word() as u64) << 32 | dice.odd() as u64;
        let any = |dice: &mut Dice| dice.pick(&[0x2A, 0x2B, 0x2C, 0x2E, 0x38, 0x39, 0x3A, 0x3B]);
        // Up to 256 pixels each way, in quarters.
        let corner = |word: u64| word & 0x003F_F3FF;
        let command: u64 = match dice.roll() % 24 {
            0..=2 => any(dice),
            3 | 4 => 0x2F,
            5 | 6 => 0x35,
            7 => 0x32,
            8 => 0x3D,
            9 => 0x33,
            10 => 0x34,
            11 => 0x30,
            12 => 0x3C,
            13 => 0x3E,
            14 => 0x3F,
            15 => 0x2D,
            16 | 17 => 0x36,
            18 | 19 => 0x24 + (word & 1),
            20..=22 => 0x08 + word % 8,
            _ => dice.word() as u64 & 0x3F,
        };
        let rest = word & !0 >> 8;
        list.push(command << 56 | if dice.one_in(3) { rest } else {
            match command {
                0x24 | 0x25 | 0x36 | 0x2D => corner(word >> 32) << 32 | corner(rest),
                // A picture where the console shows one, or the depths near it.
                0x3E | 0x3F => rest & 0x0018_013F_0000_0000 | dice.pick(&[0x10_0000, 0x12_0000]),
                0x08..0x10 => rest & 0x00BF_03FF_03FF_03FF,
                _ => rest,
            }
        });
        let more = match command {
            0x24 | 0x25 => 1,
            0x08..0x10 => 3 + (command >> 2 & 1) * 8 + (command >> 1 & 1) * 8 + (command & 1) * 2,
            _ => 0,
        };
        for n in 0..more {
            let word = (dice.odd() as u64) << 32 | dice.odd() as u64;
            // Edges start within the picture, and mostly aren't flat.
            let edge = n < 3 && command < 0x10 && !dice.one_in(4);
            list.push(if edge { word & 0x00FF_FFFF_0003_FFFF } else { word });
        }
    }
    list
}

fn rom(dice: &mut Dice) -> Vec<u8> {
    let length = dice.pick(&[0x1000, 0x1004, 0x8000, 0x4_0000, 0x4_0000, 0x11_0000]);
    let mut rom = Vec::with_capacity(length + 4);
    // Quicker than a roll for each word.
    let noise: Vec<u32> = (0..0x1F3).map(|_| dice.word()).collect();
    rom.extend(noise.iter().flat_map(|word| word.to_be_bytes()).cycle().take(length));
    rom[0] = 0x80;
    let entry = dice.pick(&[0x8000_0400, 0xA400_0040, 0x8000_1000, dice.0 as u32]);
    rom[8..12].copy_from_slice(&entry.to_be_bytes());
    let game = dice.pick(&[*b"SM", *b"ED", *b"AF", *b"B7", *b"\0\0"]);
    rom[0x3C..0x3E].copy_from_slice(&game);
    rom[0x3E] = dice.pick(b"JEPBX\0");
    let code = program(dice, 0x3E0);
    for (to, word) in rom[0x40..0x1000].as_chunks_mut().0.iter_mut().zip(code) {
        *to = word.to_be_bytes();
    }
    match dice.roll() % 16 {
        0 => rom.truncate(dice.roll() % length),
        1 => rom.push(0),
        2 => rom.as_chunks_mut::<4>().0.iter_mut().for_each(|word| word.reverse()),
        3 => dice.fill(&mut rom[..4]),
        _ => {}
    }
    rom
}

/// Gives all of its parts something to do, which code made up at random hardly gets to.
fn stir(dice: &mut Dice, n64: &mut N64) {
    let code = program(dice, 0x200);
    for (n, word) in code.iter().enumerate() {
        n64.bus.ram.write(0x1000 + n * 4, word.to_be_bytes());
    }
    if !dice.one_in(4) {
        n64.cpu.jump(0xFFFF_FFFF_8000_1000);
    }
    let words = 1 + dice.roll() % 200;
    let list = list(dice, words);
    for (n, word) in list.iter().enumerate() {
        n64.bus.ram.write(0x2_0000 + n * 8, word.to_be_bytes());
    }
    let mut write = |at: u32, value: u32| n64.bus.write_word(at, value);
    // A picture, now and then an odd one.
    let usual = [
        0x0000_3002, 0x0010_0000, 320, 2, 0, 0x03E5_2239, 525, 0xC15, 0x0C15_0C15, 0x006C_02EC,
        0x0025_01FF, 0x000E_0204, 0x200, 0x400,
    ];
    for (n, value) in usual.into_iter().enumerate() {
        let value = if dice.one_in(20) { value ^ 1 << (dice.roll() % 32) } else { value };
        write(0x0440_0000 + n as u32 * 4, value);
    }
    // The RSP.
    for at in (0..0x1000).step_by(4) {
        let data = dice.odd();
        write(0x0400_0000 + at, data);
        write(0x0400_1000 + at, vectors(dice));
    }
    write(0x0404_0010, 1 | dice.odd() & 0x1FF_FE20);
    // The RDP.
    write(0x0410_000C, dice.pick(&[0x15, 0x15, 0x15, 0x2A]));
    write(0x0410_0000, 0x2_0000);
    write(0x0410_0004, 0x2_0000 + list.len() as u32 * 8);
    // Sound, twice, for one to wait.
    for register in [0, 1, 2, 4, 1] {
        write(0x0450_0000 + register * 4, dice.odd());
    }
    // To or from the cartridge.
    let cart = dice.pick(&[0x1000_0000, 0x1000_0000, 0x0800_0000, 0x0801_0000, 0x0500_0000]);
    let from = dice.word() & 0xFFFE;
    write(0x0460_0000, dice.odd());
    write(0x0460_0004, cart + from);
    write(0x0460_0008 + (dice.word() & 1) * 4, dice.word() & dice.pick(&[0x7F, 0xFFFF, 0xF_FFFF]));
    write(0x0801_0000, dice.pick(&[0xF0, 0xE1, 0xD2, 0x3C, 0x4B, 0x78, 0xB4, 0xA5]) << 24 | from);
    // The controllers, their paks and the EEPROM: commands of the lengths there are, and others.
    for at in 0..15 {
        let sent = dice.pick(&[0, 1, 2, 3, 10, 35, 0xFE, 0xFF]);
        let bytes = [sent, dice.pick(&[1, 3, 8, 33]), dice.word() % 9, dice.word() & 0xFF];
        write(0x1FC0_07C0 + at * 4, u32::from_be_bytes(bytes.map(|byte| byte as u8)));
    }
    write(0x1FC0_07FC, dice.word() & !0xFF | 1);
    write(0x0480_0000, 0x3_0000);
    write(0x0480_0004, 0);
}

/// Runs on for a frame with something of everything a host can ask for.
fn play(dice: &mut Dice, n64: &mut N64, sound: &mut Vec<f32>) {
    let stick = (dice.roll() as i8, dice.roll() as i8);
    let pad = Pad { buttons: dice.roll() as u16, stick };
    let port = dice.roll() % 4;
    let accessories =
        [Accessory::None, Accessory::ControllerPak, Accessory::RumblePak, Accessory::TransferPak];
    n64.set_accessory(port, dice.pick(&accessories));
    n64.set_resample_ratio(dice.pick(&[0.1, 0.99, 1.0, 1.01, 9.0, f64::NAN]));
    n64.set_clock_speed(dice.pick(&[0, 1, 8, u32::MAX]));
    n64.catch_up_clock(dice.pick(&[0, 1_800_000_000_000, u64::MAX]), dice.pick(&[0, u64::MAX]));
    n64.put_off_drawing(dice.one_in(2));
    n64.keep_scene(dice.one_in(2));
    n64.run_frame([Some(pad), dice.one_in(2).then_some(pad), None, Some(pad)]);
    let (ticks, rate) = n64.timing();
    assert!(ticks > 0 && rate > 0);
    if dice.one_in(3) {
        n64.settle_within(dice.roll() % 3);
    }
    let (picture, (width, height)) = n64.picture();
    assert_eq!(picture.len(), width * height);
    let dark = n64.dark_edges();
    assert!([0, 2].iter().all(|&n| dark[n] <= width && dark[n + 1] <= height));
    n64.scene();
    n64.drain_audio(sound);
    assert!(sound.iter().all(|sample| sample.is_finite()));
    sound.clear();
}

/// Files for the cartridge, its clock and the paks, of every size.
fn load(dice: &mut Dice, n64: &mut N64) {
    let sizes = [0, 1, 0x200, 0x800, 0x8000, 0x1_8000, 0x2_0000, 0x2_0030];
    let mut file = vec![0; dice.pick(&sizes)];
    dice.fill(&mut file);
    let (memory, _) = split_clock(&file);
    let taken = n64.load_battery_save(memory).is_ok();
    assert!(!taken || n64.battery_save().is_some());
    let mut clock = [0; CLOCK_SAVE];
    dice.fill(&mut clock[..CLOCK_SAVE - 16]);
    n64.load_clock_save(&clock);
    assert_eq!(n64.load_controller_pak(dice.roll() % 4, &file).is_ok(), file.len() == 0x8000);
}

/// A Game Boy cartridge whose ROM may be anything.
fn game_boy(dice: &mut Dice) -> Option<GamePak> {
    let mut rom = vec![0; 0x8000 << (dice.roll() % 3)];
    dice.fill(&mut rom[..0x200]);
    rom[0x147] = dice.pick(&[0, 1, 3, 5, 6, 0x10, 0x13, 0x1B, 0x1E, 0xFC, 0xFE, 0xFF]);
    (rom[0x148], rom[0x149]) = (dice.roll() as u8 % 4, dice.roll() as u8 % 6);
    let sum = |sum: u8, byte: &u8| sum.wrapping_sub(*byte).wrapping_sub(1);
    rom[0x14D] = rom[0x134..0x14D].iter().fold(0, sum);
    GamePak::new(intact_gb::Cartridge::new(rom).ok()?).ok()
}

/// The places in `state` that aren't in one of the big memories, where damage mostly does nothing.
fn small_parts(n64: &N64, state: &[u8]) -> Vec<usize> {
    let ram = (0..crate::rdram::SIZE).step_by(8);
    let ram: Vec<u8> = ram.flat_map(|at| n64.bus.ram.peek::<8>(at)).collect();
    let paks = n64.bus.si.slots.iter().map(|slot| &slot.memory[..]);
    let big: Vec<_> = [&ram[..], &n64.bus.sp.memory[..]]
        .into_iter()
        .chain(paks)
        .filter_map(|memory| {
            let start = &memory[..0x1000];
            // By its first bytes, which are slow to look for if there is nothing but zeros.
            let at = state.windows(0x1000).position(|part| part == start)?;
            (state.get(at..at + memory.len())? == memory).then_some(at..at + memory.len())
        })
        .collect();
    (0..state.len()).filter(|at| !big.iter().any(|memory| memory.contains(at))).collect()
}

fn try_one(dice: &mut Dice) {
    let Ok(mut n64) = N64::new(rom(dice)) else {
        return;
    };
    n64.set_cheats("80002000 0001\n\nF1000400 2400\nnonsense\n\nD0002000 0001\n81FFFFFF FFFF");
    if dice.one_in(2) {
        n64.set_game_pak(dice.roll() % 4, game_boy(dice));
    }
    let mut sound = Vec::new();
    if dice.one_in(2) {
        load(dice, &mut n64);
    }
    for _ in 0..3 {
        play(dice, &mut n64, &mut sound);
        if !dice.one_in(4) {
            stir(dice, &mut n64);
        }
    }
    load(dice, &mut n64);

    let mut whole = Vec::new();
    n64.save_snapshot(&mut whole);
    let mut other = n64.fresh();
    other.load_snapshot(&whole).unwrap();
    let parts = small_parts(&n64, &whole);
    for _ in 0..8 {
        let mut state = whole.clone();
        for _ in 0..dice.pick(&[1, 1, 2, 8]) {
            let at = parts[dice.roll() % parts.len()];
            let length = dice.pick(&[1, 1, 2, 4, 8]).min(state.len() - at);
            state[at..at + length].fill(dice.pick(&[0, 1, 0x7F, 0x80, 0xFF, dice.0 as u8]));
        }
        if dice.one_in(10) {
            state.truncate(dice.roll() % state.len());
        }
        if other.load_snapshot(&state).is_ok() {
            play(dice, &mut other, &mut sound);
            play(dice, &mut other, &mut sound);
            let mut again = Vec::new();
            other.save_snapshot(&mut again);
            other.load_snapshot(&again).unwrap();
        }
    }
}

#[test]
fn abuse() {
    let set = |name| std::env::var(name).ok().and_then(|value| value.parse().ok());
    let rounds = set("ABUSE_ROUNDS").unwrap_or(if cfg!(debug_assertions) { 4 } else { 40 });
    let seed: u64 = set("ABUSE_SEED").unwrap_or(1);
    for round in 0..rounds {
        // Named by what makes it again with one round.
        let seed = seed + round;
        println!("ABUSE_SEED={seed} ABUSE_ROUNDS=1");
        let start = std::time::Instant::now();
        try_one(&mut Dice(seed.wrapping_mul(0x9E37_79B9_7F4A_7C15) | 1));
        println!("{:?}", start.elapsed());
    }
}
