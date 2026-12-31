//! The video interface: reads the picture out of RDRAM, and tells the time by the TV's beam.

use intact_state::snapshot;

use crate::CLOCK;
use crate::cart::Television;
use crate::filter::{Filters, GAMMA, Lines, Smoother, between, double, gamma, widen};
use crate::mi::{Interrupt, Mi};
use crate::rdram::Rdram;

/// The video clock, in Hz.
pub fn clock(television: Television) -> u64 {
    match television {
        Television::Pal => 49_656_530,
        Television::Ntsc => 48_681_818,
        Television::Mpal => 48_628_316,
    }
}

/// The registers.
const CONTROL: usize = 0;
const ORIGIN: usize = 1;
const WIDTH: usize = 2;
const INTERRUPT: usize = 3;
const CURRENT: usize = 4;
const V_TOTAL: usize = 6;
const H_TOTAL: usize = 7;
const H_VIDEO: usize = 9;
const V_VIDEO: usize = 10;
const X_SCALE: usize = 12;
const Y_SCALE: usize = 13;

/// Which bits each register has.
const MASKS: [u32; 16] = [
    0x1_FFFF, 0xFF_FFFF, 0xFFF, 0x3FF, 0x3FF, 0x3FFF_FFFF, 0x3FF, 0x1F_0FFF, 0x0FFF_0FFF,
    0x03FF_03FF, 0x03FF_03FF, 0x03FF_03FF, 0x0FFF_0FFF, 0x0FFF_0FFF, 0x7F, 0xF,
];

/// Both fields' lines follow each other in the picture memory, and each field has every other
/// one.
const INTERLACED: u32 = 1 << 6;

/// What of a picture in RDRAM is shown.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Scan {
    /// Where in RDRAM its first pixel is.
    pub origin: usize,
    /// Bytes from one line to the next.
    pub stride: usize,
    /// Bytes a pixel, 2 or 4.
    pub bytes: usize,
    /// How far from there it begins, in the picture's pixels: right and down.
    pub from: [f32; 2],
    /// How many pixels across and down.
    pub size: [f32; 2],
    /// Each field has every other line.
    pub interlaced: bool,
    /// The TV gets the square root of each color, brighter than it is in memory.
    pub gamma: bool,
    /// It is what the RDP drew, and nothing else has gone over it.
    pub drawn: bool,
}

pub struct Vi {
    /// When the beam is through with the half line in hand.
    pub next: u64,
    /// What `next` leaves out: parts of a cycle, in units of one over twice the clock.
    rest: u64,
    clock: u64,
    /// Where on the beam's way a TV's 640 by 480 begins.
    corner: (usize, usize),
    registers: [u32; 16],
    /// Half lines from the field's start.
    line: u32,
    /// The odd field of an interlaced picture.
    odd: bool,
    /// Where the last field drawn began, for how many it has been the same, and which of the two
    /// kinds of field is a line further down: software sets the origin anew for each.
    origin: usize,
    same: u32,
    lower: bool,
    pub frames: u64,
    /// Pixels across and down that the picture last shown has.
    pub size: (usize, usize),
    pub scan: Option<Scan>,
    /// How the memory becomes that picture; without it, it is black.
    shown: Option<Shown>,
}
snapshot!(Vi {
    next: u64,
    rest: u64,
    registers: [u32; 16],
    line: u32,
    odd: bool,
    origin: usize,
    same: u32,
    lower: bool,
    frames: u64,
    size: (usize, usize),
} skip { clock, corner, scan, shown });

/// How the beam goes over the picture in RDRAM. Pixels and lines are in parts of 1024.
#[derive(Clone, Copy)]
struct Shown {
    control: u32,
    origin: usize,
    /// Bytes from one line to the next.
    stride: usize,
    left: usize,
    across: usize,
    top: usize,
    down: usize,
    interlaced: bool,
    /// The fields have the picture's lines by turns.
    woven: bool,
}

impl Vi {
    pub fn new(television: Television) -> Self {
        let mut registers = [0; 16];
        (registers[V_TOTAL], registers[H_TOTAL]) =
            if television == Television::Pal { (625, 3177) } else { (525, 3093) };
        registers[INTERRUPT] = 0x3FF;
        let mut vi = Self {
            next: 0,
            rest: 0,
            clock: clock(television),
            corner: if television == Television::Pal { (128, 92) } else { (108, 34) },
            registers,
            line: 0,
            odd: false,
            origin: 0,
            same: 0,
            // As libdragon does it, until a picture shows otherwise.
            lower: true,
            frames: 0,
            size: (320, 240),
            scan: None,
            shown: None,
        };
        vi.next_half_line();
        vi
    }

