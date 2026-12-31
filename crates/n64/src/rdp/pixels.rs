//! Eight pixels of a line on their way from the edges into the picture.

use super::blend::{self, pattern};
use super::edges::{Coverage, Line};
use super::modes::Dither;
use super::{Colors, Half, LANES, Lane, Rdp, S, SHADE, Surface, T, Values, W, Z, mask, random};
use crate::rdram::Rdram;

/// 2^28 over a number from 2^14 to 2^15, near enough for a picture: 64 values and what they go
/// down by to the next. That the console has them to the last bit was not checked.
const INVERSE: [(i32, i32); 64] = {
    let mut table = [(0, 0); 64];
    let mut n = 0;
    while n < 64 {
        let (here, next) = (inverse(n as i32), inverse(n as i32 + 1));
        table[n] = (here, here - next);
        n += 1;
    }
    table
};

const fn inverse(n: i32) -> i32 {
    ((2 << 20) / (64 + n) + 1) / 2
}

/// A value `n` pixels on from `start`, without its fraction.
#[inline(always)]
fn step(start: i32, by: i32, n: usize) -> i32 {
    start.wrapping_add(by.wrapping_mul(n as i32)) >> 16
}

/// S and T over W, which is 1 at 0x7FFF, at eight pixels.
#[inline(never)]
fn divide(values: &Values, along: &Values, s: &mut Half, t: &mut Half) {
    let mut shifts = [0; LANES];
    let mut rest = [0; LANES];
    let mut place = [0; LANES];
    let mut behind = [0; LANES];
    for n in 0..LANES {
        let w = step(values[W], along[W], n);
        behind[n] = -((w <= 0) as i32);
        let w = w.max(1);
        let shift = w.leading_zeros() as i32 - 17;
        let whole = w << shift;
        (shifts[n], place[n], rest[n]) = (shift, whole >> 8 & 63, whole & 0xFF);
    }
    let mut by = [0; LANES];
    for n in 0..LANES {
        let (start, step) = INVERSE[(place[n] & 63) as usize];
        by[n] = start - ((step * rest[n]) >> 8);
    }
    for (which, out) in [(S, s), (T, t)] {
        for n in 0..LANES {
            let value = step(values[which], along[which], n);
            let most = (value >> 31) ^ 0x7FFF;
            // The one shift to the left is by one.
            let over = (value * by[n]) << (shifts[n] - 13).max(0) >> (13 - shifts[n]).max(0);
            let over = over.clamp(-0x8000, 0x7FFF);
            // Behind the eye it is as far off as can be.
            out[n] = (over ^ (over ^ most) & behind[n]) as i16;
        }
    }
}

/// Of a line's inside.
const ALL: Coverage =
    Coverage { count: [8; LANES], right: [0; LANES], down: [0; LANES], corner: [-1; LANES] };

/// A value at eight pixels: at their corners, or where that is outside, at the first point that
/// is not.
#[inline(always)]
fn spread(values: &Values, surface: &Surface, which: usize, covered: Option<&Coverage>) -> Lane {
    let (start, along) = (values[which], surface.along[which]);
    let mut out = [0; LANES];
    for n in 0..LANES {
        out[n] = start.wrapping_add(along.wrapping_mul(n as i32));
    }
    if let Some(Coverage { right, down, .. }) = covered {
        let (along, below) = (along >> 2, surface.down[which] >> 2);
        for n in 0..LANES {
            let off = along.wrapping_mul(right[n]).wrapping_add(below.wrapping_mul(down[n]));
            out[n] = out[n].wrapping_add(off);
        }
    }
    out
}

/// The depths of eight pixels, in 18 bits.
#[inline(never)]
fn depths(values: &Values, surface: &Surface, covered: Option<&Coverage>, out: &mut Lane) {
    let wide = spread(values, surface, Z, covered);
    for n in 0..LANES {
        out[n] = (wide[n] >> 13).clamp(0, blend::FURTHEST);
    }
}

/// The shade of eight pixels.
#[inline(never)]
fn shades(values: &Values, surface: &Surface, covered: Option<&Coverage>, out: &mut Colors) {
    for (part, out) in out.iter_mut().enumerate() {
        let wide = spread(values, surface, SHADE + part, covered);
        for n in 0..LANES {
            // Nine bits, whose uppermost quarter is below 0.
            let value = (wide[n] >> 16) as i16;
            out[n] = ((value.wrapping_add(0x80) & 0x1FF) - 0x80).clamp(0, 0xFF);
        }
    }
}

