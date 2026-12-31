//! The RDP: takes commands, and draws rectangles and triangles into RDRAM.
//!
//! A primitive goes line by line, a line eight pixels at a time, and those eight through one
//! stage after another: how much of each it covers, depth, texture, the color combiner and the
//! blender. A stage does the same to all eight, so that the compiler makes vectors of it.

// Loops over lanes, one after the other, are what the compiler makes vectors of.
#![allow(clippy::needless_range_loop)]

mod blend;
mod combine;
mod edges;
mod lit;
mod modes;
pub(crate) mod owed;
mod pixels;
pub mod scene;
mod texture;

use intact_state::snapshot;

use blend::Eight;
use combine::Combiner;
use edges::Edges;
use lit::{Ink, Lit};
use modes::{Cycle, Modes};
use scene::Scene;
use texture::Texture;

use crate::rdram::Rdram;

/// Pixels that go through at once, and a value for each.
const LANES: usize = 8;
type Lane = [i32; LANES];
/// The same where 16 bits do, which the host has all eight of in one register. As a mask it has
/// all ones or none.
type Half = [i16; LANES];
/// Red, green, blue and alpha.
type Color = [i32; 4];
type Colors = [Half; 4];

/// `a` where `mask` has all ones, `b` where it has none.
#[inline(always)]
fn select(mask: i16, a: i16, b: i16) -> i16 {
    b ^ (a ^ b) & mask
}

/// A mask of what holds.
#[inline(always)]
fn mask(holds: bool) -> i16 {
    -(holds as i16)
}

const SHADE: usize = 0;
const S: usize = 4;
const T: usize = 5;
const W: usize = 6;
const Z: usize = 7;

/// What is interpolated over a primitive, 16.16 each: the shade's four parts, S, T, W and Z.
type Values = [i32; 8];

/// An image in RDRAM.
#[derive(Clone, Copy, Default, PartialEq)]
struct Image {
    at: usize,
    /// Pixels a line.
    width: usize,
    /// 4 bits a pixel, 8, 16 or 32.
    size: u32,
}
snapshot!(Image {
    at: usize,
    width: usize,
    size: u32,
});

#[derive(Clone, Copy, Default)]
struct Scissor {
    /// In quarters of pixels.
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    /// The lines of one field alone: the even or the odd ones.
    field: Option<i32>,
}
snapshot!(Scissor {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
    field: Option<i32>,
});

/// How the values change over a primitive, and what it has of them.
struct Surface {
    along: Values,
    down: Values,
    tile: usize,
    /// The number of its smallest texture, counted from its largest.
    levels: i32,
    /// `|dz/dx| + |dz/dy|`, or the one set for all of it.
    slope: i32,
}

#[derive(Clone)]
pub struct Rdp {
    /// A command that is not all there yet.
    command: [u64; 22],
    length: usize,
    /// The command that set the modes, and what it says.
    mode_word: u64,
    modes: Modes,
    combiner: Combiner,
    texture: Texture,
    scissor: Scissor,
    color: Image,
    depth: usize,
    source: Image,
    fill: u32,
    fog: Color,
    blend: Color,
    primitive_z: i32,
    primitive_slope: i32,
    noise: u32,
    /// What it works on just now.
    eight: Eight,
    /// Its own cycles since `time` was last asked.
    time: u64,
    /// What is drawn, if anyone asks for it.
    pub scene: Option<Box<Scene>>,
    /// How far its pictures are lit. What was put off goes without: it is noted already.
    pub lit: Option<Lit>,
}
snapshot!(Rdp {
    command: [u64; 22],
    length: usize,
    mode_word: u64,
    combiner: Combiner,
    texture: Texture,
    scissor: Scissor,
    color: Image,
    depth: usize,
    source: Image,
    fill: u32,
    fog: Color,
    blend: Color,
    primitive_z: i32,
    primitive_slope: i32,
    noise: u32,
    time: u64,
} skip { modes, eight, scene, lit });

fn color(word: u64) -> Color {
    (word as u32).to_be_bytes().map(i32::from)
}

/// The `bits` bits of `word` from bit `at` up.
fn bits(word: u64, at: u32, bits: u32) -> i32 {
    (word >> at) as i32 & ((1 << bits) - 1)
}

