//! The end of a pixel's way: depth, and mixing it with what is in the picture.
//!
//! Each stage is a function that stays one, and finds its lanes behind a reference: within a
//! large function the compiler takes them apart.

use super::modes::{Cycle, Depth, Dest, Dither, Mix, Modes};
use super::{Color, Colors, Half, LANES, Lane, mask, select};

/// The two patterns of four by four that a dither adds. The first is also in libdragon's
/// mksprite.
const SQUARE: [[i16; 4]; 4] = [[0, 6, 1, 7], [4, 2, 5, 3], [3, 5, 2, 4], [7, 1, 6, 0]];
const BAYER: [[i16; 4]; 4] = [[0, 4, 1, 5], [4, 0, 5, 1], [3, 7, 2, 6], [7, 3, 6, 2]];

/// A pattern's line `y` from `x` on, or nothing for the other two dithers.
#[inline(always)]
pub fn pattern(dither: Dither, x: i32, y: i32) -> Half {
    let table = match dither {
        Dither::Square => &SQUARE,
        Dither::Bayer => &BAYER,
        Dither::Noise | Dither::None => return [0; LANES],
    };
    let row = &table[y as usize & 3];
    let four: [i16; 4] = std::array::from_fn(|n| row[(x as usize + n) & 3]);
    std::array::from_fn(|n| four[n & 3])
}

pub const FURTHEST: i32 = 0x3_FFFF;

/// Depths in memory have 11 bits and an exponent, which is finer the further away it is: by how
/// much they shift.
#[inline(always)]
fn step(exponent: i32) -> i32 {
    (6 - exponent).max(0)
}

/// A depth of 18 bits as it is stored, in 14.
#[inline(always)]
fn pack(z: i32) -> i32 {
    let exponent = ((!(z << 14)).leading_zeros() as i32).min(7);
    exponent << 11 | z >> step(exponent) & 0x7FF
}

/// And back, with how far apart two that are next to each other are.
#[inline(always)]
fn unpack(z: i32) -> (i32, i32) {
    let exponent = z >> 11 & 7;
    let step = step(exponent);
    ((z & 0x7FF) << step | (0x4_0000 - (0x4_0000 >> exponent)), 1 << step)
}

/// What there is of eight pixels between one stage and the next.
#[derive(Clone, Default)]
pub struct Eight {
    /// All ones for those that are to be drawn.
    pub live: Half,
    /// How many eighths of each are covered.
    pub count: Half,
    pub z: Lane,
    seen: Seen,
    /// May be drawn if it fills the pixel up, and if not.
    full: Half,
    part: Half,
    /// Not clearly in front of what is there.
    touches: Half,
    /// How many eighths of it are in front, where it cuts through another surface.
    before: Half,
    /// What the combiner made.
    pub color: Colors,
    /// The shade's alpha.
    pub shade: Half,
    /// The dithers' patterns, or random numbers.
    pub alpha_by: Half,
    pub by: [Half; 3],
    /// The alpha that a pixel has to have.
    pub least: Half,
    /// The picture's color, and its coverage less one.
    pub there: [Half; 3],
    pub old: Half,
    /// It fills the pixel up, and it mixes with what is there.
    fills: Half,
    blends: Half,
    /// The blend and the fog color.
    blend: [Half; 3],
    fog: [Half; 3],
    alphas: [Half; 4],
    first: [Half; 3],
    mixed: [Half; 3],
    pub out: [Half; 3],
    /// The coverage to store.
    pub kept: Half,
    pub words: [u16; LANES],
    pub hidden: [u8; LANES],
}

/// How depths are to those in memory.
#[derive(Clone, Default)]
struct Seen {
    old: Lane,
    slopes: Lane,
    /// Nothing is there, it is behind this, and it is nearer or further away than this by no more
    /// than the slopes.
    nothing: Half,
    front: Half,
    nearer: Half,
    farther: Half,
}

