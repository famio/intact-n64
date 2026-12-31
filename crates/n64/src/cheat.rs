//! Cheat codes for the GameShark and the Pro Action Replay, which share one format, as
//! EnHacklopedia's "Hacking Nintendo 64" describes it. The device's codes run in the console's
//! interrupt handler; here they run once a field, when the beam leaves the picture, from a
//! second after the start on.
//!
//! A line is a code: eight digits that say what to do and where in RDRAM, and four of a value.
//! Lines one below the other are one cheat, and a blank line ends it:
//!
//! ```text
//! D0123456 0020
//! 80123458 0063
//!
//! 5000000A 0000
//! 81123460 FFFF
//! ```
//!
//! | Code | |
//! |---|---|
//! | 80, A0 | Writes a byte each field |
//! | 81, A1 | Writes two bytes each field |
//! | 50 | `5000nnss vvvv` does the write below it `nn` times, each `ss` bytes further and `vvvv` more |
//! | D0, D1 | Does the write below it only while the byte, or the two, are as given |
//! | D2, D3 | The same while they are not |
//! | F0, F1 | Writes a byte, or two, before the game's first instruction |
//! | EE | Tells the game that there is no Expansion Pak |
//! | 20, CC, DE, FF | Are for the device itself, and do nothing |
//!
//! Those that go by the device's own button are not read, as there is no such button.

use crate::rdram::{Rdram, SIZE};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Line {
    /// A value of one byte or two, written each field.
    Write { at: usize, value: u16, wide: bool },
    /// The next write, `times` times: each `by` bytes further and with `more` added.
    Repeat { times: usize, by: usize, more: u16 },
    /// Runs what is next only while the memory has the value, or has not.
    If { at: usize, value: u16, wide: bool, equal: bool },
    /// Written once, before the game's first instruction.
    Boot { at: usize, value: u16, wide: bool },
    /// Tells the game that there are only 4 MB.
    Small,
    /// For the device itself: where the game starts, where the codes are kept, which hook.
    Device,
}

fn parse(line: &str) -> Option<Line> {
    let digits: String = line.chars().filter(|c| !matches!(c, ' ' | ':' | '\t' | '\r')).collect();
    if digits.len() != 12 || !digits.bytes().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    let code = u32::from_str_radix(&digits[..8], 16).ok()?;
    let value = u16::from_str_radix(&digits[8..], 16).ok()?;
    let (at, wide) = (code as usize & 0xFF_FFFF, code >> 24 & 1 != 0);
    Some(match code >> 24 {
        // Through the cache or past it, which is the same here.
        0x80 | 0x81 | 0xA0 | 0xA1 => Line::Write { at, value, wide },
        0x50 if at >> 16 == 0 => {
            Line::Repeat { times: at >> 8, by: at & 0xFF, more: value }
        }
        0xD0..=0xD3 => Line::If { at, value, wide, equal: code >> 25 & 1 == 0 },
        0xF0 | 0xF1 => Line::Boot { at, value, wide },
        0xEE => Line::Small,
        0x20 | 0xCC | 0xDE | 0xFF => Line::Device,
        _ => return None,
    })
}

/// How the lines of a cheat read.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
#[non_exhaustive]
pub struct Reading {
    /// How many lines read.
    pub good: usize,
    /// How many of those are in cheats that read whole, which are all that
    /// [`N64::set_cheats`](crate::N64::set_cheats) turns on.
    pub on: usize,
    /// Whether those have anything to write before the game's first instruction, which they do
    /// when it next starts.
    pub boots: bool,
    /// The lines, counted from 0 among all of them blank ones included, that do not read.
    pub bad: Vec<usize>,
}

/// Tells how `text` reads. A repeat with no write right below it is a bad line too.
pub fn read(text: &str) -> Reading {
    let cheats = Cheats::new(text);
    let (good, bad) = check(text);
    Reading { good, on: cheats.lines(), boots: cheats.boots(), bad }
}

/// How many lines read, and which do not.
fn check(text: &str) -> (usize, Vec<usize>) {
    let (mut good, mut bad) = (0, Vec::new());
    let mut repeat = None;
    for (n, text) in text.split('\n').chain([""]).enumerate() {
        let line = parse(text);
        if let Some(at) = repeat.take().filter(|_| !matches!(line, Some(Line::Write { .. }))) {
            good -= 1;
            bad.push(at);
        }
        match line {
            Some(line) => {
                good += 1;
                repeat = matches!(line, Line::Repeat { .. }).then_some(n);
            }
            None if text.trim().is_empty() => {}
            None => bad.push(n),
        }
    }
    (good, bad)
}