    /// A line takes `H_TOTAL` + 1 quarters of a pixel, one each tick of the clock.
    fn next_half_line(&mut self) {
        let ticks = (self.registers[H_TOTAL] as u64 & 0xFFF) + 1;
        // A game that is still setting it up must not stop the time.
        let time = ticks.max(256) * CLOCK + self.rest;
        self.next += time / (2 * self.clock);
        self.rest = time % (2 * self.clock);
    }

    /// Ticks of the video clock in a field, and that clock's rate.
    pub fn timing(&self) -> (u32, u32) {
        let ticks = (self.registers[H_TOTAL] & 0xFFF) + 1;
        let lines = self.registers[V_TOTAL] + 1;
        // A game that is still setting it up has neither.
        let usual = ticks > 2800 && lines > 480;
        let (ticks, lines) = if usual { (ticks, lines) } else { (3094, 526) };
        (ticks * lines / 2, self.clock as u32)
    }

    /// Where on the TV the picture is, of 640 across and 480 down: left, top, width and height.
    /// It may reach past the TV's edges.
    pub fn place(&self) -> [i32; 4] {
        let within = |register: u32, corner: usize| {
            let at = |bits: u32| (bits & 0x3FF) as i32;
            let start = at(register >> 16);
            (start - corner as i32, (at(register) - start).max(0))
        };
        let (left, width) = within(self.registers[H_VIDEO], self.corner.0);
        let (top, height) = within(self.registers[V_VIDEO], self.corner.1);
        [left, top, width, height]
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.rest < 2 * self.clock
            && self.registers.iter().zip(MASKS).all(|(value, mask)| value & !mask == 0)
            && self.line <= 0x400
            && self.frames < 1 << 60
            && self.size.0.max(self.size.1) <= 1024
    }

    /// Goes on by half a line; whether it is the one that interrupts.
    pub fn half_line(&mut self) -> bool {
        self.next_half_line();
        self.line += 1;
        // The register has the field's half lines less one.
        if self.line > self.registers[V_TOTAL].max(16) {
            self.line = 0;
            self.odd = !self.odd && self.registers[CONTROL] & INTERLACED != 0;
            self.frames += 1;
        }
        // Compared once a line; the lowest bit is the field's.
        self.line & 1 == 0 && self.line == self.registers[INTERRUPT] & !1
    }

    /// Whether the field has just ended.
    pub fn frame_over(&self) -> bool {
        self.line == 0
    }

    pub fn read(&self, address: u32, _now: u64) -> u32 {
        match address as usize >> 2 & 15 {
            CURRENT => self.line & !1 | self.odd as u32,
            n => self.registers[n],
        }
    }

    pub fn write(&mut self, address: u32, value: u32, _now: u64, mi: &mut Mi) {
        match address as usize >> 2 & 15 {
            CURRENT => mi.drop(Interrupt::Vi),
            n => self.registers[n] = value & MASKS[n],
        }
    }

    /// The picture as it was when a state was taken, as far as the memory still has it.
    pub fn show(&mut self, ram: &Rdram) {
        let (size, fields) = (self.size, (self.origin, self.same, self.lower));
        self.end_field(ram);
        if self.size != size {
            (self.size, self.shown) = (size, None);
        }
        // The next field has yet to be told from this one.
        (self.origin, self.same, self.lower) = fields;
    }

