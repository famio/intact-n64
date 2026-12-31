//! What the video interface does to a line of the picture on its way to the TV: it finishes the
//! edges the RDP left half done, and takes the dither back out. As US patents 5742277 and 5699079
//! have it.

use crate::rdram::Rdram;

/// The control register's bits.
pub const GAMMA: u32 = 1 << 3;
const DIVOT: u32 = 1 << 4;
const UNDITHER: u32 = 1 << 16;

/// Red, green, blue, and how much of the pixel its surface covers, in eighths less one. Colors
/// of 5 bits are the high ones.
pub type Pixel = [u8; 4];
const FULL: u8 = 7;
/// Copies of the first and last pixel past either end, for the pixels that look there.
const PAD: usize = 2;
/// Pixels the filters take at once; there are as many copies more at the end, for the last of them
/// to be whole.
const GROUP: usize = 8;

#[derive(Clone, Copy, PartialEq)]
pub struct Filters {
    edges: bool,
    divot: bool,
    undither: bool,
}

impl Filters {
    pub fn of(control: u32) -> Self {
        let mode = control >> 8 & 3;
        Self {
            edges: mode < 2,
            divot: mode < 2 && control & DIVOT != 0,
            // Only pixels of 16 bits have lost anything, and only this mode reads enough lines.
            undither: mode == 0 && control & UNDITHER != 0 && control & 3 == 2,
        }
    }
}

/// Fills in the low bits of colors of 5, so that the brightest is as bright as can be.
pub fn widen(row: &mut [Pixel]) {
    for part in row.as_flattened_mut() {
        // None is above 248.
        *part += *part >> 5;
    }
}

/// The register's gamma: a square root. It also has noise to go with it, which hides the steps
/// this makes in the dark; that is left out, as it is no more than one part of 128.
pub fn gamma() -> [u8; 256] {
    std::array::from_fn(|value| (value as f32 * 255.0).sqrt().round() as u8)
}

/// A row twice as wide: each pixel, and the mean of it and the next; `row` has one more.
#[inline(never)]
pub fn double(row: &[Pixel], out: &mut [Pixel]) {
    for ((two, from), to) in out.as_chunks_mut::<2>().0.iter_mut().zip(row).zip(&row[1..]) {
        let [from, to] = [*from, *to].map(|pixel| u32::from_le_bytes(pixel) | 0xFF << 24);
        // Of all four bytes at once, rounded up.
        let mean = (from | to) - ((from ^ to) >> 1 & 0x7F7F_7F7F);
        *two = [from, mean].map(u32::to_le_bytes);
    }
}

/// The color `part` of 32 on the way from one to the other.
#[inline(always)]
pub fn between(from: Pixel, to: Pixel, part: u16) -> Pixel {
    // Two parts at a time, 16 bits apart.
    let [from, to] = [from, to].map(u32::from_le_bytes);
    let mix = |shift: u32| {
        let part_of = |pixel: u32, of: u16| (pixel >> shift & 0xFF_00FF) * of as u32;
        ((part_of(from, 32 - part) + part_of(to, part) + 0x10_0010) >> 5 & 0xFF_00FF) << shift
    };
    (mix(0) | mix(8)).to_le_bytes()
}

/// The lines of the picture in memory.
#[derive(Clone)]
pub struct Lines<'a> {
    pub ram: &'a Rdram,
    pub origin: usize,
    /// Bytes from one line to the next, of whichever field.
    pub stride: usize,
    /// How many fields have the lines by turns.
    pub fields: usize,
    pub width: usize,
    /// Of a field.
    pub height: usize,
    /// 32 bits a pixel.
    pub deep: bool,
    pub filters: Filters,
}