/// The cheats that are on.
#[derive(Clone, Debug, Default)]
pub(crate) struct Cheats {
    /// Each cheat's lines.
    cheats: Vec<Vec<Line>>,
}

impl Cheats {
    /// Cheats apart by blank lines. One with a line that does not read is left out whole: what a
    /// condition lost guarded would run always.
    pub fn new(text: &str) -> Self {
        let lines: Vec<&str> = text.lines().collect();
        let cheats = lines
            .split(|line| line.trim().is_empty())
            .filter(|cheat| !cheat.is_empty() && check(&cheat.join("\n")).1.is_empty())
            .map(|cheat| cheat.iter().filter_map(|line| parse(line)).collect())
            .collect();
        Self { cheats }
    }

    /// How many lines there are in the cheats that read.
    pub fn lines(&self) -> usize {
        self.cheats.iter().map(Vec::len).sum()
    }

    /// Whether any has something to write before the game starts.
    pub fn boots(&self) -> bool {
        let boots = |line: &Line| matches!(line, Line::Boot { .. } | Line::Small);
        self.cheats.iter().flatten().any(boots)
    }

    /// Writes what is there before the game's first instruction.
    pub(crate) fn boot(&self, ram: &mut Rdram) {
        for line in self.cheats.iter().flatten() {
            match *line {
                Line::Boot { at, value, wide } => write(ram, at, value, wide),
                // Where the boot code leaves the memory's size, and where the 6105's does.
                Line::Small => {
                    for at in [0x318, 0x3F0] {
                        ram.write(at, (SIZE as u32 / 2).to_be_bytes());
                    }
                }
                _ => {}
            }
        }
    }

    /// Runs them all once.
    pub(crate) fn run(&self, ram: &mut Rdram) {
        self.cheats.iter().for_each(|cheat| run(cheat, ram));
    }
}

fn run(lines: &[Line], ram: &mut Rdram) {
    // Whether a condition before was not met. It holds up to the first line that is none, so
    // that of several in a row all have to be: what those who write codes mean by it, though
    // the device would go on after the second.
    let mut skips = false;
    let mut repeat = (1, 0, 0);
    for line in lines {
        match *line {
            Line::If { at, value, wide, equal } => {
                let met = at < SIZE && {
                    let there = if wide {
                        u16::from_be_bytes(ram.read(at))
                    } else {
                        ram.read::<1>(at)[0] as u16
                    };
                    let wanted = if wide { value } else { value & 0xFF };
                    (there == wanted) == equal
                };
                skips |= !met;
            }
            // It and its write are one.
            Line::Repeat { times, by, more } => repeat = (times, by, more),
            Line::Write { at, value, wide } => {
                let (times, by, more) = std::mem::replace(&mut repeat, (1, 0, 0));
                if !std::mem::take(&mut skips) {
                    for n in 0..times {
                        let value = value.wrapping_add(more.wrapping_mul(n as u16));
                        write(ram, at + n * by, value, wide);
                    }
                }
            }
            Line::Boot { .. } | Line::Small | Line::Device => skips = false,
        }
    }
}