/// Those as a number with a sign.
fn signed(word: u64, at: u32, bits: u32) -> i32 {
    ((word >> at) as i32) << (32 - bits) >> (32 - bits)
}

/// Doublewords the command that starts with `word` has.
fn length(word: u64) -> usize {
    let has = |bit: u32| (word >> 56 >> bit & 1) as usize;
    match word >> 56 & 0x3F {
        0x08..0x10 => 4 + has(2) * 8 + has(1) * 8 + has(0) * 2,
        0x24 | 0x25 => 2,
        _ => 1,
    }
}

impl Default for Rdp {
    fn default() -> Self {
        Self::new()
    }
}

impl Rdp {
    pub fn new() -> Self {
        Self {
            command: [0; 22],
            length: 0,
            mode_word: 0,
            modes: Modes::new(0),
            combiner: Combiner::new(),
            texture: Texture::new(),
            scissor: Scissor::default(),
            color: Image::default(),
            depth: 0,
            source: Image::default(),
            fill: 0,
            fog: [0; 4],
            blend: [0; 4],
            primitive_z: 0,
            primitive_slope: 0,
            noise: 1,
            eight: Eight::default(),
            time: 0,
            scene: None,
            lit: Some(Lit::default()),
        }
    }

    /// Works out again what a state leaves out; whether the rest is as it can be.
    pub fn loaded(&mut self) -> bool {
        self.modes = Modes::new(self.mode_word);
        self.combiner.loaded(self.modes.cycle);
        let Scissor { left, top, right, bottom, .. } = self.scissor;
        let image = |image: &Image| {
            // Only before any is set is there no width.
            let wide = (1..=1024).contains(&image.width) || image.width == 0 && image.size == 0;
            image.at <= 0xFF_FFFF && wide && image.size <= 3
        };
        let byte = |color: &Color| color.iter().all(|part| (0..=0xFF).contains(part));
        self.length < self.command.len()
            && byte(&self.fog)
            && byte(&self.blend)
            && (0..=0x7FFF).contains(&self.primitive_z)
            && (0..=0xFFFF).contains(&self.primitive_slope)
            && self.texture.sane()
            && self.combiner.sane()
            && [left, top, right, bottom].iter().all(|edge| (0..0x1000).contains(edge))
            && image(&self.color)
            && image(&self.source)
            && self.depth <= 0xFF_FFFF
            && self.time < 1 << 32
    }

    /// The cycles gone by since the last call.
    pub fn time(&mut self) -> u64 {
        std::mem::take(&mut self.time)
    }

    /// The next doubleword of the commands; whether it says that all is to be done by now.
    pub fn take(&mut self, word: u64, ram: &mut Rdram) -> bool {
        self.command[self.length] = word;
        self.length += 1;
        if self.length < length(self.command[0]) {
            return false;
        }
        self.length = 0;
        self.time += 1;
        self.execute(self.command[0], ram)
    }