impl Seen {
    /// `there`: what is in memory, with its hidden bits. The slope is in whole steps of Z.
    #[inline(never)]
    fn look(&mut self, z: &Lane, slope: i32, (words, hidden): &([u16; 8], [u8; 8])) {
        for n in 0..LANES {
            let word = words[n] as i32;
            let (old, step) = unpack(word >> 2);
            let old_slope = 1 << (word << 2 & 0xC | hidden[n] as i32);
            // No finer than memory has it.
            let by = (slope.max(old_slope) << 3).max(step);
            (self.old[n], self.slopes[n]) = (old, by);
            self.nothing[n] = mask(old == FURTHEST);
            self.front[n] = mask(z[n] < old);
            self.nearer[n] = mask(z[n] - by <= old);
            self.farther[n] = mask(z[n] + by >= old);
        }
    }
}

impl Eight {
    /// Sets what is the same for all of a primitive.
    pub fn begin(&mut self, blend: &Color, fog: &Color) {
        let plain = |color: &Color| [0, 1, 2].map(|part| [color[part] as i16; LANES]);
        (self.blend, self.fog) = (plain(blend), plain(fog));
        self.alphas[1] = [fog[3] as i16 >> 3; LANES];
        self.least = [blend[3] as i16; LANES];
        self.passes();
    }

    /// No depth is compared.
    fn passes(&mut self) {
        (self.full, self.part, self.touches) = ([-1; LANES], [-1; LANES], [-1; LANES]);
        self.before = [8; LANES];
    }

    /// Whether any is to be drawn still.
    #[inline(always)]
    pub fn any(&self) -> bool {
        self.live.iter().fold(0, |all, live| all | live) != 0
    }

    /// Compares the depths with those in memory, and drops what is hidden either way.
    #[inline(never)]
    pub fn compare(&mut self, mode: Depth, slope: i32, there: &([u16; 8], [u8; 8])) -> bool {
        self.seen.look(&self.z, slope, there);
        let Seen { nothing, front, nearer, farther, .. } = &self.seen;
        if mode == Depth::Decal {
            for n in 0..LANES {
                self.full[n] = nearer[n] & farther[n] & !nothing[n];
            }
            self.part = self.full;
        } else {
            let part = if mode == Depth::Transparent { front } else { nearer };
            for n in 0..LANES {
                self.full[n] = front[n] | nothing[n];
                self.part[n] = part[n] | nothing[n];
            }
        }
        self.touches = *farther;
        if mode == Depth::Interpenetrating {
            for n in 0..LANES {
                let through = front[n] & farther[n] & !nothing[n] != 0;
                let ahead = (self.seen.old[n] - self.z[n]) * 8;
                self.before[n] =
                    if through { (ahead / self.seen.slopes[n]).min(8) as i16 } else { 8 };
            }
        }
        for n in 0..LANES {
            self.live[n] &= self.full[n] | self.part[n];
        }
        self.any()
    }

    /// Alpha and coverage change each other.
    #[inline(never)]
    pub fn alpha(&mut self, modes: &Modes) {
        let (alpha, count) = (&mut self.color[3], &mut self.count);
        let from_coverage = mask(modes.alpha_from_coverage);
        let by_alpha = mask(modes.coverage_by_alpha);
        for n in 0..LANES {
            // 0xFF is all of it.
            let whole = alpha[n] - mask(alpha[n] == 0xFF);
            let both = (whole * count[n] + 4) >> 3;
            let dithered = (alpha[n] + self.alpha_by[n]).min(0xFF);
            let covered = select(by_alpha, both, count[n] << 5).min(0xFF);
            alpha[n] = select(from_coverage, covered, dithered);
            count[n] = select(by_alpha, both >> 5, count[n]);
        }
        if modes.alpha_compare {
            for n in 0..LANES {
                self.live[n] &= mask(alpha[n] >= self.least[n]);
            }
        }
    }

