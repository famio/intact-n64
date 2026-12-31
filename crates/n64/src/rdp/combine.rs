//! The color combiner: `(a - b) * c + d` for red, green, blue and alpha, once or twice over.

use intact_state::{Layout, Reader, Snapshot, StateError, snapshot};

use super::modes::Cycle;
use super::{Color, Colors, Half, LANES, Lane};

/// The inputs, four parts each, in one table.
const COMBINED: usize = 0;
const TEXEL0: usize = 1;
const TEXEL1: usize = 2;
const PRIMITIVE: usize = 3;
const SHADE: usize = 4;
const ENVIRONMENT: usize = 5;
const ONE: usize = 6;
const ZERO: usize = 7;
const NOISE: usize = 8;
const CENTER: usize = 9;
const SCALE: usize = 10;
/// K4, K5, the level's fraction and the primitive's, each in one of the four parts.
const SINGLES: usize = 11;
/// What the first cycle made, with its sign as `c` takes it.
const FACTOR: usize = 12;
/// The next pixel's first texel.
const NEXT: usize = 13;
const INPUTS: usize = 14;

const K4: usize = SINGLES * 4;
const K5: usize = SINGLES * 4 + 1;
const LEVEL: usize = SINGLES * 4 + 2;
const PRIMITIVE_LEVEL: usize = SINGLES * 4 + 3;

/// The four inputs of each part, by their places in the table.
type Cycles = [[usize; 4]; 4];

/// The table of the inputs, up to a power of two. In states it has 32 bits for each.
#[derive(Clone)]
struct Inputs([Half; TABLE]);
const TABLE: usize = (INPUTS * 4).next_power_of_two();

impl Snapshot for Inputs {
    fn layout(out: &mut String) {
        <[Lane; INPUTS * 4]>::layout(out);
    }

    fn save_to(&self, out: &mut Vec<u8>) {
        let inputs: [Lane; INPUTS * 4] = std::array::from_fn(|at| self.0[at].map(i32::from));
        inputs.save_to(out);
    }

    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let mut inputs = [[0; LANES]; INPUTS * 4];
        inputs.load_from(r, from)?;
        for (to, from) in self.0.iter_mut().zip(inputs) {
            *to = from.map(|value| value as i16);
        }
        Ok(())
    }
}

#[derive(Clone)]
pub struct Combiner {
    inputs: Inputs,
    /// The command that set both cycles', and what it says.
    word: u64,
    set: [Cycles; 2],
    /// And as they go; one cycle takes the second's.
    steps: usize,
    /// What the last pixel came to, where the first cycle asks for it.
    last: [i32; 4],
    cycles: [Cycles; 2],
    /// Which inputs matter.
    pub uses: Uses,
    /// Of the color key, for red, green and blue.
    width: [i32; 3],
}
snapshot!(Combiner {
    inputs: Inputs,
    word: u64,
    last: [i32; 4],
    width: [i32; 3],
} skip { set, steps, cycles, uses });

#[derive(Clone, Copy, Default)]
pub struct Uses {
    pub texel0: bool,
    pub texel1: bool,
    pub next: bool,
    pub noise: bool,
    pub level: bool,
    /// What the pixel before came to.
    pub last: bool,
}

/// Nine bits as `a`, `b` and `d` take them: the topmost quarter is below 0.
#[inline(always)]
fn wide(value: i16) -> i16 {
    (value.wrapping_add(0x80) & 0x1FF) - 0x80
}

impl Combiner {
    pub fn new() -> Self {
        let mut inputs = [[0; LANES]; TABLE];
        inputs[ONE * 4..][..4].fill([0x100; LANES]);
        let mut new = Self {
            inputs: Inputs(inputs),
            word: 0,
            set: [[[ZERO * 4; 4]; 4]; 2],
            steps: 1,
            last: [0; 4],
            cycles: [[[ZERO * 4; 4]; 4]; 2],
            uses: Uses::default(),
            width: [0; 3],
        };
        new.set(0);
        new.choose(Cycle::One);
        new
    }

