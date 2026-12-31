//! How long a frame takes with the CPU busy all along, on loops from the cache, one of whole
//! numbers and one of a matrix's kind; with the RSP busy all along, the CPU idle; and how long the
//! RDP takes for a picture as games of the time have it.
//!
//! BENCH=1 cargo test --release -p intact-n64 --lib bench -- --nocapture

use std::time::Instant;

use crate::{CLOCK, N64, Pad};

/// Ten instructions a turn, over 4 KB of data at r8.
const WHOLE: [u32; 11] = [
    0x8D0A_0000, // LW r10, 0(r8)
    0x016A_5821, // ADDU r11, r11, r10
    0x000B_60C0, // SLL r12, r11, 3
    0x018A_6026, // XOR r12, r12, r10
    0xAD0B_1000, // SW r11, 0x1000(r8)
    0x2508_0004, // ADDIU r8, r8, 4
    0x3108_0FFF, // ANDI r8, r8, 0xFFF
    0x0109_4025, // OR r8, r8, r9
    0x016C_682B, // SLTU r13, r11, r12
    0x1000_FFF6, // B the first
    0x01CD_7021, // ADDU r14, r14, r13
];

/// Eight instructions a turn, five of them the FPU's.
const FLOAT: [u32; 9] = [
    0xC500_0000, // LWC1 f0, 0(r8)
    0x4602_0102, // MUL.S f4, f0, f2
    0x4604_3180, // ADD.S f6, f6, f4
    0xC501_0004, // LWC1 f1, 4(r8)
    0x4602_0942, // MUL.S f5, f1, f2
    0x4605_3180, // ADD.S f6, f6, f5
    0xE506_1000, // SWC1 f6, 0x1000(r8)
    0x1000_FFF8, // B the first
    0x4486_3000, // MTC1 r6, f6
];

/// A vector instruction: vd of vs and vt, by its number and element.
const fn vector(number: u32, vd: u32, vs: u32, vt: u32, element: u32) -> u32 {
    0x4A00_0000 | element << 21 | vt << 16 | vs << 11 | vd << 6 | number
}

/// Twenty instructions a turn as a program for vertices has them, over 512 bytes at r1.
const VERTICES: [u32; 20] = [
    0xC821_2000, // LQV v1, 0(r1)
    0xC822_2001, // LQV v2, 0x10(r1)
    vector(6, 8, 4, 1, 8),   // VMUDN v8, v4, v1[0]
    vector(15, 8, 5, 1, 8),  // VMADH v8, v5, v1[0]
    vector(14, 9, 4, 2, 9),  // VMADN v9, v4, v2[1]
    vector(15, 9, 5, 2, 9),  // VMADH v9, v5, v2[1]
    0x8C23_0008, // LW r3, 8(r1)
    vector(13, 10, 6, 2, 0), // VMADM v10, v6, v2
    vector(20, 11, 8, 9, 0), // VADDC v11, v8, v9
    vector(16, 12, 9, 10, 0), // VADD v12, v9, v10
    vector(37, 13, 12, 7, 4), // VCH v13, v12, v7[0h]
    vector(36, 14, 11, 7, 4), // VCL v14, v11, v7[0h]
    vector(8, 15, 13, 6, 0), // VMACF v15, v13, v6
    0x0065_1821, // ADDU r3, r3, r5
    0xE82D_2020, // SQV v13, 0x200(r1)
    0xE82F_1842, // SDV v15, 0x210(r1)
    0xAC23_0408, // SW r3, 0x408(r1)
    0x2021_0020, // ADDI r1, r1, 0x20
    0x0800_0000, // J the first
    0x3021_01FF, // ANDI r1, r1, 0x1FF
];

fn rsp() {
    let mut n64 = start(&[0x1000_FFFF, 0]);
    for (n, op) in VERTICES.iter().enumerate() {
        n64.bus.write_word(0x0400_1000 + n as u32 * 4, *op);
    }
    for n in 0..0x100 {
        n64.bus.write_word(0x0400_0000 + n * 4, n.wrapping_mul(0x9E37_79B9));
    }
    n64.bus.write_word(0x0408_0000, 0);
    n64.bus.write_word(0x0404_0010, 1);
    let best = frame_time(&mut n64);
    let cycles = 62_500_000.0 / 59.94;
    println!("RSP: {:.2} ms a frame, {:.2} ns an instruction", best * 1e3, best * 1e9 / cycles);
}