    /// Takes apart a picture's pixels of 16 bits.
    #[inline(never)]
    pub fn look(&mut self, (words, hidden): &([u16; 8], [u8; 8])) {
        let [r, g, b] = &mut self.there;
        for n in 0..LANES {
            let word = words[n];
            r[n] = (word >> 8 & 0xF8) as i16;
            g[n] = (word >> 3 & 0xF8) as i16;
            b[n] = (word << 2 & 0xF8) as i16;
            self.old[n] = ((word & 1) << 2 | hidden[n] as u16) as i16;
        }
    }

    /// Which are drawn, which are mixed, and the coverage they leave.
    #[inline(never)]
    pub fn settle(&mut self, modes: &Modes) -> bool {
        let (smooth, force) = (mask(modes.antialias), mask(modes.force_blend));
        for n in 0..LANES {
            let fills = mask(self.old[n] + self.count[n] >= 8);
            // Where surfaces cut through each other.
            let count = select(fills, self.before[n].min(self.count[n]), self.count[n]);
            let pass = select(fills, self.full[n], self.part[n]);
            // Without antialiasing nothing asks if any of it is left.
            self.live[n] &= pass & (mask(count != 0) | !smooth);
            self.blends[n] = smooth & self.touches[n] & !fills | force;
            (self.fills[n], self.count[n]) = (fills, count);
        }
        coverage(modes.dest, &self.count, &self.old, &self.blends, &mut self.kept);
        self.any()
    }

    /// The blender.
    pub fn mix(&mut self, modes: &Modes) {
        for n in 0..LANES {
            self.alphas[0][n] = self.color[3][n] >> 3;
            self.alphas[2][n] = self.shade[n] >> 3;
        }
        let color = self.color.first_chunk().unwrap();
        let mut sources = Sources {
            colors: [color, &self.there, &self.blend, &self.fog],
            alphas: &self.alphas,
            coverage: &self.old,
        };
        let mut last = &modes.mix[0];
        if modes.cycle == Cycle::Two {
            sources.mix(last, false, &mut self.first);
            sources.colors[0] = &self.first;
            last = &modes.mix[1];
        }
        let p = sources.colors[last.p & 3];
        if self.blends.iter().all(|&blends| blends == 0) {
            self.out = *p;
        } else {
            sources.mix(last, !modes.force_blend, &mut self.mixed);
            // All of `p` is just that, not 31 parts of 32.
            let alone = mask(last.a == 0 && last.b == 0);
            choose(&self.blends, &self.color[3], alone, &self.mixed, p, &mut self.out);
        }
        if modes.color_on_overflow {
            let m = sources.colors[last.m & 3];
            for part in 0..3 {
                for n in 0..LANES {
                    self.out[part][n] = select(self.fills[n], self.out[part][n], m[part][n]);
                }
            }
        }
    }

    /// Rounds the colors to 5 bits, up where what is lost is more than the pattern has.
    #[inline(never)]
    pub fn dither(&mut self) {
        for (color, by) in self.out.iter_mut().zip(&self.by) {
            for n in 0..LANES {
                let up = ((color[n] & 0xF8) + 8).min(0xFF);
                color[n] = select(mask(color[n] & 7 > by[n]), up, color[n]);
            }
        }
    }

    /// Puts together a picture's pixels of 16 bits.
    #[inline(never)]
    pub fn put(&mut self) {
        let [r, g, b] = &self.out;
        for n in 0..LANES {
            let kept = self.kept[n];
            let word = (r[n] & 0xF8) << 8 | (g[n] & 0xF8) << 3 | (b[n] & 0xF8) >> 2 | kept >> 2;
            self.words[n] = word as u16;
            self.hidden[n] = kept as u8 & 3;
        }
    }

    /// The same of depths, with their slope.
    #[inline(never)]
    pub fn put_depth(&mut self, slope: i32) {
        let slope = (slope.max(1) as u32).ilog2() as u16 & 0xF;
        for n in 0..LANES {
            self.words[n] = (pack(self.z[n]) as u16) << 2 | slope >> 2;
        }
        self.hidden = [slope as u8 & 3; LANES];
    }
}

