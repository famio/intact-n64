//! The audio interface: plays 16-bit stereo out of RDRAM, from one buffer while the next one
//! waits.

use intact_state::snapshot;

use crate::bus::NEVER;
use crate::cart::Television;
use crate::mi::{Interrupt, Mi};
use crate::rdram::Rdram;
use crate::resample::Resampler;
use crate::vi::clock;
use crate::{CLOCK, SAMPLE_RATE};

/// The least the clock is divided by.
const LEAST: u32 = 132;

#[derive(Clone, Copy, Default)]
struct Buffer {
    from: u32,
    length: u32,
}
snapshot!(Buffer {
    from: u32,
    length: u32,
});

pub struct Ai {
    /// When the buffer being played is over.
    pub next: u64,
    /// The video clock, which the sound's is divided from.
    clock: u64,
    address: u32,
    on: bool,
    /// The clock's divider, less one.
    divider: u32,
    playing: Option<Buffer>,
    waiting: Option<Buffer>,
    /// How many bytes of the one being played are out.
    pub played: u32,
    /// Up to when there is sound, and what is left of the last sample's time, in parts of a cycle.
    pub until: u64,
    rest: u64,
    /// The last buffer ended where the address carries into bit 13. That comes too late, and moves
    /// the next one instead.
    carry: bool,
    pub out: Resampler,
}
snapshot!(Ai {
    next: u64,
    address: u32,
    on: bool,
    divider: u32,
    playing: Option<Buffer>,
    waiting: Option<Buffer>,
    played: u32,
    until: u64,
    rest: u64,
    carry: bool,
} skip { clock, out });

impl Ai {
    pub fn new(television: Television) -> Self {
        let mut ai = Self {
            next: NEVER,
            clock: clock(television),
            address: 0,
            on: false,
            divider: 0,
            playing: None,
            waiting: None,
            played: 0,
            until: 0,
            rest: 0,
            carry: false,
            out: Resampler::new(SAMPLE_RATE),
        };
        ai.out.set_source(ai.rate());
        ai
    }

    /// Ticks of the video clock in a sample.
    fn ticks(&self) -> u64 {
        self.divider.max(LEAST) as u64 + 1
    }

    /// Samples a second.
    pub fn rate(&self) -> f64 {
        self.clock as f64 / self.ticks() as f64
    }

    /// CPU cycles `length` bytes take, at four a sample.
    fn time(&self, length: u32) -> u64 {
        (length as u64 / 4) * self.ticks() * CLOCK / self.clock
    }

    pub fn read(&self, at: u32, now: u64) -> u32 {
        match at >> 2 & 7 {
            3 => {
                let busy = self.playing.is_some() as u32;
                let full = self.waiting.is_some() as u32;
                // Full is there twice; two bits are always set.
                full << 31 | busy << 30 | (self.on as u32) << 25 | 1 << 24 | 1 << 20 | full
            }
            // Every other register reads as the length left.
            _ => match self.playing {
                Some(Buffer { length, .. }) => {
                    let left = self.next.saturating_sub(now) * self.clock
                        / (self.ticks() * CLOCK)
                        * 4;
                    left.min(length as u64) as u32 & !7
                }
                None => 0,
            },
        }
    }

    pub fn write(&mut self, at: u32, value: u32, now: u64, ram: &mut Rdram, mi: &mut Mi) {
        self.run(now, ram);
        match at >> 2 & 7 {
            0 => self.address = value & 0xFF_FFF8,
            1 => {
                let buffer = Buffer { from: self.address, length: value & 0x3_FFF8 };
                if buffer.length == 0 || self.waiting.is_some() {
                    return;
                }
                if self.playing.is_some() {
                    self.waiting = Some(buffer);
                } else {
                    self.play(buffer, now);
                    mi.raise(Interrupt::Ai);
                }
            }
            2 => self.on = value & 1 != 0,
            3 => mi.drop(Interrupt::Ai),
            4 => {
                self.divider = value & 0x3FFF;
                self.out.set_source(self.rate());
                if let Some(buffer) = self.playing {
                    self.next = now + self.time(buffer.length - self.played).max(1);
                }
            }
            _ => {}
        }
    }

    fn play(&mut self, mut buffer: Buffer, from: u64) {
        if self.carry {
            buffer.from = (buffer.from + 0x2000) & 0xFF_FFF8;
        }
        self.carry = (buffer.from + buffer.length) & 0x1FFF == 0;
        self.playing = Some(buffer);
        (self.played, self.rest) = (0, 0);
        self.next = from + self.time(buffer.length).max(1);
    }

    /// Plays up to `now`, or to the end of the buffer in hand.
    pub fn run(&mut self, now: u64, ram: &mut Rdram) {
        let now = now.min(self.next);
        self.rest += now.saturating_sub(self.until) * self.clock;
        self.until = self.until.max(now);
        let one = self.ticks() * CLOCK;
        while self.rest >= one {
            self.rest -= one;
            self.sample(ram);
        }
    }

    /// The next sample; silence without a buffer.
    fn sample(&mut self, ram: &mut Rdram) {
        let mut sample = [0; 2];
        if let Some(Buffer { from, length }) = self.playing {
            if self.played >= length {
                // After a change of the rate it may be through before its time.
                return;
            }
            if self.on {
                let [a, b, c, d] = ram.read((from + self.played) as usize);
                sample = [i16::from_be_bytes([a, b]), i16::from_be_bytes([c, d])];
            }
            self.played += 4;
        }
        self.out.push(sample);
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self, now: u64) -> bool {
        let fits =
            |buffer: &Buffer| buffer.from & !0xFF_FFF8 == 0 && buffer.length & !0x3_FFF8 == 0;
        self.playing.iter().chain(&self.waiting).all(fits)
            && self.playing.is_none_or(|buffer| self.played <= buffer.length)
            && self.played & 3 == 0
            && self.playing.is_some() == (self.next != NEVER)
            // The longest buffer takes half a minute.
            && (self.next == NEVER || self.next < now + 60 * CLOCK)
            && self.divider <= 0x3FFF
            && self.rest <= 0x4000 * CLOCK
    }

    /// Ends the buffer in hand; whether another starts, which is when the interrupt comes.
    pub fn buffer_over(&mut self, ram: &mut Rdram) -> bool {
        let ended = std::mem::replace(&mut self.next, NEVER);
        self.run(ended, ram);
        // Its time is in whole cycles, so the last sample may still be missing.
        while self.playing.is_some_and(|buffer| self.played < buffer.length) {
            self.sample(ram);
        }
        self.playing = None;
        let Some(buffer) = self.waiting.take() else {
            return false;
        };
        self.play(buffer, ended);
        true
    }
}
