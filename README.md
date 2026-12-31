# intact-n64

A Nintendo 64 emulator core in Rust. It has no window, no sound output and no file access: you give it
a ROM and the controllers, and it gives you pictures and sound. It is all safe Rust, and depends only on
[intact-gb](https://crates.io/crates/intact-gb), for Game Boy cartridges in the Transfer Pak, and
[intact-state](https://crates.io/crates/intact-state).

It is still at 0.1, so the API may change. Few games have been tried with it so far: see
[What hasn't been tried](#what-hasnt-been-tried).

## Getting started

```sh
cargo add intact-n64
```

It needs Rust 1.97 or later.

Then load a game, and run it a frame at a time:

```rust
use intact_n64::{N64, Pad};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let mut n64 = N64::new(std::fs::read("game.z64")?)?;
    if let Ok(save) = std::fs::read("game.sav") {
        n64.load_battery_save(&save)?;
    }

    let mut audio = Vec::new();
    for _ in 0..600 { // about 10 seconds
        let pad = Pad { buttons: Pad::START, stick: (0, 0) };
        n64.run_frame([Some(pad), None, None, None]);
        let (pixels, size) = n64.picture(); // the size can change from frame to frame
        show(&pixels, size);
        n64.drain_audio(&mut audio);
        play(&audio);
        audio.clear();
    }

    if let Some(save) = n64.battery_save() {
        std::fs::write("game.sav", save)?;
    }
    Ok(())
}

// These two are yours to write, with whatever window and sound library you use.
fn show(_rgba: &[[u8; 4]], (_width, _height): (usize, usize)) {}
fn play(_stereo: &[f32]) {} // left and right in turn, 48000 of each a second
```

The picture's pixels are not square: `N64::place` tells where on a 4:3 TV it goes. `cargo doc --open`
describes the rest of the API.

Build with optimization: a debug build is many times slower. To keep your own program a debug build
and optimize only its dependencies, put this in its `Cargo.toml`:

```toml
[profile.dev.package."*"]
opt-level = 3
debug-assertions = false
overflow-checks = false
```

For WebAssembly, set `opt-level = "z"` for `intact-n64`: with any other, rustc 1.99.1 had not finished
after four minutes.

## What it runs

- **ROMs:** dumps in any of the three byte orders (.z64, .v64 and .n64). No dump of the console's boot
  ROM is needed.
- **Consoles:** NTSC, PAL and Brazil's PAL-M, by the country in the game's code, with the Expansion Pak always in.
- **Graphics and sound programs:** the RSP runs the game's own, instruction by instruction, and the RDP
  draws in software, pixel by pixel. None of these programs needs to be known to the core.
- **Saves:** EEPROM, SRAM and flash. The core finds out which by what the game does; which games have
  the larger EEPROM is a list in it, and homebrew can say what it has in its header.
- **In the controllers:** the Controller Pak, the Rumble Pak, and the Transfer Pak with Game Boy
  cartridges that have no mapper, or an MBC1, MBC2, MBC3 or MBC5.
- **Also:** four controllers, Animal Forest's clock, save states, and codes for the GameShark and the
  Pro Action Replay (`cheat`).
- **Finer pictures:** the core can hand out what the game drew, for a GPU to draw it finer (`gpu`).
  The renderer is yours to write.

The core never asks the system for the time: for a game with a clock, tell it with
`N64::catch_up_clock` before each frame, in ms since the start of 1970 where the player is.

### What it doesn't have

- The 64DD, the mouse, the voice recognition unit and other special controllers, the console without
  its Expansion Pak, and the reset button (`N64::fresh` powers on anew).
- The caches' stale contents: they are there for their timing, but memory is always coherent.
- The CPU's reverse-endian mode, and faults on 64-bit instructions out of kernel mode.
- The RSP running two instructions at once, and its waits for results. It does one instruction a cycle.
- The registers of the memory chips, which read as 0, and the MI repeating what a cache writes back.
- The time EEPROM and flash take to write: they are done at once.

### What hasn't been tried

- Only eight commercial games have been run: Super Mario 64, The Legend of Zelda: Ocarina of Time and
  Majora's Mask, F-Zero X, Animal Forest, Super Smash Bros., Star Fox 64, and Pokémon Stadium 2 (the
  Japanese one, known elsewhere as Pokémon Stadium), all in their Japanese versions and each only for
  a short while. No game has been played for long, let alone to its end.
- PAL games have been run only as small programs made for tests.
- The Transfer Pak has been tried with a small program and with one game, Pokémon Stadium 2, and there
  with one cartridge, the Japanese Pokémon Yellow: it reads its Pokémon, and plays and saves the game.
- How long the RDP takes for a picture is a guess, and so are the times of some registers and DMAs. A
  game may slow down where the console wouldn't, or the other way round.
- What the video interface does to the picture's edges and dither follows its patents and has not been
  compared with a console's output.

If a game doesn't work, please open an issue with its name.

## The console's boot program

A console starts with a program in its own ROM, which leaves the registers and memory in a certain
state and then runs the cartridge's boot code. This crate has none of that program: it begins with
that state, and runs the boot code that is in the game's file.

The boot code for one lock-out chip, the CIC-6105 that Ocarina of Time has, goes on to run a small
program on the RSP that is put together with words of the console's one. As those words are not here,
the core knows that boot code by its checksum, and leaves the RSP's registers as the program does, as
far as Ocarina of Time looks at them. Majora's Mask has the same chip, and ran with these
values too, as far as it was tried. Other games with it have not been tried.

## Accuracy

| Test suite | Result |
|---|---|
| krom's (Peter Lemon's) CPU tests | All 1661 results pass. Two ROMs are left out, which time instructions to the last one |
| krom's RSP tests | All 614 results pass. Seven ROMs are left out: one gives no verdict, and six run instruction codes without a use |
| krom's RDP tests | 127 pictures, checked to stay as they are. When they were taken they were compared with the author's own: all alike but those that are of an older version of the ROM, or of another moment |
| nemu64-test | 4677 of 4742 pass. The rest are about what this core leaves out: the caches' stale contents, the reverse-endian mode, privileges, repeated writes from a cache, and the memory chips' registers |

The ROMs are not included. To run krom's tests yourself:

```sh
tools/fetch-test-data.sh
cargo test --release -- --include-ignored
```

## Sources

Written from manuals, hardware documentation and test ROMs, never from another emulator's source: above
all NEC's VR4300 user manual, the [N64brew Wiki](https://n64brew.dev/wiki/), and US patents 5742277 and
5699079 for the video interface's filters. The source files name what else some parts follow.

- What a few registers do, how the clock and the slot answer, and some values measured on a console come
  from the public domain [libdragon](https://github.com/DragonMinded/libdragon) SDK and its tests.
- The Transfer Pak follows joeldipops' notes for
  [TransferBoy](https://github.com/joeldipops/TransferBoy), from watching a real one.
- The cheat codes' format is described in EnHacklopedia's "Hacking Nintendo 64".

Thanks to them, to [krom](https://github.com/PeterLemon/N64), to lemmy-64, whose n64-systemtest and
nemu64-test measured so much of the console, and to everyone who studied it and wrote it down.

## License

Licensed under either of [Apache License, Version 2.0](LICENSE-APACHE) or [MIT license](LICENSE-MIT)
at your option.

Unless you explicitly state otherwise, any contribution intentionally submitted for inclusion in the
work by you, as defined in the Apache-2.0 license, shall be dual licensed as above, without any
additional terms or conditions.

This project is not affiliated with Nintendo. Nintendo 64, Game Boy and the names of games are
trademarks of their owners.
