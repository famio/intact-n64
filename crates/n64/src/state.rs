//! States of the whole console.

use intact_state::{Format, Header, StateError};

use crate::bus::Bus;
use crate::cpu::Cpu;
use crate::n64::BOOT;
use crate::rdp::owed::Owed;
use crate::gpu::Scene;
use crate::save::Save;
use crate::sp::HALTED;
use crate::{CLOCK, N64};

const FORMAT: Format = Format::new(*b"INTACT64", 3);

impl N64 {
    /// A state of the whole console, sealed against damage, for a file. The picture is left out,
    /// and drawn again from the memory it was in.
    pub fn save_state(&self, out: &mut Vec<u8>) {
        match self.settled() {
            Some(settled) => settled.save_state(out),
            None => FORMAT.save(out, self.header(), true, self.parts()),
        }
    }

    /// The same without the seal: for a state the host keeps in memory and gives back to
    /// [`N64::load_snapshot`] alone.
    pub fn save_snapshot(&self, out: &mut Vec<u8>) {
        FORMAT.save(out, self.header(), false, (self.parts(), self.bus.ram.owed.parts()));
    }

    fn header(&self) -> Header {
        Header { model: 0, game: self.identity }
    }

    fn parts(&self) -> ((&Cpu, &Bus), &Save) {
        ((&self.cpu, &self.bus), &self.bus.cart.save)
    }

    /// A console with the state of this one, but that has drawn all it put off, if it did.
    pub(crate) fn settled(&self) -> Option<Self> {
        self.bus.ram.owes().then(|| {
            let (mut state, mut other) = (Vec::new(), self.fresh());
            self.save_snapshot(&mut state);
            // Not as one is loaded, which goes by what is in the slots of the console it is for.
            let taken = self.taken(&state, false).expect("a console takes its own state");
            (other.cpu, other.bus) = taken;
            other
        })
    }

    /// Returns to a state of this game. What is in the controllers' slots stays,
    /// and what a Game Boy cartridge there saved.
    pub fn load_state(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, true)
    }

    /// Returns to a state [`N64::save_snapshot`] wrote.
    pub fn load_snapshot(&mut self, state: &[u8]) -> Result<(), StateError> {
        self.load(state, false)
    }

    fn load(&mut self, state: &[u8], sealed: bool) -> Result<(), StateError> {
        let (cpu, mut bus) = self.taken(state, sealed)?;
        bus.ram.owed.on = self.bus.ram.owed.on;
        bus.follow(&mut self.bus);
        (self.cpu, self.bus) = (cpu, bus);
        // It may be from before the game started.
        self.started = self.bus.vi.frames > BOOT;
        Ok(())
    }

    /// What a state has, with all drawn that was put off then.
    fn taken(&self, state: &[u8], sealed: bool) -> Result<(Cpu, Bus), StateError> {
        let state = FORMAT.open(state, sealed)?;
        if state.header().game != self.identity {
            return Err(StateError::OtherGame);
        }
        let (mut cpu, mut bus) = (Cpu::new(), Bus::new(self.bus.cart.fresh()));
        let mut save = bus.cart.save.empty();
        let mut owed = Owed::default();
        let console = ((&mut cpu, &mut bus), &mut save);
        if sealed {
            state.load(console)?;
        } else {
            state.load((console, owed.parts_mut()))?;
        }
        bus.cart.save = save;
        if !owed.loaded() || !cpu.loaded(bus.now) || !bus.sane() || !bus.dp.loaded(bus.now) {
            return Err(StateError::Corrupt);
        }
        bus.ram.owed = owed;
        bus.ram.settle();
        Ok((cpu, bus))
    }
}

impl Bus {
    /// Whether time can go on from here.
    fn sane(&self) -> bool {
        let soon = |next: u64| next.abs_diff(self.now) < CLOCK;
        self.now < 1 << 60
            && soon(self.vi.next)
            && self.ai.until <= self.now
            && soon(self.ai.until)
            && self.vi.sane()
            && self.ai.sane(self.now)
            && self.pi.sane()
            && self.si.sane()
            && self.sp.sane(self.now)
            && self.mi.sane()
            && self.rsp.sane(self.sp.status & HALTED != 0, self.now)
            && self.cart.save.sane()
    }