    fn execute(&mut self, word: u64, ram: &mut Rdram) -> bool {
        if let Some(scene) = &mut self.scene {
            match word >> 56 & 0x3F {
                0x30 | 0x33 | 0x34 => (scene.set, scene.loaded) = (false, false),
                0x2A..=0x2C | 0x2E..0x3D => scene.set = false,
                _ => {}
            }
        }
        if ram.owed.on {
            self.put_off(word >> 56 & 0x3F, length(word), ram);
        }
        let tile = bits(word, 24, 3) as usize;
        let image = Image {
            at: word as usize & 0xFF_FFFF,
            width: bits(word, 32, 10) as usize + 1,
            size: bits(word, 51, 2) as u32,
        };
        match word >> 56 & 0x3F {
            0x08..0x10 => self.triangle(ram),
            command @ (0x24 | 0x25) => self.texture_rectangle(command == 0x25, ram),
            0x29 => return true,
            0x2A => {
                self.combiner.key(1, bits(word, 24, 8), bits(word, 16, 8), bits(word, 44, 12));
                self.combiner.key(2, bits(word, 8, 8), bits(word, 0, 8), bits(word, 32, 12));
            }
            0x2B => self.combiner.key(0, bits(word, 8, 8), bits(word, 0, 8), bits(word, 16, 12)),
            0x2C => {
                let k = [45, 36, 27, 18, 9, 0].map(|at| signed(word, at, 9));
                self.texture.convert = [k[0], k[1], k[2], k[3]];
                self.combiner.convert(k[4], k[5]);
            }
            0x2D => {
                self.scissor = Scissor {
                    left: bits(word, 44, 12),
                    top: bits(word, 32, 12),
                    right: bits(word, 12, 12),
                    bottom: bits(word, 0, 12),
                    field: (bits(word, 25, 1) != 0).then(|| bits(word, 24, 1)),
                };
            }
            0x2E => {
                self.primitive_z = bits(word, 16, 15);
                self.primitive_slope = bits(word, 0, 16);
            }
            0x2F => {
                (self.mode_word, self.modes) = (word, Modes::new(word));
                self.combiner.choose(self.modes.cycle);
            }
            0x30 => self.time += self.texture.load_table(tile, word, self.source, ram),
            0x32 => self.texture.set_size(tile, word),
            0x33 => self.time += self.texture.load_block(tile, word, self.source, ram),
            0x34 => self.time += self.texture.load_tile(tile, word, self.source, ram),
            0x35 => self.texture.set_tile(tile, word),
            0x36 => self.fill_rectangle(word, ram),
            0x37 => self.fill = word as u32,
            0x38 => self.fog = color(word),
            0x39 => self.blend = color(word),
            0x3A => {
                self.texture.smallest = bits(word, 40, 5);
                self.combiner.primitive(color(word), bits(word, 32, 8));
            }
            0x3B => self.combiner.environment(color(word)),
            0x3C => {
                self.combiner.set(word);
                self.combiner.choose(self.modes.cycle);
            }
            0x3D => self.source = image,
            0x3E | 0x3F => {
                let was = (self.depth, self.color);
                if word >> 56 & 1 == 0 {
                    self.depth = image.at;
                } else {
                    self.color = image;
                }
                if (self.depth, self.color) != was {
                    self.close(ram);
                }
            }
            // Those that wait for a part of it to be done, and those without a use.
            _ => {}
        }
        false
    }

    fn triangle(&mut self, ram: &mut Rdram) {
        let [word, l, h, m] = self.command[..4].try_into().unwrap();
        let has = |bit: u32| word >> bit & 1 != 0;
        // The integer part of four values in a doubleword, and their fractions two further on.
        let four = |at: usize| -> [i32; 4] {
            std::array::from_fn(|n| {
                let part = |word: u64| (word >> (48 - 16 * n)) as u32 & 0xFFFF;
                (part(self.command[at]) << 16 | part(self.command[at + 2])) as i32
            })
        };
        let mut start = [0; 8];
        let (mut along, mut edge, mut down) = ([0; 8], [0; 8], [0; 8]);
        let mut at = 4;
        if has(58) {
            for (values, by) in [(&mut start, 0), (&mut along, 1), (&mut edge, 4), (&mut down, 5)] {
                values[SHADE..4].copy_from_slice(&four(at + by));
            }
            at += 8;
        }
        if has(57) {
            for (values, by) in [(&mut start, 0), (&mut along, 1), (&mut edge, 4), (&mut down, 5)] {
                values[S..=W].copy_from_slice(&four(at + by)[..3]);
            }
            at += 8;
        }
        if has(56) {
            let (first, second) = (self.command[at], self.command[at + 1]);
            start[Z] = (first >> 32) as i32;
            along[Z] = first as i32;
            edge[Z] = (second >> 32) as i32;
            down[Z] = second as i32;
        }
        let x = |word: u64| signed(word, 32, 28) << 2;
        let slope = |word: u64| signed(word, 0, 30);
        let edges = Edges {
            top: signed(word, 0, 14),
            middle: signed(word, 16, 14),
            bottom: signed(word, 32, 14),
            major_left: has(55),
            major: (x(h), slope(h)),
            upper: (x(m), slope(m)),
            lower: (x(l), slope(l)),
        };
        let surface = Surface {
            along,
            down,
            tile: bits(word, 48, 3) as usize,
            levels: bits(word, 51, 3),
            slope: along[Z].saturating_abs().saturating_add(down[Z].saturating_abs()) >> 16,
        };
        self.draw(&edges, start, &edge, surface, ram);
    }