/// A picture of 320 x 240 with 16 bits a pixel, drawn over two and a half times by triangles of
/// about 100 pixels with depth, antialiasing, shade and a filtered texture, in perspective:
/// `modes` are the cycles and what goes with them.
fn picture(modes: u64) -> Vec<u64> {
    let mut list = vec![
        0xED00_0000_0050_03C0, // Scissor
        0xFE00_0000_0030_0000, // Depth image
        0xEF30_0000_0000_0000, // Fill cycles
        0xFF10_013F_0030_0000,
        0xF700_0000_FFFC_FFFC,
        0xF64F_C3BC_0000_0000,
        0xFF10_013F_0020_0000,
        0xF700_0000_0001_0001,
        0xF64F_C3BC_0000_0000,
        0xEF00_0000_0000_0000 | modes,
        // The texture times the shade, and then as it is.
        0xFC12_7E24_FFFF_F9FC,
        0xF800_0000_8080_80FF, // Fog
        0xFD10_0000_0010_0000, // A texture of 32 x 32, with 16 bits, and its load
        0xF510_1000_0700_0000,
        0xF300_0000_073F_F100,
        0xF510_1000_0001_4050,
        0xF200_0000_0007_C07C,
    ];
    for layer in 0..5_u64 {
        for n in 0..352_u64 {
            // Halves of a square of 14 pixels, 22 a line.
            let (x, y) = (n % 22 * 14, n / 22 * 14);
            let left = layer & 1;
            let (top, bottom) = (y * 4 + 1, y * 4 + 57);
            list.push(0x0F00_0000_0000_0000 | left << 55 | bottom << 32 | bottom << 16 | top);
            let (tall, slope) = if left == 1 { (x, 0x1_0000) } else { (x + 14, 0xFFFF_0000) };
            list.push(tall << 48);
            list.push(tall << 48);
            list.push(tall << 48 | slope);
            // Shade: a value, its steps along and down.
            list.extend([0x0080_0060_0040_00FF, 0x0002_0001_0003_0000, 0, 0]);
            list.extend([0x0001_0002_0001_0000, 0x0001_0002_0001_0000, 0, 0]);
            // S, T and W.
            list.extend([0x0000_0000_4000_0000, 0x0010_0004_0000_0000, 0, 0]);
            list.extend([0x0004_0010_0000_0000, 0x0004_0010_0000_0000, 0, 0]);
            // Depth, nearer each layer.
            list.push((0x6000_0000 - (layer * 0x800_0000)) << 32 | 0x100);
            list.push(0x0000_0100_0000_0100);
        }
    }
    list.push(0x2900_0000_0000_0000);
    list
}

fn rdp() {
    let one = 1 << 51 | 0x2078 | 3 << 42 | 1 << 45 | 0xF0 << 32;
    let two = one | 1 << 52 | 0xC811_0000;
    for (name, modes) in [("one cycle", one | 0x0055_0000), ("two cycles, fog", two)] {
        let mut n64 = start(&[0x1000_FFFF, 0]);
        for n in 0..0x200 {
            let texels = (n as u32).wrapping_mul(0x9E37_79B9);
            n64.bus.ram.write(0x10_0000 + n * 4, texels.to_be_bytes());
        }
        let list = picture(modes);
        for (n, command) in list.iter().enumerate() {
            n64.bus.ram.write(0x4_0000 + n * 8, command.to_be_bytes());
        }
        let mut best = f64::MAX;
        for _ in 0..300 {
            let start = Instant::now();
            n64.bus.write_word(0x0410_0000, 0x4_0000);
            n64.bus.write_word(0x0410_0004, 0x4_0000 + list.len() as u32 * 8);
            best = best.min(start.elapsed().as_secs_f64());
            n64.run_frame([None; 4]);
        }
        println!("RDP, {name}: {:.2} ms a picture", best * 1e3);
    }
}

/// With the cached code at 0x1000, about to run.
fn start(code: &[u32]) -> N64 {
    let mut rom = vec![0_u8; 0x10_0000];
    rom[..4].copy_from_slice(&0x8037_1240_u32.to_be_bytes());
    let mut n64 = N64::new(rom).unwrap();
    for (n, op) in code.iter().enumerate() {
        n64.bus.ram.write(0x1000 + n * 4, op.to_be_bytes());
    }
    n64.cpu.jump(0xFFFF_FFFF_8000_1000);
    n64
}

/// The best of five runs, in seconds a frame.
fn frame_time(n64: &mut N64) -> f64 {
    const FRAMES: u32 = 300;
    let mut best = f64::MAX;
    for _ in 0..5 {
        let start = Instant::now();
        for _ in 0..FRAMES {
            n64.run_frame([Some(Pad::default()), None, None, None]);
        }
        best = best.min(start.elapsed().as_secs_f64() / FRAMES as f64);
    }
    best
}

#[test]
fn bench() {
    if std::env::var_os("BENCH").is_none() {
        return;
    }
    rdp();
    rsp();
    for (name, code) in [("whole numbers", &WHOLE[..]), ("floating point", &FLOAT)] {
        let mut n64 = start(code);
        for n in 0..0x400 {
            n64.bus.ram.write(0x4000 + n * 4, (1.0 + n as f32).to_be_bytes());
        }
        n64.cpu.r[8] = 0xFFFF_FFFF_8000_4000;
        n64.cpu.r[9] = 0xFFFF_FFFF_8000_4000;
        n64.cpu.fcsr = 0x0100_0800;
        n64.cpu.f[2] = 0.5_f32.to_bits() as u64;
        let best = frame_time(&mut n64);
        let cycles = CLOCK as f64 / 59.94;
        println!("{name}: {:.2} ms a frame, {:.2} ns a cycle", best * 1e3, best * 1e9 / cycles);
    }
}