    /// Settles what the TV has been shown by the field that ends: each line the beam passes, with
    /// as many pixels as the video clock gives it. An interlaced picture shows both fields at once.
    pub fn end_field(&mut self, ram: &Rdram) {
        let control = self.registers[CONTROL];
        let depth = control & 3;
        let span = |register: u32| {
            ((register & 0x3FF) as usize).saturating_sub((register >> 16 & 0x3FF) as usize)
        };
        let step = |register: u32| ((register >> 16) as usize, (register & 0xFFF) as usize);
        // Vertically the register counts half lines.
        let (width, height) = (span(self.registers[H_VIDEO]), span(self.registers[V_VIDEO]) / 2);
        let (left, across) = step(self.registers[X_SCALE]);
        let (top, down) = step(self.registers[Y_SCALE]);
        let stride = self.registers[WIDTH] as usize;
        if depth < 2
            || stride == 0
            || (width * across) >> 10 == 0
            || (height * down) >> 10 == 0
        {
            (self.scan, self.shown) = (None, None);
            return;
        }
        // Only with half a line left over in each field does the TV put one between the other's.
        let interlaced = control & INTERLACED != 0 && self.registers[V_TOTAL] & 1 == 0;
        // With a stride of two lines the fields have the picture's lines by turns.
        let woven = interlaced && stride >= 2 * ((width * across) >> 10);
        let bytes = if depth == 3 { 4 } else { 2 };
        let mut origin = self.registers[ORIGIN] as usize;
        if woven {
            let line = stride / 2 * bytes;
            match origin.wrapping_sub(self.origin) as isize {
                0 => self.same = self.same.saturating_add(1),
                by if by == line as isize => (self.same, self.lower) = (0, self.odd),
                by if by == -(line as isize) => (self.same, self.lower) = (0, !self.odd),
                // Another picture: the fields take turns as before.
                _ => self.same = 0,
            }
            self.origin = origin;
            // One that stays put has no fields to tell apart; but a game may be late with one
            // or two.
            if self.same <= 3 && self.lower == self.odd {
                origin = origin.saturating_sub(line);
            }
        }
        self.size = (width, height << interlaced as u32);
        let pixels = |parts: usize| parts as f32 / 1024.0;
        let line_bytes = stride / (1 + woven as usize) * bytes;
        let tall = (((height * down) << woven as u32) >> 10).max(1);
        self.scan = Some(Scan {
            origin,
            stride: line_bytes,
            bytes,
            from: [pixels(left), if interlaced { 0.0 } else { pixels(top) }],
            size: [pixels(width * across), pixels((height * down) << woven as u32)],
            interlaced,
            gamma: control & GAMMA != 0,
            drawn: ram.is_drawn(origin, tall * line_bytes),
        });
        let stride = line_bytes;
        self.shown =
            Some(Shown { control, origin, stride, left, across, top, down, interlaced, woven });
    }

    /// Takes the picture that was shown last out of memory: its rows from the top down, each
    /// pixel red, green, blue and 255.
    pub fn paint(&self, ram: &Rdram, mut each: impl FnMut(&[[u8; 4]])) {
        let (width, height) = self.size;
        let mut out = vec![[0, 0, 0, 255]; width];
        let Some(shown) = self.shown else {
            (0..height).for_each(|_| each(&out));
            return;
        };
        let Shown { control, origin, stride, left, across, top, down, interlaced, woven } = shown;
        let deep = control & 3 == 3;

        // Which line of which field, and how far on to the next, in parts of 1024. The offsets
        // of the two fields differ by what their places on the TV do, so without them the lines
        // are where they belong.
        let line = |y: usize| match (interlaced, woven) {
            (true, true) => (y & 1, (y >> 1) * down),
            (true, false) => (0, y * down / 2),
            _ => (0, top + y * down),
        };
        let smoother = Smoother::new(Lines {
            ram,
            origin,
            stride,
            fields: 1 + woven as usize,
            width: ((left + (width - 1) * across) >> 10) + 1,
            height: (line(height - 1).1 >> 10) + 1,
            deep,
            filters: Filters::of(control),
        });
        // One for each field, which reads its lines one after the other.
        let mut smoothers = [smoother.clone(), smoother];
        let blend = control >> 8 & 3 != 3;
        let gamma = (control & GAMMA != 0).then(gamma);
        // Which pixel each is at, and how far on to the next, in parts of 32.
        let part = |at: usize| if blend { at as u16 >> 5 & 31 } else { 0 };
        // The usual: two for each.
        let twice = blend && across == 512 && left & 1023 == 0 && width & 1 == 0;
        let places: Vec<(usize, u16)> =
            (0..width).map(|x| left + x * across).map(|at| (at >> 10, part(at))).collect();
        let (mut row, mut below) = (Vec::new(), Vec::new());
        for y in 0..height {
            let (field, at) = line(y);
            smoothers[field].line(field, at >> 10, &mut row);
            let part = part(at);
            if part != 0 {
                smoothers[field].line(field, (at >> 10) + 1, &mut below);
                for (pixel, next) in row.iter_mut().zip(&below) {
                    *pixel = between(*pixel, *next, part);
                }
            }
            if !deep {
                widen(&mut row);
            }
            row.push(row[row.len() - 1]);
            if twice {
                double(&row[left >> 10..], &mut out);
            } else {
                for (out, &(at, part)) in out.iter_mut().zip(&places) {
                    let [r, g, b, _] = between(row[at], row[at + 1], part);
                    *out = [r, g, b, 255];
                }
            }
            if let Some(gamma) = &gamma {
                for pixel in &mut out {
                    *pixel = pixel.map(|part| gamma[part as usize]);
                }
            }
            each(&out);
        }
    }
}