    /// Puts back what a state leaves out, from the console it is loaded into.
    fn follow(&mut self, old: &mut Self) {
        self.vi.show(&self.ram);
        self.cart.save.follow(&old.cart.save);
        for (slot, old) in self.si.slots.iter_mut().zip(&mut old.si.slots) {
            slot.follow(old);
        }
        self.si.pads = old.si.pads;
        self.dp.rdp.scene = old.dp.rdp.scene.is_some().then(|| Box::new(Scene::first()));
        std::mem::swap(&mut self.ai.out, &mut old.ai.out);
        self.ai.out.set_source(self.ai.rate());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tests::{STOP, busy, cartridge, draw, frame, running};
    use crate::{Accessory, StateError};

    fn state(n64: &N64) -> Vec<u8> {
        let mut out = Vec::new();
        n64.save_state(&mut out);
        out
    }

    #[test]
    fn goes_on_as_if_never_left() {
        let mut n64 = busy();
        n64.set_accessory(0, Accessory::ControllerPak);
        let run = |n64: &mut N64| (0..3).for_each(|_| frame(n64));
        run(&mut n64);
        let begun = state(&n64);
        run(&mut n64);
        let ended = state(&n64);
        assert!(begun != ended);
        let picture = n64.picture().0;
        n64.load_state(&begun).unwrap();
        assert!(state(&n64) == begun);
        assert!(n64.picture().0.iter().any(|pixel| pixel[..3] != [0; 3]));
        run(&mut n64);
        assert!(state(&n64) == ended);
        // In another console, which had not begun.
        let mut other = n64.fresh();
        other.set_accessory(0, Accessory::ControllerPak);
        let mut unsealed = Vec::new();
        n64.load_state(&begun).unwrap();
        n64.save_snapshot(&mut unsealed);
        other.load_snapshot(&unsealed).unwrap();
        run(&mut other);
        assert!(state(&other) == ended);
        assert!(other.picture().0 == picture);
        assert!(picture.iter().any(|pixel| pixel[..3] != [0; 3]));
    }

    /// Putting off shows in neither: the paks are where they were, and what was drawn is there.
    #[test]
    fn a_state_is_the_same_with_drawing_put_off() {
        // The upper half of the picture in red.
        let list = [
            0xFF10_013F_0010_0000,
            0x2D00_0000_0050_03C0,
            0xEF30_0000_0000_0000,
            0xF700_0000_F801_F801,
            0xF64F_C1DC_0000_0000,
        ];
        for accessory in [Accessory::RumblePak, Accessory::TransferPak] {
            let mut n64 = busy();
            n64.set_accessory(0, accessory);
            // Until all it draws itself is done.
            (0..12).for_each(|_| frame(&mut n64));
            // The game has asked, so the pak is not new to it.
            n64.bus.si.slots[0].status();
            n64.put_off_drawing(true);
            draw(&mut n64, &list);
            frame(&mut n64);
            assert!(n64.bus.ram.owes());
            let (owed, picture) = (state(&n64), n64.picture());
            assert!(picture.0.iter().any(|&[red, green, ..]| red > 200 && green < 20));
            assert!(n64.bus.ram.owes());
            n64.settle();
            assert!(owed == state(&n64));
            assert!(picture == n64.picture());
        }
    }

    #[test]
    fn a_black_screen_keeps_its_size() {
        let mut n64 = busy();
        (0..2).for_each(|_| frame(&mut n64));
        n64.bus.write_word(0x0440_0000, 0);
        let dark = state(&n64);
        let size = n64.picture().1;
        // It was another by the time it goes back.
        n64.bus.vi.size = (16, 16);
        n64.load_state(&dark).unwrap();
        frame(&mut n64);
        assert_eq!((n64.picture().1, n64.picture().0.len()), (size, size.0 * size.1));
        assert_ne!(size, (16, 16));
    }

    /// A state doesn't have what was decoded, which must not show in the timing.
    #[test]
    fn a_console_goes_on_from_a_state_as_it_would_have() {
        // Without the seal, which takes long.
        let state = |n64: &N64| {
            let mut out = Vec::new();
            n64.save_snapshot(&mut out);
            out
        };
        // Two lines of code that push each other out of the cache, at 0x1000 and 0x5000.
        let turn = |to: u32| [0x2508_0001_u32, 0x0800_0000 | to >> 2, 0x2529_0001];
        let mut n64 = N64::new(cartridge(&STOP)).unwrap();
        for (at, to) in [(0x1000, 0x5000), (0x5000, 0x1000)] {
            for (n, word) in turn(to).iter().enumerate() {
                n64.bus.ram.write(at + n * 4, word.to_be_bytes());
            }
        }
        n64.cpu.jump(0xFFFF_FFFF_8000_1000);
        let mut other = N64::new(cartridge(&STOP)).unwrap();
        for slice in 0..120 {
            other.load_snapshot(&state(&n64)).unwrap();
            let until = n64.bus.now + 1 + slice % 60;
            n64.cpu.run(&mut n64.bus, until);
            other.cpu.run(&mut other.bus, until);
            assert!(state(&n64) == state(&other), "slice {slice}");
        }
    }

    /// Its second texel is the first one twice from YUV, which goes far past a color's range.
    #[test]
    fn takes_colors_as_far_out_as_they_go() {
        let mut n64 = running(&STOP);
        (0..3).for_each(|_| frame(&mut n64));
        (0..512).for_each(|n| n64.bus.ram.write(0x3000 + n * 4, [0xFF, 0, 0xFF, 0]));
        let convert = [45, 36, 27, 18].iter().fold(0x2C << 56, |word, at| word | 0xFF << at);
        // Nothing times nothing, and the second texel; then what that came to.
        let nothing = 8 << 52 | 8 << 28 | 16 << 47 | 7 << 44 | 7 << 12 | 7 << 41;
        let second = 8 << 37 | 8 << 24 | 16 << 32 | 7 << 21 | 7 << 3 | 7 << 18;
        let combine = 0x3C << 56 | nothing | 2 << 15 | 6 << 9 | second | 6;
        #[rustfmt::skip]
        let list = [
            0xFF18_000F_0010_0000, 0x2D00_0000_0004_0040, // 16 pixels a line, and no more
            0xFD10_0000_0000_3000, 0xF530_0800_0700_0000, 0xF300_0000_0700_7000, // the texture
            0xF530_0800_0000_0000, convert, combine,
            0x2F << 56 | 1 << 52 | 1 << 41, // two cycles, the second texel from the first
            0xE404_0010_0000_0000, 0x0400_0400, // a rectangle of it
            0x29 << 56,
        ];
        draw(&mut n64, &list);
        frame(&mut n64);
        let mut whole = Vec::new();
        n64.save_snapshot(&mut whole);
        n64.load_snapshot(&whole).unwrap();
        // Also where a state has to be drawn on the side first.
        n64.put_off_drawing(true);
        draw(&mut n64, &[0x2F << 56 | 3 << 52, 0xF600_C010_0000_4008, 0x29 << 56]);
        frame(&mut n64);
        assert!(n64.bus.ram.owes());
        state(&n64);
    }

    #[test]
    fn a_save_a_state_brings_back_is_told_of() {
        let mut n64 = busy();
        let write = |n64: &mut N64, value: u8| {
            n64.bus.cart.save.answer(&[5, 0, value, 0, 0, 0, 0, 0, 0, 0]).unwrap();
        };
        let begun = state(&n64);
        write(&mut n64, 1);
        let written = n64.save_generation();
        n64.load_state(&begun).unwrap();
        assert_eq!(n64.battery_save(), None);
        let back = n64.save_generation();
        assert_ne!(back, written);
        n64.load_state(&begun).unwrap();
        assert_eq!(n64.save_generation(), back);
        write(&mut n64, 2);
        assert!(![written, back].contains(&n64.save_generation()));
        // What is in a slot is no part of it.
        n64.set_accessory(1, Accessory::RumblePak);
        n64.load_state(&begun).unwrap();
        assert_eq!(n64.accessory(1), Accessory::RumblePak);
    }

    #[test]
    fn turns_away_what_is_not_its_own() {
        let mut n64 = busy();
        frame(&mut n64);
        let mut good = state(&n64);
        let mut other = N64::new(cartridge(&[1])).unwrap();
        assert_eq!(other.load_state(&good), Err(StateError::OtherGame));
        assert_eq!(n64.load_state(b"INTACTDS"), Err(StateError::NotAState));
        assert!(n64.load_state(&good[..good.len() / 2]).is_err());
        let middle = good.len() / 2;
        good[middle] ^= 1;
        assert_eq!(n64.load_state(&good), Err(StateError::Corrupt));
        // Where time could not go on.
        let odd: [fn(&mut N64); 7] = [
            |n64| n64.bus.cart.save.clock = Some(crate::clock::tests::odd()),
            |n64| n64.bus.vi.next += 1 << 40,
            |n64| n64.bus.sp.status |= HALTED,
            |n64| n64.bus.ai.next = crate::bus::NEVER,
            |n64| n64.bus.ai.played |= 1,
            |n64| n64.bus.pi.domains[0][2] = 0x3F,
            |n64| n64.cpu.timer_at += 1 << 40,
        ];
        for change in odd {
            let mut n64 = busy();
            change(&mut n64);
            let mut odd = Vec::new();
            n64.save_snapshot(&mut odd);
            assert_eq!(n64.load_snapshot(&odd), Err(StateError::Corrupt));
        }
    }
}