impl Lines<'_> {
    /// A line as it is in memory, but the nearest for one above or below the picture.
    fn read(&self, field: usize, line: isize, row: &mut Vec<Pixel>) {
        let line = line.clamp(0, self.height as isize - 1) as usize;
        let start = self.origin + (line * self.fields + field) * self.stride;
        row.clear();
        row.resize(PAD, [0; 4]);
        if self.deep {
            row.extend((0..self.width).map(|x| {
                let (high, low) = (start + x * 4, start + x * 4 + 2);
                let ([r, g], [b, a]) =
                    (self.ram.seen(high).0.to_be_bytes(), self.ram.seen(low).0.to_be_bytes());
                [r, g, b, a >> 5]
            }));
        } else {
            for x in (0..self.width).step_by(8) {
                let (values, hidden) = self.ram.seen_all(start + x * 2);
                let pixels: [Pixel; 8] = std::array::from_fn(|n| {
                    let part = |shift: u32| (values[n] >> shift) as u8 & 0xF8;
                    [part(8), part(3), (values[n] << 2) as u8 & 0xF8,
                        (values[n] as u8 & 1) << 2 | hidden[n]]
                });
                row.extend_from_slice(&pixels[..(self.width - x).min(8)]);
            }
        }
        let (first, last) = (row[PAD], row[self.width + PAD - 1]);
        row[..PAD].fill(first);
        row.extend([last; PAD + GROUP]);
    }
}

/// The filters at work, with the lines they have at hand.
#[derive(Clone)]
pub struct Smoother<'a> {
    lines: Lines<'a>,
    /// The line last smoothed and those above and below it, as they are in memory.
    raw: [Vec<Pixel>; 3],
    at: Option<(usize, usize)>,
    wide: Vec<Pixel>,
}

impl<'a> Smoother<'a> {
    pub fn new(lines: Lines<'a>) -> Self {
        Self { lines, raw: Default::default(), at: None, wide: Vec::new() }
    }

    /// Puts a line of a field in `out`.
    pub fn line(&mut self, field: usize, line: usize, out: &mut Vec<Pixel>) {
        let Self { lines, raw, at, wide } = self;
        let Filters { edges, divot, undither } = lines.filters;
        out.clear();
        if !edges {
            lines.read(field, line as isize, wide);
            out.extend_from_slice(&wide[PAD..][..lines.width]);
            return;
        }
        if line > 0 && *at == Some((field, line - 1)) {
            raw.rotate_left(1);
            lines.read(field, line as isize + 1, &mut raw[2]);
        } else if *at != Some((field, line)) {
            for (row, by) in raw.iter_mut().zip(-1..) {
                lines.read(field, line as isize + by, row);
            }
        }
        *at = Some((field, line));

        let [above, here, below] = raw;
        wide.clone_from(here);
        if undither {
            restore(above, here, below, wide);
        }
        let mut partial = false;
        for x in (PAD..PAD + lines.width).step_by(GROUP) {
            let pixels = &here[x..x + GROUP];
            if pixels.iter().fold(FULL, |all, pixel| all & pixel[3]) != FULL {
                partial = true;
                let rows = [&*above, here, below].map(|row| row[x - 2..].first_chunk().unwrap());
                finish(rows, wide[x..].first_chunk_mut().unwrap());
            }
        }
        if !divot || !partial {
            out.extend_from_slice(&wide[PAD..][..lines.width]);
            return;
        }
        (wide[PAD - 1], wide[PAD + lines.width]) = (wide[PAD], wide[PAD + lines.width - 1]);
        out.resize(lines.width.next_multiple_of(GROUP), [0; 4]);
        for (x, out) in (PAD..).step_by(GROUP).zip(out.as_chunks_mut().0) {
            fill(wide[x - 1..].first_chunk().unwrap(), out);
        }
        out.truncate(lines.width);
    }
}