    fn fill_rectangle(&mut self, word: u64, ram: &mut Rdram) {
        let flat = [0; 8];
        let surface = Surface { along: flat, down: flat, tile: 0, levels: 0, slope: 0 };
        self.draw(&self.rectangle(word), flat, &flat, surface, ram);
    }

    fn texture_rectangle(&mut self, flip: bool, ram: &mut Rdram) {
        let [word, second] = self.command[..2].try_into().unwrap();
        let (mut start, mut along, mut down) = ([0; 8], [0; 8], [0; 8]);
        start[S] = signed(second, 48, 16) << 16;
        start[T] = signed(second, 32, 16) << 16;
        // From 5.10 to 10.5 with 16 more.
        let (s, t) = (signed(second, 16, 16) << 11, signed(second, 0, 16) << 11);
        if flip {
            (down[S], along[T]) = (s, t);
        } else {
            (along[S], down[T]) = (s, t);
        }
        let tile = bits(word, 24, 3) as usize;
        let surface = Surface { along, down, tile, levels: 0, slope: 0 };
        self.draw(&self.rectangle(word), start, &down, surface, ram);
    }

    /// A rectangle is a triangle whose edges go straight down.
    fn rectangle(&self, word: u64) -> Edges {
        let x = |at: u32| (bits(word, at, 12) << 16, 0);
        let mut bottom = bits(word, 32, 12);
        // These two modes draw the last line and column as well.
        if self.modes.cycle >= Cycle::Copy {
            bottom |= 3;
        }
        Edges {
            top: bits(word, 0, 12),
            middle: bottom,
            bottom,
            major_left: true,
            major: x(12),
            upper: x(44),
            lower: x(44),
        }
    }

    /// Draws a primitive. `start` holds at the top of the line it starts in, where the major edge
    /// is then, and changes by `edge` for each line that goes along.
    fn draw(
        &mut self,
        edges: &Edges,
        start: Values,
        edge: &Values,
        surface: Surface,
        ram: &mut Rdram,
    ) {
        self.keep(edges, &start, edge, &surface);
        // Depths may be drawn over a picture, as rectangles too, and so may one of 8 bits a pixel.
        let ink = self.ink();
        let clears = self.color.at == self.depth && self.modes.cycle == Cycle::Fill;
        let aside = self.color.size < 2 || clears && ink != Some(Ink::Black);
        let ink = if aside { None } else { ink };
        let mut lit = self.lit.take();
        if let (Some(lit), Some(_)) = (&mut lit, ink) {
            lit.begin(self.color.at, self.color.width * self.bytes(), self.bytes(), ram);
        }
        let depths = (self.scissor.bottom as usize / 4 + 1) * self.color.width * 2;
        let deep = self.modes.write_depth
            && self.modes.cycle < Cycle::Copy
            && (lit.as_ref().is_some_and(|lit| lit.has(self.depth, self.depth + depths))
                // Over the picture drawn on right now, further down than it was known to go.
                || self.color.at < self.depth + depths
                    && self.depth < self.color.at + depths / 2 * self.bytes());
        let reach = self.reach(ram);
        self.eight.begin(&self.blend, &self.fog);
        let first = edges.top >> 2;
        // The console takes the values where the long edge is furthest out within a line: at its
        // top, or three quarters down if it goes outwards. From there it goes back up by `down`.
        let outwards = if edges.major_left { edges.major.1 < 0 } else { edges.major.1 > 0 };
        let quarters = if outwards && self.modes.cycle < Cycle::Copy { 3 } else { 0 };
        let whole = self.modes.cycle >= Cycle::Copy;
        let mut scissor = self.scissor;
        if let Some(line) = ram.owed.only {
            scissor.top = scissor.top.max(line * 4);
            scissor.bottom = scissor.bottom.min(line * 4 + 4);
        }
        // A line takes time even if nothing of it is drawn.
        self.time += (edges.bottom.min(scissor.bottom) - edges.top).max(0) as u64 / 4;
        edges.lines(&scissor, whole, |line| {
            if scissor.field.is_some_and(|field| line.y & 1 != field) {
                return;
            }
            if let (Some(lit), Some(ink)) = (&mut lit, ink) {
                let (left, right) = self.inked(line, ink);
                if left <= right {
                    lit.line(line.y, left, right, ink, ram);
                }
            }
            if let Some(lit) = &mut lit {
                let first = line.y as usize * self.color.width + line.left as usize;
                let count = (line.right - line.left + 1) as usize;
                let mut spoil = |at: usize, bytes: usize| {
                    lit.spoil(at + first * bytes, at + (first + count) * bytes);
                };
                if aside {
                    spoil(self.color.at, self.bytes());
                }
                if deep {
                    spoil(self.depth, 2);
                }
            }
            // The values at the left end.
            let by = (line.y - first) as i64;
            let from = match self.modes.cycle {
                // It counts from the edge by itself.
                Cycle::Copy => 0,
                _ => {
                    let major = line.major as i64 + edges.major.1 as i64 * quarters;
                    ((line.left as i64) << 16) - (major >> 2)
                }
            };
            let values = std::array::from_fn(|n| {
                let across = (surface.along[n] as i64 * from) >> 16;
                let out = ((edge[n] as i64 - surface.down[n] as i64) * quarters) >> 2;
                (start[n] as i64 + edge[n] as i64 * by + out + across) as i32
            });
            let pixels = (line.right - line.left + 1) as u64;
            // A line has to be begun, read and written; how long that is is a guess.
            self.time += 8 + match self.modes.cycle {
                Cycle::One => pixels,
                Cycle::Two => pixels * 2,
                Cycle::Copy | Cycle::Fill => pixels / 4,
            };
            if let Some(reach) = &reach {
                return ram.owe(reach, line);
            }
            match self.modes.cycle {
                Cycle::Fill => self.fill_line(line, ram),
                Cycle::Copy => self.copy_line(line, values, &surface, ram),
                _ => self.shade_line(line, values, &surface, ram),
            }
        });
        self.lit = lit;
    }

