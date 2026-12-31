//! Runs a ROM for some frames and writes the last picture as a PNG, to look at.
//!
//! cargo run --release -p intact-n64 --example shot -- <rom.z64> <frames> <out.png>

use intact_n64::{N64, Pad};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, rom, frames, out] = &args[..] else {
        eprintln!("usage: shot <rom.z64> <frames> <out.png>");
        std::process::exit(2);
    };
    let mut n64 = N64::new(std::fs::read(rom).expect("rom")).expect("a game");
    for _ in 0..frames.parse::<u32>().expect("frames") {
        n64.run_frame([Some(Pad::default()), None, None, None]);
    }
    if n64.scan().is_none() {
        eprintln!("the game shows nothing yet");
    }
    let (picture, (width, height)) = n64.picture();
    std::fs::write(out, png(picture.as_flattened(), width, height)).expect("write");
}

/// An RGBA PNG with its pixels stored, not compressed.
fn png(rgba: &[u8], width: usize, height: usize) -> Vec<u8> {
    let mut raw = Vec::with_capacity((width * 4 + 1) * height);
    for row in rgba.chunks(width * 4) {
        raw.push(0);
        raw.extend_from_slice(row);
    }
    let mut zlib = vec![0x78, 0x01];
    let blocks: Vec<&[u8]> = raw.chunks(0xFFFF).collect();
    for (i, block) in blocks.iter().enumerate() {
        zlib.push((i + 1 == blocks.len()) as u8);
        let len = block.len() as u16;
        zlib.extend_from_slice(&len.to_le_bytes());
        zlib.extend_from_slice(&(!len).to_le_bytes());
        zlib.extend_from_slice(block);
    }
    let (mut a, mut b) = (1u32, 0u32);
    for &byte in &raw {
        a = (a + byte as u32) % 65521;
        b = (b + a) % 65521;
    }
    zlib.extend_from_slice(&(b << 16 | a).to_be_bytes());
    let mut header = Vec::new();
    header.extend_from_slice(&(width as u32).to_be_bytes());
    header.extend_from_slice(&(height as u32).to_be_bytes());
    header.extend_from_slice(&[8, 6, 0, 0, 0]);
    let mut out = b"\x89PNG\r\n\x1a\n".to_vec();
    for (kind, data) in [(b"IHDR", &header), (b"IDAT", &zlib), (b"IEND", &Vec::new())] {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        let start = out.len();
        out.extend_from_slice(kind);
        out.extend_from_slice(data);
        let crc = crc32(&out[start..]);
        out.extend_from_slice(&crc.to_be_bytes());
    }
    out
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = !0u32;
    for &byte in data {
        crc ^= byte as u32;
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                crc >> 1 ^ 0xEDB8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}
