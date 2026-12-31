//! Times a ROM without a window, for some frames after one to warm up. With MASH set in the
//! environment the buttons are pressed that get most games going.
//!
//! cargo run --release -p intact-n64 --example bench -- <rom.z64> [frames]

use std::time::Instant;

use intact_n64::{N64, Pad};

fn pad(frame: u32) -> Pad {
    let buttons = match frame % 60 {
        0..6 => Pad::START,
        30..36 => Pad::A,
        _ => 0,
    };
    Pad { buttons, stick: (0, 0) }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let [_, rom, rest @ ..] = &args[..] else {
        eprintln!("usage: bench <rom.z64> [frames]");
        std::process::exit(2);
    };
    let frames: u32 = rest.first().map_or(1800, |frames| frames.parse().expect("frames"));
    let mash = std::env::var_os("MASH").is_some();
    let mut n64 = N64::new(std::fs::read(rom).expect("rom")).expect("a game");
    let mut sound = Vec::new();
    let mut frame = |number| {
        let start = Instant::now();
        n64.run_frame([Some(if mash { pad(number) } else { Pad::default() }), None, None, None]);
        let took = start.elapsed().as_secs_f64() * 1e3;
        sound.clear();
        n64.drain_audio(&mut sound);
        took
    };
    frame(0);
    let mut times: Vec<f64> = (1..=frames).map(&mut frame).collect();
    times.sort_by(f64::total_cmp);
    let at = |part: usize| times[(times.len() * part / 100).min(times.len() - 1)];
    let mean = times.iter().sum::<f64>() / times.len() as f64;
    println!("{mean:.2} ms a frame; half took {:.2}, 99 of 100 {:.2} at most", at(50), at(99));
}