    fn fill_line(&self, line: &edges::Line, ram: &mut Rdram) {
        let row = self.color.at + line.y as usize * self.color.width * self.bytes();
        let fill = self.fill.to_be_bytes();
        let mut at = row + line.left as usize * self.bytes();
        let end = row + (line.right as usize + 1) * self.bytes();
        if at & 1 != 0 {
            ram.receive(at as u32, [fill[at & 3]]);
            at += 1;
        }
        let [a, b, c, d] = fill;
        ram.draw_over(at, end & !1, [u16::from_be_bytes([a, b]), u16::from_be_bytes([c, d])]);
        at = at.max(end & !1);
        if at < end {
            ram.receive(at as u32, [fill[at & 3]]);
        }
    }

    /// Bytes a pixel of the picture has.
    fn bytes(&self) -> usize {
        1 << self.color.size.saturating_sub(1)
    }

    /// Four texels of 16 bits at a time, or eight of 8, go straight to the picture.
    fn copy_line(
        &mut self,
        line: &edges::Line,
        start: Values,
        surface: &Surface,
        ram: &mut Rdram,
    ) {
        let bytes = self.bytes();
        let group = 8 / bytes as i32;
        let row = self.color.at + line.y as usize * self.color.width * bytes;
        for x in line.left..=line.right {
            let n = x - (line.major >> 18);
            let s = start[S].wrapping_add(surface.along[S].wrapping_mul(n / group)) >> 16;
            let t = start[T].wrapping_add(surface.along[T].wrapping_mul(n / group)) >> 16;
            let modes = &self.modes;
            let texel = self.texture.raw(surface.tile, s + ((n % group) << 5), t, modes);
            let at = row + x as usize * bytes;
            if bytes == 1 {
                let texel = (texel >> 8) as u8;
                // Zero is never drawn, even with a threshold of zero: seen in krom's picture of one
                // of his tests.
                let shows = texel != 0 && texel as i32 >= self.blend[3];
                if !modes.alpha_compare || shows {
                    ram.receive(at as u32, [texel]);
                }
            } else if !modes.alpha_compare || texel & 1 != 0 {
                ram.draw(at, texel, (texel & 1) as u8 * 3);
            }
        }
    }
}

/// The next random number.
fn random(noise: &mut u32) -> i32 {
    *noise ^= *noise << 13;
    *noise ^= *noise >> 17;
    *noise ^= *noise << 5;
    (*noise >> 8) as i32
}