/// Takes out the odd one of three: pixels beside an edge that stand out from both neighbors.
/// `row` begins with the neighbor.
#[inline(never)]
fn fill(row: &[Pixel; GROUP + 2], out: &mut [Pixel; GROUP]) {
    let bytes = row.as_flattened();
    for (n, out) in out.as_flattened_mut().iter_mut().enumerate() {
        let [left, pixel, right] = [bytes[n], bytes[n + 4], bytes[n + 8]];
        *out = left.min(right).max(left.max(right).min(pixel));
    }
    for (n, out) in out.iter_mut().enumerate() {
        let [left, pixel, right] = [row[n], row[n + 1], row[n + 2]].map(u32::from_le_bytes);
        let whole = left & pixel & right & COVERAGE == COVERAGE;
        let middle = u32::from_le_bytes(*out) & !COVERAGE | pixel & COVERAGE;
        *out = (if whole { pixel } else { middle }).to_le_bytes();
    }
}

/// A pixel's coverage as it lies in all four bytes: the last.
const COVERAGE: u32 = (FULL as u32) << 24;

/// Pixels that their surface covers in part, over what seems to be behind: the brightest and the
/// darkest color around, but for one each that may be a stray, less the pixel's own. Around are
/// the black squares around a black one: about as far away all six. Each row of `rows` begins two
/// pixels to the left; `out` keeps those that are covered whole.
#[inline(never)]
fn finish([above, here, below]: [&[Pixel; GROUP + 4]; 3], out: &mut [Pixel; GROUP]) {
    let own: &[Pixel; GROUP] = here[2..].first_chunk().unwrap();
    let ([mut high, mut second_high], [mut low, mut second_low]) = ([*own; 2], [*own; 2]);
    for (row, by) in [(above, 1), (above, 3), (here, 0), (here, 4), (below, 1), (below, 3)] {
        let near: &[Pixel; GROUP] = row[by..].first_chunk().unwrap();
        // One that is an edge itself has no say.
        let mut value = [[0; 4]; GROUP];
        for n in 0..GROUP {
            let [near, own] = [near[n], own[n]].map(u32::from_le_bytes);
            value[n] = (if near >> 24 == FULL as u32 { near } else { own }).to_le_bytes();
        }
        let value = value.as_flattened();
        let (high, second_high) = (high.as_flattened_mut(), second_high.as_flattened_mut());
        let (low, second_low) = (low.as_flattened_mut(), second_low.as_flattened_mut());
        for n in 0..GROUP * 4 {
            second_high[n] = second_high[n].max(value[n].min(high[n]));
            high[n] = high[n].max(value[n]);
            second_low[n] = second_low[n].min(value[n].max(low[n]));
            low[n] = low[n].min(value[n]);
        }
    }
    let mut missing = [[0; 4]; GROUP];
    for n in 0..GROUP {
        // For the coverage itself nothing changes.
        missing[n] = ((FULL - own[n][3]) as u32 * 0x01_0101).to_le_bytes();
    }
    let (own, missing) = (own.as_flattened(), missing.as_flattened());
    let (high, low) = (second_high.as_flattened(), second_low.as_flattened());
    for (n, out) in out.as_flattened_mut().iter_mut().enumerate() {
        let own = own[n] as i16;
        let away = high[n] as i16 + low[n] as i16 - 2 * own;
        let mixed = own + ((away * missing[n] as i16 + 4) >> 3);
        *out = if missing[n] == 0 { *out } else { mixed.clamp(0, 255) as u8 };
    }
}