impl Rdp {
    pub(super) fn shade_line(
        &mut self,
        line: &Line,
        start: Values,
        surface: &Surface,
        ram: &mut Rdram,
    ) {
        // A pattern has four pixels, so all eights of a line have the same of it.
        let modes = &self.modes;
        if modes.dither != Dither::Noise {
            self.eight.by = [pattern(modes.dither, line.left, line.y); 3];
        }
        if modes.alpha_dither != Dither::Noise {
            let turn = if modes.alpha_inverse { 7 } else { 0 };
            self.eight.alpha_by =
                pattern(modes.alpha_dither, line.left, line.y).map(|by| by ^ turn);
        }
        for x in (line.left..=line.right).step_by(LANES) {
            let whole = line.covers(x);
            let covered = if whole { ALL } else { line.coverage(x) };
            let live = if self.modes.antialias {
                covered.count.map(|count| mask(count != 0))
            } else {
                covered.corner
            };
            if live == [0; LANES] {
                continue;
            }
            (self.eight.live, self.eight.count) = (live, covered.count);
            let by = x - line.left;
            let mut values = start;
            for n in 0..values.len() {
                values[n] = values[n].wrapping_add(surface.along[n].wrapping_mul(by));
            }
            let partly = if whole { None } else { Some(&covered) };
            self.pixels((x, line.y), partly, &values, surface, ram);
        }
    }

    /// `covered`: how, if not all over.
    fn pixels(
        &mut self,
        (x, y): (i32, i32),
        covered: Option<&Coverage>,
        values: &Values,
        surface: &Surface,
        ram: &mut Rdram,
    ) {
        let first = y as usize * self.color.width + x as usize;
        let numbers = |noise: &mut u32| std::array::from_fn(|_| random(noise) as i16);

        // Depth comes first: most of what is hidden needs nothing else.
        let depth_at = self.depth + first * 2;
        let slope = if self.modes.primitive_depth { self.primitive_slope } else { surface.slope };
        let (compares, writes) = (self.modes.compare_depth, self.modes.write_depth);
        if compares || writes {
            if self.modes.primitive_depth {
                self.eight.z = [self.primitive_z << 3; LANES];
            } else {
                depths(values, surface, covered, &mut self.eight.z);
            }
        }
        if compares && !self.eight.compare(self.modes.depth, slope, &ram.seen_all(depth_at)) {
            return;
        }

        shades(values, surface, covered, self.combiner.shade());
        self.eight.shade = self.combiner.shade()[3];
        self.textures(values, surface);
        if self.combiner.uses.noise {
            let numbers: Half = numbers(&mut self.noise);
            self.combiner.noise(&numbers.map(|number| (number & 7) << 5 | 0x10));
        }
        let (modes, eight) = (&self.modes, &mut self.eight);
        self.combiner.run(modes.key, &mut eight.color);
        if modes.alpha_dither == Dither::Noise {
            eight.alpha_by = numbers(&mut self.noise).map(|number| number & 7);
        }
        if modes.alpha_compare && modes.random_alpha {
            eight.least = numbers(&mut self.noise).map(|number| number & 0xFF);
        }
        eight.alpha(modes);

        // What is in the picture.
        let bytes = 1 << self.color.size.saturating_sub(1);
        let at = self.color.at + first * bytes;
        if !modes.read_image {
            (eight.there, eight.old) = ([[0; LANES]; 3], [7; LANES]);
        } else if bytes == 2 {
            eight.look(&ram.seen_all(at));
        } else {
            for n in 0..LANES {
                let there = if bytes == 4 {
                    let [r, g, b, a]: [u8; 4] = ram.read(at + n * 4);
                    [r, g, b, a >> 5]
                } else {
                    let [value] = ram.read(at + n);
                    [value, value, value, 7]
                };
                for part in 0..3 {
                    eight.there[part][n] = there[part] as i16;
                }
                eight.old[n] = there[3] as i16;
            }
        }
        if !eight.settle(modes) {
            return;
        }
        eight.mix(modes);
        if modes.dither == Dither::Noise {
            eight.by = [0; 3].map(|_| numbers(&mut self.noise).map(|number| number & 7));
        }
        if modes.dither != Dither::None {
            eight.dither();
        }

        let live = eight.live.map(|live| live as u16);
        if bytes == 2 {
            eight.put();
            ram.draw_all(at, &eight.words, &eight.hidden, &live);
        } else {
            for n in (0..LANES).filter(|&n| live[n] != 0) {
                let [r, g, b] = [0, 1, 2].map(|part| eight.out[part][n] as u16);
                if bytes == 4 {
                    ram.draw(at + n * 4, r << 8 | g, (g & 1) as u8 * 3);
                    ram.draw(at + n * 4 + 2, b << 8 | (eight.kept[n] as u16) << 5, 0);
                } else {
                    ram.receive((at + n) as u32, [r as u8]);
                }
            }
        }
        if writes {
            eight.put_depth(slope);
            ram.draw_all(depth_at, &eight.words, &eight.hidden, &live);
        }
    }