    pub fn set(&mut self, word: u64) {
        self.word = word;
        let bits = |at: u32, bits: u32| (word >> at) as usize & ((1 << bits) - 1);
        let color = |a: u32, b: u32, c: u32, d: u32| {
            let a = [0, 1, 2, 3, 4, 5, ONE, NOISE, ZERO][bits(a, 4).min(8)];
            let b = [0, 1, 2, 3, 4, 5, CENTER, SINGLES, ZERO][bits(b, 4).min(8)];
            let d = [0, 1, 2, 3, 4, 5, ONE, ZERO][bits(d, 3)];
            let c = bits(c, 5);
            std::array::from_fn::<_, 3, _>(|part| {
                let c = match c {
                    0 => FACTOR * 4 + part,
                    1..6 => c * 4 + part,
                    6 => SCALE * 4 + part,
                    7 => FACTOR * 4 + 3,
                    8..13 => (c - 7) * 4 + 3,
                    13 => LEVEL,
                    14 => PRIMITIVE_LEVEL,
                    15 => K5,
                    _ => ZERO * 4,
                };
                let b = if b == SINGLES { K4 } else { b * 4 + part };
                [a * 4 + part, b, c, d * 4 + part]
            })
        };
        let alpha = |a: u32, b: u32, c: u32, d: u32| {
            let plain = |at| [0, 1, 2, 3, 4, 5, ONE, ZERO][bits(at, 3)] * 4 + 3;
            let c = match bits(c, 3) {
                0 => LEVEL,
                6 => PRIMITIVE_LEVEL,
                7 => ZERO * 4,
                c => c * 4 + 3,
            };
            [plain(a), plain(b), c, plain(d)]
        };
        let cycle = |[r, g, b]: [[usize; 4]; 3], a| [r, g, b, a];
        self.set = [
            cycle(color(52, 28, 47, 15), alpha(44, 12, 41, 9)),
            cycle(color(37, 24, 32, 6), alpha(21, 3, 18, 0)),
        ];
    }

    /// Works out again what a state leaves out.
    pub fn loaded(&mut self, cycle: Cycle) {
        self.set(self.word);
        self.choose(cycle);
    }

    /// Whether a state left its numbers where sums of them have room.
    pub fn sane(&self) -> bool {
        // A texel twice from YUV is the furthest there is.
        self.inputs.0.iter().flatten().all(|input| (-0x1000..0x1000).contains(input))
            && self.last.iter().all(|&part| part == part as i16 as i32)
            && self.width.iter().all(|width| (0..0x1000).contains(width))
    }

    /// Takes the inputs for the cycles there are to be.
    pub fn choose(&mut self, cycle: Cycle) {
        let [first, second] = self.set;
        (self.steps, self.cycles) =
            if cycle == Cycle::Two { (2, [first, second]) } else { (1, [second, second]) };
        if self.steps == 2 {
            // By the second cycle the textures have moved on: the second one is in the first's
            // place, and the next pixel's first one in the second's.
            for input in self.cycles[1].iter_mut().flatten() {
                *input = match *input / 4 {
                    TEXEL0 => *input + 4,
                    TEXEL1 => *input + (NEXT - TEXEL1) * 4,
                    _ => *input,
                };
            }
        } else {
            // There is time for one texture only.
            for input in self.cycles.iter_mut().flatten().flatten() {
                if *input / 4 == TEXEL1 {
                    *input += (NEXT - TEXEL1) * 4;
                }
            }
        }
        // `(a - a) * c` and `(a - b) * 0` need none of theirs.
        for [a, b, c, _] in self.cycles.iter_mut().flatten() {
            if a == b || *c == ZERO * 4 {
                (*a, *b, *c) = (ZERO * 4, ZERO * 4, ZERO * 4);
            }
        }
        let has = |input: usize| self.cycles.iter().flatten().flatten().any(|&at| at / 4 == input);
        self.uses = Uses {
            texel0: has(TEXEL0),
            texel1: has(TEXEL1),
            next: has(NEXT),
            noise: has(NOISE),
            last: self.cycles[0]
                .iter()
                .flatten()
                .any(|&at| matches!(at / 4, COMBINED | FACTOR)),
            level: self.cycles.iter().flatten().flatten().any(|&at| at == LEVEL),
        };
    }

    fn fill(&mut self, input: usize, color: Color) {
        for (lane, value) in self.inputs.0[input * 4..][..4].iter_mut().zip(color) {
            *lane = [value as i16; LANES];
        }
    }

    pub fn primitive(&mut self, color: Color, level: i32) {
        self.fill(PRIMITIVE, color);
        self.inputs.0[PRIMITIVE_LEVEL] = [level as i16; LANES];
    }

    pub fn environment(&mut self, color: Color) {
        self.fill(ENVIRONMENT, color);
    }

    pub fn convert(&mut self, k4: i32, k5: i32) {
        self.inputs.0[K4] = [wide(k4 as i16); LANES];
        self.inputs.0[K5] = [k5 as i16; LANES];
    }

    pub fn key(&mut self, part: usize, center: i32, scale: i32, width: i32) {
        self.inputs.0[CENTER * 4 + part] = [center as i16; LANES];
        self.inputs.0[SCALE * 4 + part] = [scale as i16; LANES];
        self.width[part] = width;
    }

    pub fn shade(&mut self) -> &mut Colors {
        (&mut self.inputs.0[SHADE * 4..][..4]).try_into().unwrap()
    }

    /// The first texel, the second, or the next pixel's first.
    pub fn texel(&mut self, which: usize) -> &mut Colors {
        let input = [TEXEL0, TEXEL1, NEXT][which];
        (&mut self.inputs.0[input * 4..][..4]).try_into().unwrap()
    }