/// The mixed color where `blends` says so and alpha is not all there is.
#[inline(never)]
fn choose(
    blends: &Half,
    alpha: &Half,
    alone: i16,
    mixed: &[Half; 3],
    p: &[Half; 3],
    out: &mut [Half; 3],
) {
    for part in 0..3 {
        for n in 0..LANES {
            let takes = blends[n] & !(alone & mask(alpha[n] == 0xFF));
            out[part][n] = select(takes, mixed[part][n], p[part][n]);
        }
    }
}

/// The coverage to store, less one: of pixels that have `new` eighths and lie on `old` + 1.
#[inline(always)]
fn coverage(dest: Dest, new: &Half, old: &Half, blends: &Half, out: &mut Half) {
    match dest {
        Dest::Clamp => {
            for n in 0..LANES {
                out[n] = select(blends[n], (old[n] + new[n]).min(7), (new[n] - 1) & 7);
            }
        }
        Dest::Wrap => {
            for n in 0..LANES {
                out[n] = (old[n] + new[n]) & 7;
            }
        }
        Dest::Full => *out = [7; LANES],
        Dest::Save => *out = *old,
    }
}

/// 2^18 over each number to 16, rounded up: for what a blend has, as good as dividing by it.
const OVER: [i32; 32] = {
    let mut table = [0; 32];
    let mut n = 1;
    while n <= 16 {
        table[n] = ((1 << 18) + n as i32 - 1) / n as i32;
        n += 1;
    }
    table
};

/// What the blender can take, each by its number.
struct Sources<'a> {
    /// The pixel, the picture, the blend color and the fog color.
    colors: [&'a [Half; 3]; 4],
    /// The pixel's alpha, the fog's, the shade's, and none; 5 bits each.
    alphas: &'a [Half; 4],
    /// The picture's coverage, less one.
    coverage: &'a Half,
}

impl Sources<'_> {
    /// One cycle of the blender. `parts`: what comes out is not over 32, but over what the two
    /// parts are together.
    #[inline(always)]
    fn mix(&self, mix: &Mix, parts: bool, out: &mut [Half; 3]) {
        let (p, m) = (self.colors[mix.p & 3], self.colors[mix.m & 3]);
        let a = &self.alphas[mix.a & 3];
        // The one is what the other leaves of 32, so there is no difference.
        if mix.b == 0 {
            return cross(p, m, a, out);
        }
        self.mix_apart(mix, parts, out);
    }

    #[inline(never)]
    fn mix_apart(&self, mix: &Mix, parts: bool, out: &mut [Half; 3]) {
        let mut a = self.alphas[mix.a];
        let mut b = [if mix.b == 2 { 31 } else { 0 }; LANES];
        if mix.b == 1 {
            for n in 0..LANES {
                b[n] = self.coverage[n] << 2 | 3;
                // Coverage has eighths alone.
                a[n] &= 0x1C;
            }
        }
        let over: Lane =
            std::array::from_fn(|n| OVER[((a[n] >> 2) + (b[n] >> 2) + 1) as usize & 0x1F]);
        for (part, out) in out.iter_mut().enumerate() {
            let (p, m) = (&self.colors[mix.p][part], &self.colors[mix.m][part]);
            for n in 0..LANES {
                let sum = p[n] * a[n] + m[n] * (b[n] + 1);
                out[n] = if parts {
                    (((sum as i32 >> 2) * over[n]) >> 18).min(0xFF) as i16
                } else {
                    sum >> 5 & 0xFF
                };
            }
        }
    }
}

/// From `m` to `p` by `a` 32nds.
#[inline(never)]
fn cross(p: &[Half; 3], m: &[Half; 3], a: &Half, out: &mut [Half; 3]) {
    for part in 0..3 {
        for n in 0..LANES {
            out[part][n] = (p[part][n] * a[n] + m[part][n] * (32 - a[n])) >> 5;
        }
    }
}