    /// Gets the texels the combiner is to have.
    fn textures(&mut self, values: &Values, surface: &Surface) {
        let uses = self.combiner.uses;
        if !(uses.texel0 || uses.texel1 || uses.next || uses.level) {
            return;
        }
        let (s, t) = self.places(values, surface);
        let mut tiles = [surface.tile, (surface.tile + 1) & 7].map(|tile| [tile as i16; LANES]);
        if self.modes.lod {
            // How far the next pixels' texels are, right and down.
            let mut right = *values;
            let mut down = *values;
            for n in [S, T, W] {
                right[n] = right[n].wrapping_add(surface.along[n]);
                down[n] = down[n].wrapping_add(surface.down[n]);
            }
            let (right, down) = (self.places(&right, surface), self.places(&down, surface));
            let far = std::array::from_fn(|n| {
                let to = |(s1, t1): &(Half, Half)| {
                    let far = |a: &Half, b: &Half| (a[n] as i32 - b[n] as i32).abs();
                    far(s1, &s).max(far(t1, &t))
                };
                to(&right).max(to(&down))
            });
            let [first, second, part] =
                self.texture.levels(&far, surface.tile, surface.levels, &self.modes);
            tiles = [first, second];
            *self.combiner.level() = part;
        } else {
            *self.combiner.level() = [0xFF; LANES];
        }
        let converts = self.modes.convert_first && !self.modes.plain[1];
        if uses.texel0 || uses.texel1 && converts {
            self.texel(0, &tiles[0], &s, &t);
        }
        if uses.texel1 {
            if converts {
                let mut colors = *self.combiner.texel(0);
                self.texture.to_rgb(&mut colors);
                *self.combiner.texel(1) = colors;
            } else {
                self.texel(1, &tiles[1], &s, &t);
            }
        }
        if uses.next {
            let mut next = *values;
            for n in [S, T, W] {
                next[n] = next[n].wrapping_add(surface.along[n]);
            }
            let (s, t) = self.places(&next, surface);
            self.texel(2, &tiles[0], &s, &t);
        }
    }

    /// Where in the textures eight pixels are.
    fn places(&self, values: &Values, surface: &Surface) -> (Half, Half) {
        let (mut s, mut t) = ([0; LANES], [0; LANES]);
        if self.modes.perspective {
            divide(values, &surface.along, &mut s, &mut t);
        } else {
            for (which, out) in [(S, &mut s), (T, &mut t)] {
                for n in 0..LANES {
                    out[n] = step(values[which], surface.along[which], n) as i16;
                }
            }
        }
        (s, t)
    }

    /// Gets the first texel, the second, or the next pixel's first.
    fn texel(&mut self, which: usize, tiles: &Half, s: &Half, t: &Half) {
        let second = which == 1;
        let out = self.combiner.texel(which);
        self.texture.sample(tiles[0] as usize, s, t, &self.modes, second, out);
        let mut done = tiles[0];
        // Pixels far apart in size may each have another.
        for n in 1..LANES {
            if tiles[n] != done {
                done = tiles[n];
                let mut other = [[0; LANES]; 4];
                self.texture.sample(done as usize, s, t, &self.modes, second, &mut other);
                for part in 0..4 {
                    out[part][n..].copy_from_slice(&other[part][n..]);
                }
            }
        }
    }
}