    pub fn textured(&self) -> bool {
        self.uses.texel0 || self.uses.texel1 || self.uses.next
    }

    /// Whether every pixel comes to black, by what is set alone.
    pub fn is_black(&self) -> bool {
        let mut before = false;
        for parts in &self.cycles[..self.steps] {
            let none = |at: usize| match at / 4 {
                COMBINED | FACTOR => before && at % 4 < 3,
                PRIMITIVE | ENVIRONMENT | ZERO => self.inputs.0[at][0] == 0,
                _ => false,
            };
            let black = |&[a, b, c, d]: &[usize; 4]| none(d) && (none(c) || none(a) && none(b));
            before = parts[..3].iter().all(black);
        }
        before
    }

    /// All of it for a scene: the inputs' places in the table, a byte each, how many cycles, with
    /// 0x100 if the first asks for what came before, and what of the table is the same for every
    /// pixel.
    pub fn words(&self) -> [u32; 17] {
        let mut out = [0; 17];
        for (word, places) in out.iter_mut().zip(self.cycles.iter().flatten()) {
            *word = u32::from_le_bytes(places.map(|at| at as u8));
        }
        let one = |at: usize| self.inputs.0[at][0] as u32;
        let four = |input: usize| (0..4).fold(0, |all, n| all | one(input * 4 + n) << (n * 8));
        out[8] = self.steps as u32 | (self.uses.last as u32) << 8;
        out[9..13].copy_from_slice(&[PRIMITIVE, ENVIRONMENT, CENTER, SCALE].map(four));
        out[13..16].copy_from_slice(&[K4, K5, PRIMITIVE_LEVEL].map(one));
        out[16] = (0..3).fold(0, |all, n| all | (self.width[n].clamp(0, 0x100) as u32) << (n * 9));
        out
    }

    pub fn noise(&mut self, noise: &Half) {
        self.inputs.0[NOISE * 4..][..4].fill(*noise);
    }

    pub fn level(&mut self) -> &mut Half {
        &mut self.inputs.0[LEVEL]
    }

    /// The pixels' colors.
    #[inline(always)]
    pub fn run(&mut self, key: bool, out: &mut Colors) {
        if self.uses.last {
            self.one_by_one(out);
        } else {
            self.steps(out);
        }
        for lane in out.iter_mut() {
            for value in lane {
                *value = wide(*value).clamp(0, 0xFF);
            }
        }
        if key {
            self.key_out(out);
        }
    }

    #[inline(always)]
    fn steps(&mut self, out: &mut Colors) {
        for step in 0..self.steps {
            cycle(&self.inputs.0, &self.cycles[step], out);
            if step + 1 < self.steps {
                for part in 0..4 {
                    for n in 0..LANES {
                        self.combined(part, n, out[part][n]);
                    }
                }
            }
        }
    }

    /// The first cycle's combined color is what the pixel before came to.
    #[cold]
    fn one_by_one(&mut self, out: &mut Colors) {
        for n in 0..LANES {
            for part in 0..4 {
                self.combined(part, n, self.last[part] as i16);
            }
            let mut colors = [[0; LANES]; 4];
            self.steps(&mut colors);
            for part in 0..4 {
                self.last[part] = colors[part][n] as i32;
                out[part][n] = colors[part][n];
            }
        }
    }

    #[inline(always)]
    fn combined(&mut self, part: usize, n: usize, value: i16) {
        self.inputs.0[COMBINED * 4 + part][n] = wide(value);
        // `c` has a plain sign.
        self.inputs.0[FACTOR * 4 + part][n] = value << 7 >> 7;
    }

    /// Makes alpha of how near the color is to the key's. That the color itself is `a` then is a
    /// guess.
    #[cold]
    fn key_out(&self, out: &mut Colors) {
        let step = &self.cycles[self.steps - 1];
        for n in 0..LANES {
            let mut alpha = 0xFF;
            for part in 0..3 {
                let [a, b, c, d] = step[part].map(|at| self.inputs.0[at][n] as i32);
                let far = ((a - b) * c + (d << 8)).abs();
                if self.width[part] <= 0xFF {
                    alpha = alpha.min((self.width[part] - far).clamp(0, 0xFF));
                }
                out[part][n] = a.clamp(0, 0xFF) as i16;
            }
            out[3][n] = alpha as i16;
        }
    }
}

/// One cycle. Nine bits times nine come to more than 16 on the way only.
#[inline(never)]
fn cycle(inputs: &[Half; TABLE], places: &[[usize; 4]; 4], out: &mut Colors) {
    for (out, places) in out.iter_mut().zip(places) {
        let [a, b, c, d] = places.map(|at| &inputs[at % TABLE]);
        for n in 0..LANES {
            let product = (a[n] - b[n]) as i32 * c[n] as i32;
            out[n] = ((product + ((d[n] as i32) << 8) + 0x80) >> 8) as i16;
        }
    }
}