/// Gives colors of 5 bits their lower three back: of an even color dithered, as many of the
/// eight pixels around are a step above or below as it is parts of 8 away. `out` starts out as
/// `here`.
fn restore(above: &[Pixel], here: &[Pixel], below: &[Pixel], out: &mut [Pixel]) {
    let length = here.len() - 2;
    let around = [
        &above[..length], &above[1..], &above[2..], &here[..length], &here[2..], &below[..length],
        &below[1..], &below[2..],
    ];
    let own = here[1..=length].as_flattened();
    let out = out[1..=length].as_flattened_mut();
    for row in around {
        for ((out, own), near) in out.iter_mut().zip(own).zip(row.as_flattened()) {
            *out = out.wrapping_add((near > own) as u8).wrapping_sub((near < own) as u8);
        }
    }
    // Not how much is covered.
    for (out, own) in out.as_chunks_mut::<4>().0.iter_mut().zip(own.as_chunks::<4>().0) {
        out[3] = own[3];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn picture(rows: &[&[(u8, u8)]], control: u32) -> Vec<Vec<u8>> {
        let mut ram = Rdram::new();
        let width = rows[0].len();
        for (y, row) in rows.iter().enumerate() {
            for (x, &(level, coverage)) in row.iter().enumerate() {
                let color = level as u16 * (1 << 11 | 1 << 6 | 1 << 1);
                ram.draw(0x1000 + (y * width + x) * 2, color | coverage as u16 >> 2, coverage & 3);
            }
        }
        let mut smoother = Smoother::new(Lines {
            ram: &ram,
            origin: 0x1000,
            stride: width * 2,
            fields: 1,
            width,
            height: rows.len(),
            deep: false,
            filters: Filters::of(control | 2),
        });
        let mut out = Vec::new();
        let line = |y| {
            smoother.line(0, y, &mut out);
            assert!(out.iter().all(|&[r, g, b, _]| r == g && g == b));
            out.iter().map(|pixel| pixel[0]).collect()
        };
        (0..rows.len()).map(line).collect()
    }

    /// An edge between a bright surface and a dark one behind.
    #[test]
    fn edges() {
        let (on, off) = ((30, 7), (10, 7));
        // Half covered by the bright one.
        let rows: [&[_]; 3] = [&[on, on, on, off, off, off], &[on, on, (30, 3), off, off, off],
            &[on, on, off, off, off, off]];
        assert_eq!(picture(&rows, 0)[1], [240, 240, 160, 80, 80, 80]);
        // Not in the modes without.
        assert_eq!(picture(&rows, 2 << 8)[1], [240, 240, 240, 80, 80, 80]);
        // A single other color around is a stray.
        let rows: [&[_]; 3] = [&[on; 5], &[on, on, (30, 3), on, off], &[on; 5]];
        assert_eq!(picture(&rows, 0)[1][2], 240);
        // Nothing around counts that is an edge itself.
        let rows: [&[_]; 3] = [&[(0, 3); 5], &[off, off, (30, 3), off, off], &[(0, 3); 5]];
        assert_eq!(picture(&rows, 0)[1][2], 160);
    }

    #[test]
    fn divots() {
        let (on, off) = ((30, 7), (10, 7));
        let rows: [&[_]; 3] = [&[on; 5], &[on, on, (10, 6), on, on], &[on; 5]];
        assert_eq!(picture(&rows, 0)[1][2], 100);
        assert_eq!(picture(&rows, DIVOT)[1], [240; 5]);
        // A dot of a texture stays.
        let rows: [&[_]; 1] = [&[on, on, off, on, on]];
        assert_eq!(picture(&rows, DIVOT)[0], [240, 240, 80, 240, 240]);
    }

    /// An even color comes out even, and between the steps.
    #[test]
    fn dither() {
        let level = |x: usize, y: usize| ([[0, 6, 1], [7, 3, 5], [2, 4, 8]][y % 3][x % 3], 7);
        let rows: [[(u8, u8); 9]; 9] = std::array::from_fn(|y| {
            std::array::from_fn(|x| (10 + (level(x, y).0 < 4) as u8, 7))
        });
        let rows: Vec<&[_]> = rows.iter().map(|row| &row[..]).collect();
        let out = picture(&rows, UNDITHER);
        for row in &out[1..8] {
            assert!(row[1..8].iter().all(|&value| value == 84 || value == 83), "{row:?}");
        }
        assert_eq!(picture(&rows, 0)[0], [88, 80, 88, 88, 80, 88, 88, 80, 88]);
        // The brightest stays that, and so does the darkest.
        let mut row = [[0, 8, 248, 7]];
        widen(&mut row);
        assert_eq!(row, [[0, 8, 255, 7]]);
        assert_eq!([0, 64, 255].map(|value| gamma()[value]), [0, 128, 255]);
    }
}