/// Past the memory's end there is nothing.
fn write(ram: &mut Rdram, at: usize, value: u16, wide: bool) {
    match at {
        SIZE.. => {}
        _ if wide => ram.write(at, value.to_be_bytes()),
        _ => ram.write(at, [value as u8]),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{cartridge, frame};
    use crate::{N64, Pad};

    /// Eight bytes of a console's memory from 0x2000 on, `before` there at first, after a field
    /// with `code` on.
    fn after(code: &str, before: [u8; 8]) -> [u8; 8] {
        let mut n64 = N64::new(cartridge(&crate::tests::STOP)).unwrap();
        n64.bus.ram.write(0x2000, before);
        n64.set_cheats(code);
        n64.bus.vi.frames = crate::n64::BOOT;
        frame(&mut n64);
        n64.bus.ram.read(0x2000)
    }

    #[test]
    fn writes_bytes_and_halves() {
        let code = "80002001 FF12\n81002002 3456\nA0002004:0078\na10020069abc";
        assert_eq!(after(code, [1; 8]), [1, 0x12, 0x34, 0x56, 0x78, 1, 0x9A, 0xBC]);
        // Past the memory's end, where it would come back at the start.
        assert_eq!(after("80802000 0005", [1; 8]), [1; 8]);
    }

    #[test]
    fn repeats_a_write() {
        assert_eq!(after("50000402 0001\n80002000 0005", [0; 8]), [5, 0, 6, 0, 7, 0, 8, 0]);
        assert_eq!(after("50000302 FFFF\n81002000 0101", [9; 8]), [1, 1, 1, 0, 0, 255, 9, 9]);
    }

    #[test]
    fn conditions_hold_for_what_is_next() {
        let there = [1, 2, 0, 0, 0, 0, 0, 0];
        let write = "80002004 0001\n80002005 0001";
        for (condition, met) in [
            ("D0002000 0001", 1),
            ("D0002000 0002", 0),
            ("D1002000 0102", 1),
            ("D1002000 0101", 0),
            ("D2002000 0001", 0),
            ("D2002000 0002", 1),
            ("D3002000 0102", 0),
            ("D3002000 0101", 1),
            // Both.
            ("D0002000 0001\nD0002001 0002", 1),
            ("D0002000 0001\nD0002001 0003", 0),
            ("D0002000 0003\nD0002001 0002", 0),
            ("D0802000 0001", 0),
        ] {
            let left = after(&format!("{condition}\n{write}"), there);
            assert_eq!(left[4..6], [met, 1], "{condition}");
        }
        // A repeat and its write go together.
        let code = "D0002000 0002\n50000201 0000\n80002004 0001\n80002006 0001";
        assert_eq!(after(code, there)[4..], [0, 0, 1, 0]);
    }

    #[test]
    fn writes_once_before_the_game_starts() {
        // The boot code goes to the game at 0x3000, which adds one to a byte for good: LUI r8,
        // 0x8000; ORI r8, 0x3000; JR r8.
        let mut rom = cartridge(&[0x3C08_8000, 0x3508_3000, 0x0100_0008, 0]);
        rom[8..12].copy_from_slice(&0x8000_3000_u32.to_be_bytes());
        let started = |code: &str| {
            let mut n64 = N64::new(rom.clone()).unwrap();
            // LUI r9, 0x8000; LBU r10, 0x2000(r9); ADDIU r10, 1; SB r10, 0x2000(r9); B itself.
            let game = [0x3C09_8000, 0x912A_2000, 0x254A_0001, 0xA12A_2000, 0x1000_FFFF, 0];
            for (n, word) in game.into_iter().enumerate() {
                n64.bus.ram.write(0x3000 + n * 4, u32::to_be_bytes(word));
            }
            n64.set_cheats(code);
            (0..3).for_each(|_| frame(&mut n64));
            n64
        };
        let byte = |n64: &N64| n64.bus.ram.peek::<1>(0x2000)[0];
        assert_eq!(byte(&started("")), 1);
        let n64 = started("F0002000 0007\nEE000000 0000\nDE003000 0000");
        assert_eq!(byte(&n64), 8);
        assert_eq!(n64.bus.ram.peek(0x318), 0x40_0000_u32.to_be_bytes());
        // Those of each field come later.
        let n64 = started("80002000 0007");
        assert_eq!(byte(&n64), 1);
        let mut n64 = started("F0002000 0007");
        // Not again once it runs.
        n64.set_cheats("F1002000 0707");
        n64.run_frame([Some(Pad::default()), None, None, None]);
        assert_eq!(byte(&n64), 8);
    }

    #[test]
    fn a_reading_marks_what_is_not_a_code() {
        let code = "80123456 0064\n\nnonsense\n88000000 0001\n50000202 0000\n\n50000202 0000\n\
                    D0000000 0000\n80123456 00??\n50000202 0000\n81000000 0000\n50010000 0000\n\
                    50000202 0000";
        let reading = read(code);
        assert_eq!((reading.good, reading.bad), (4, vec![2, 3, 4, 6, 8, 11, 12]));
        assert_eq!(read(""), Reading::default());
    }

    #[test]
    fn a_cheat_with_a_line_that_does_not_read_is_left_out() {
        let cheats = Cheats::new("80002000 0001\nnonsense\n\n80002001 0002\n\n\n50000202 0000");
        assert_eq!(cheats.lines(), 1);
        assert_eq!(after("80002000 0001\nD0\n\n80002001 0002", [0; 8])[..2], [0, 2]);
    }
}
