//! Prints a hash of all frames' pictures and sound for some ROMs, to see that a change to speed
//! leaves them as they were.
//!
//! cargo run --release -p intact-n64 --example check -- <frames> <rom.z64>...

use std::time::{Duration, Instant};

use intact_n64::{N64, Pad};

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, frames, roms @ ..] = &args[..] else {
        eprintln!("usage: check <frames> <rom.z64>...");
        std::process::exit(2);
    };
    let frames: u32 = frames.parse().expect("frames");
    for path in roms {
        let mut n64 = N64::new(std::fs::read(path).expect("rom")).expect("a game");
        let mut hash: u64 = 0xCBF2_9CE4_8422_2325;
        let mut eat = |word: [u8; 4]| {
            hash = (hash ^ u32::from_le_bytes(word) as u64)
                .wrapping_mul(0x100_0000_01B3)
                .rotate_left(29);
        };
        let (mut took, mut sound) = (Duration::ZERO, Vec::new());
        for _ in 0..frames {
            let start = Instant::now();
            n64.run_frame([Some(Pad::default()), None, None, None]);
            took += start.elapsed();
            n64.paint(|row| row.iter().for_each(|&pixel| eat(pixel)));
            n64.drain_audio(&mut sound);
            sound.drain(..).for_each(|sample| eat(sample.to_le_bytes()));
        }
        let name = std::path::Path::new(path).file_name().unwrap().display();
        println!("{hash:016x} {:>6.0} fps {name}", frames as f64 / took.as_secs_f64());
    }
}
