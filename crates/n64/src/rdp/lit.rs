//! How far the pictures are lit: many games leave black around theirs, by a scissor of a few
//! pixels less than the picture, which a TV hid. Nothing says so, but the RDP is told all that is
//! drawn. What counts is where anything but black was drawn and not what color it came to, or a
//! dark scene would seem to have edges.

use super::modes::Cycle;
use super::{Rdp, edges::Line};
use crate::rdram::{Rdram, SIZE};
use crate::vi::Scan;

/// Pictures that are kept in mind: the two or three a game turns between, and what it draws
/// besides them.
const PICTURES: usize = 8;

/// The first and last pixel of a line that may be lit: all between two that are.
type Row = (i32, i32);
const DARK: Row = (i32::MAX, i32::MIN);

fn both(one: Row, other: Row) -> Row {
    (one.0.min(other.0), one.1.max(other.1))
}

/// What a primitive leaves.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Ink {
    /// Black, whatever was there.
    Black,
    Color,
}

#[derive(Clone)]
struct Picture {
    at: usize,
    /// Bytes from one line to the next, and in a pixel.
    stride: usize,
    bytes: usize,
    /// From the first line on, those that were drawn on.
    rows: Vec<Option<Row>>,
}

impl Picture {
    fn overlaps(&self, from: usize, to: usize) -> bool {
        from < self.at + self.rows.len() * self.stride && self.at < to
    }

    /// The lines that have any of the bytes from `from` to `to`.
    fn lines(&self, from: usize, to: usize) -> std::ops::Range<usize> {
        let end = to.saturating_sub(self.at).div_ceil(self.stride).min(self.rows.len());
        from.saturating_sub(self.at) / self.stride..end
    }

    fn row(&self, y: usize, ram: &Rdram) -> Row {
        let at = self.at + y * self.stride;
        match self.rows.get(y) {
            Some(Some(row)) if ram.is_watched(at, at + self.stride) => *row,
            _ => read(ram, at, self.stride / self.bytes, self.bytes),
        }
    }

    /// Goes by what something else than the RDP wrote on line `y`. One written all over is as the
    /// memory has it; else what it had stays, and what is lit there now comes to it.
    fn written(&mut self, y: usize, ram: &Rdram) {
        let Some(Some(mut row)) = self.rows.get(y).copied() else { return };
        let (from, to) = (self.at + y * self.stride, self.at + (y + 1) * self.stride);
        let mut all = true;
        for block in (from & !63..to).step_by(64) {
            if ram.is_written(block) {
                let (first, end) = (block.max(from), (block + 64).min(to));
                let (left, right) = read(ram, first, (end - first) / self.bytes, self.bytes);
                if left <= right {
                    let by = ((first - from) / self.bytes) as i32;
                    row = both(row, (left + by, right + by));
                }
            } else {
                all = false;
            }
        }
        self.rows[y] = (!all).then_some(row);
    }
}

/// What of `pixels` pixels in memory is lit; all, where drawing is put off still.
fn read(ram: &Rdram, at: usize, pixels: usize, bytes: usize) -> Row {
    if at + pixels * bytes > SIZE {
        return DARK;
    }
    if ram.is_owed(at, pixels * bytes) {
        return (0, pixels as i32 - 1);
    }
    let lit = |&n: &usize| match bytes {
        2 => u16::from_be_bytes(ram.peek(at + n * 2)) > 1,
        _ => u32::from_be_bytes(ram.peek(at + n * 4)) > 0xFF,
    };
    let first = (0..pixels).find(lit);
    first.map_or(DARK, |first| (first as i32, (0..pixels).rfind(lit).unwrap() as i32))
}

/// Nothing of it is in a state: it is read out of the memory again.
#[derive(Clone, Default)]
pub struct Lit {
    /// The one drawn on last is the last.
    pictures: Vec<Picture>,
}

impl Lit {
    /// Goes by what something else than the RDP wrote on the pictures.
    fn catch_up(&mut self, ram: &mut Rdram) {
        for page in ram.touched() {
            for picture in &mut self.pictures {
                picture.lines(page.start, page.end).for_each(|y| picture.written(y, ram));
            }
        }
        ram.forget_written();
    }

    /// Turns to a picture that is about to be drawn on.
    pub(super) fn begin(&mut self, at: usize, stride: usize, bytes: usize, ram: &mut Rdram) {
        self.catch_up(ram);
        let same = |picture: &Picture| {
            (picture.at, picture.stride, picture.bytes) == (at, stride, bytes)
        };
        if self.pictures.last().is_some_and(same) {
            return;
        }
        let picture = match self.pictures.iter().position(same) {
            Some(n) => self.pictures.remove(n),
            None => Picture { at, stride, bytes, rows: Vec::new() },
        };
        if self.pictures.len() >= PICTURES {
            self.pictures.remove(0);
        }
        self.pictures.push(picture);
    }

    /// Notes a line of a primitive on that picture, before it is drawn.
    #[inline]
    pub(super) fn line(&mut self, y: i32, left: i32, right: i32, ink: Ink, ram: &mut Rdram) {
        // Most of what is drawn is within what is lit.
        if ink == Ink::Color
            && let Some(picture) = self.pictures.last()
            && let Some(Some(row)) = picture.rows.get(y as usize)
            && row.0 <= left
            && right <= row.1
        {
            return;
        }
        let Some(mut picture) = self.pictures.pop() else { return };
        let (y, width) = (y as usize, (picture.stride / picture.bytes) as i32);
        // What goes past the line's end is on the next ones.
        let over = (right / width) as usize;
        let rows = y + 1 + over;
        if picture.rows.len() < rows {
            picture.rows.resize(rows, None);
            let end = picture.at + rows * picture.stride;
            self.pictures.retain(|other| !other.overlaps(picture.at, end));
        }
        let mut row = picture.row(y, ram);
        // From now on what else writes there is noted, whatever comes of this primitive.
        ram.watch(picture.at + y * picture.stride, picture.at + rows * picture.stride);
        match ink {
            Ink::Color => {
                row = both(row, (left.min(width - 1), right.min(width - 1)));
                picture.rows[y + 1..rows].fill(Some((0, width - 1)));
            }
            Ink::Black => {
                if left <= row.0 {
                    row.0 = row.0.max(right.saturating_add(1));
                }
                if right >= row.1 {
                    row.1 = row.1.min(left - 1);
                }
                if row.0 > row.1 {
                    row = DARK;
                }
            }
        }
        picture.rows[y] = Some(row);
        self.pictures.push(picture);
    }

    /// Whether any picture has some of the memory from `at` to `end`.
    pub(super) fn has(&self, at: usize, end: usize) -> bool {
        self.pictures.iter().any(|picture| picture.overlaps(at, end))
    }

    /// Counts the lines there as lit that the RDP draws on as another kind of image.
    #[cold]
    pub(super) fn spoil(&mut self, from: usize, to: usize) {
        for picture in &mut self.pictures {
            let all = (0, (picture.stride / picture.bytes) as i32 - 1);
            let lines = picture.lines(from, to);
            if !lines.is_empty() {
                picture.rows[lines].fill(Some(all));
            }
        }
    }

    /// How many of the `size` pixels that the TV shows of `scan` are black from each edge on:
    /// left, top, right and bottom. All of them, each way, if nothing is lit.
    pub fn dark(&mut self, scan: &Scan, size: (usize, usize), ram: &mut Rdram) -> [usize; 4] {
        self.catch_up(ram);
        let Scan { origin, stride, bytes, from, size: seen, .. } = *scan;
        let width = stride / bytes;
        let picture = self.pictures.iter().rev().find(|picture| {
            (picture.stride, picture.bytes) == (stride, bytes)
                && picture.at <= origin
                && picture.overlaps(origin, origin + 1)
        });
        let row = |y: usize| match picture {
            Some(picture) => picture.row(y, ram),
            None => read(ram, origin + y * stride, width, bytes),
        };
        // Where in the picture that was drawn the one shown begins.
        let begins = picture.map_or(0, |picture| origin - picture.at);
        let (down, right) = (begins / stride, (begins % stride / bytes) as i32);
        let first = from[0] as i32;
        let last = (from[0] + seen[0]).ceil() as i32 - 1;
        let within = |(left, right): Row| {
            let row = (left.max(first), right.min(last));
            if row.0 <= row.1 { row } else { DARK }
        };
        let (mut lit, mut rows) = (DARK, DARK);
        for y in from[1] as usize..(from[1] + seen[1]).ceil() as usize {
            let moved = |(from, to): Row, by: i32| {
                if from <= to { within((from + by, to + by)) } else { DARK }
            };
            let mut here = moved(row(down + y), -right);
            if last + right >= width as i32 {
                here = both(here, moved(row(down + y + 1), width as i32 - right));
            }
            if here != DARK {
                lit = both(lit, here);
                rows = both(rows, (y as i32, y as i32));
            }
        }
        let (across, tall) = size;
        if lit == DARK {
            return [across, tall, across, tall];
        }
        // The first of the TV's pixels at or after one of the picture's.
        let place = |at: i32, way: usize, of: usize| {
            let at = (at as f32 - from[way]) * of as f32 / seen[way];
            ((at - 0.01).ceil().max(0.0) as usize).min(of)
        };
        [
            place(lit.0, 0, across),
            place(rows.0, 1, tall),
            across - place(lit.1 + 1, 0, across),
            tall - place(rows.1 + 1, 1, tall),
        ]
    }
}

impl Rdp {
    /// What the primitive in hand leaves; `None` if it may only darken what is there.
    pub(super) fn ink(&self) -> Option<Ink> {
        let modes = &self.modes;
        let dark = |[red, green, blue, _]: super::Color| red | green | blue == 0;
        match modes.cycle {
            Cycle::Copy => Some(Ink::Color),
            Cycle::Fill => {
                let color = if self.color.size == 2 { 0xFFFE_FFFE } else { 0xFFFF_FF00 };
                Some(if self.fill & color == 0 { Ink::Black } else { Ink::Color })
            }
            _ => {
                let mix = &modes.mix[..=(modes.cycle == Cycle::Two) as usize];
                // The pixel, what is there, and two colors that are set.
                let adds = |input: usize| match input {
                    0 | 1 => false,
                    2 => !dark(self.blend),
                    _ => !dark(self.fog),
                };
                if modes.key
                    || !self.combiner.is_black()
                    || mix.iter().any(|mix| adds(mix.p) || adds(mix.m))
                {
                    return Some(Ink::Color);
                }
                let over = !(modes.force_blend
                    || modes.compare_depth
                    || modes.alpha_compare
                    || modes.antialias
                    || modes.read_image)
                    && mix.iter().all(|mix| mix.p != 1);
                over.then_some(Ink::Black)
            }
        }
    }

    /// The pixels of a line that the primitive in hand is sure to leave its ink on, or for a
    /// color, may.
    pub(super) fn inked(&self, line: &Line, ink: Ink) -> (i32, i32) {
        if ink == Ink::Black && self.modes.cycle < Cycle::Copy {
            line.corners()
        } else {
            (line.left, line.right)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const AT: usize = 0x10_0000;
    const COLOR: u64 = 0xFF10_013F_0010_0000;
    const FILL: u64 = 0xEF30_0000_0000_0000;
    /// One cycle, the pixel over what was there.
    const OVER: u64 = 0xEF00_0000_0000_0000;
    const RED: u64 = 0xF700_0000_F801_F801;
    const BLACK: u64 = 0xF700_0000_0001_0001;
    /// The primitive color alone.
    const PRIMITIVE: u64 = 0xFCFF_FFFF_FFFD_F6FB;

    fn rectangle(left: u64, top: u64, right: u64, bottom: u64) -> u64 {
        0x36 << 56 | right << 46 | bottom << 34 | left << 14 | top << 2
    }

    struct Told {
        rdp: Rdp,
        ram: Rdram,
    }

    impl Told {
        /// With a picture that is all red.
        fn new(put_off: bool) -> Self {
            let mut new = Self { rdp: Rdp::new(), ram: Rdram::new() };
            for at in (AT..AT + 640 * 240).step_by(8) {
                new.ram.write(at, 0xF801_F801_F801_F801_u64.to_be_bytes());
            }
            new.ram.owed.on = put_off;
            new.tell(&[COLOR, 0x2D00_0000_0050_03C0]);
            new
        }

        fn tell(&mut self, words: &[u64]) {
            words.iter().for_each(|&word| _ = self.rdp.take(word, &mut self.ram));
        }

        /// 320 by 240 from `at` on.
        fn scan(&self, at: usize) -> Scan {
            Scan {
                origin: at,
                stride: 640,
                bytes: 2,
                from: [0.0; 2],
                size: [320.0, 240.0],
                interlaced: false,
                gamma: false,
                drawn: true,
            }
        }

        fn dark_from(&mut self, at: usize, size: (usize, usize)) -> [usize; 4] {
            let scan = self.scan(at);
            self.rdp.lit.as_mut().unwrap().dark(&scan, size, &mut self.ram)
        }

        fn dark(&mut self) -> [usize; 4] {
            self.dark_from(AT, (320, 240))
        }
    }

    #[test]
    fn edges_are_dark_where_nothing_but_black_was_drawn() {
        for put_off in [false, true] {
            let mut told = Told::new(put_off);
            assert_eq!(told.dark(), [0; 4]);
            told.tell(&[FILL, BLACK, rectangle(0, 0, 319, 239)]);
            assert_eq!(told.dark(), [320, 240, 320, 240]);
            told.tell(&[RED, rectangle(12, 8, 311, 231)]);
            assert_eq!(told.dark(), [12, 8, 8, 8]);
            assert_eq!(told.dark_from(AT, (640, 480)), [24, 16, 16, 16]);
            // The TV's picture begins two lines and four pixels on.
            assert_eq!(told.dark_from(AT + 2 * 640 + 8, (320, 240)), [8, 6, 12, 10]);
            // Bands painted over it after.
            told.tell(&[rectangle(0, 0, 319, 239), BLACK]);
            assert_eq!(told.dark(), [0; 4]);
            told.tell(&[rectangle(0, 0, 319, 7), rectangle(0, 232, 319, 239)]);
            assert_eq!(told.dark(), [0, 8, 0, 8]);
            told.tell(&[rectangle(0, 0, 9, 239), rectangle(300, 0, 319, 239)]);
            assert_eq!(told.dark(), [10, 8, 20, 8]);
            // It is so in the memory.
            told.ram.settle();
            told.rdp.lit = Some(Lit::default());
            assert_eq!(told.dark(), [10, 8, 20, 8]);
        }
    }

    #[test]
    fn a_black_shade_over_it_all_lights_nothing() {
        let mut told = Told::new(false);
        told.tell(&[FILL, BLACK, rectangle(0, 0, 319, 239), RED, rectangle(0, 8, 319, 231)]);
        let all = rectangle(0, 0, 320, 240);
        // Half of black and half of what is there.
        let through = 0xEF00_0000_0050_4040;
        told.tell(&[through, PRIMITIVE, 0xFA00_0000_0000_0080, all]);
        assert_eq!(told.dark(), [0, 8, 0, 8]);
        // Over it all.
        told.tell(&[OVER, all]);
        assert_eq!(told.dark(), [320, 240, 320, 240]);
        // Any other color.
        told.tell(&[0xFA00_0000_0100_0080, all]);
        assert_eq!(told.dark(), [0; 4]);
    }

    #[test]
    fn what_something_else_writes_counts_as_it_is() {
        for put_off in [false, true] {
            let mut told = Told::new(put_off);
            told.tell(&[FILL, BLACK, rectangle(0, 0, 319, 239)]);
            assert_eq!(told.dark(), [320, 240, 320, 240]);
            told.ram.write(AT + 20 * 640 + 60, [0xFF; 4]);
            assert_eq!(told.dark(), [30, 20, 288, 219]);
            // Also once it is drawn on again.
            told.ram.write(AT + 10 * 640 + 60, [0xFF; 4]);
            told.tell(&[RED, rectangle(100, 100, 109, 109)]);
            assert_eq!(told.dark(), [30, 10, 210, 130]);
        }
    }

    #[test]
    fn a_write_changes_no_more_than_the_lines_it_is_on() {
        for put_off in [false, true] {
            let mut told = Told::new(put_off);
            let dark = [BLACK, rectangle(0, 0, 319, 239)];
            told.tell(&[FILL, dark[0], dark[1], RED, rectangle(0, 8, 319, 231)]);
            // Next to it, on the same page.
            told.ram.write(AT + 240 * 640, [0xFF; 4]);
            assert_eq!(told.dark(), [0, 8, 0, 8]);
            // A picture of the texture's black is as lit as any.
            told.tell(&[OVER, 0xFCFF_FFFF_FFFC_F279, rectangle(0, 0, 320, 240)]);
            told.ram.write(AT + 640, [0; 4]);
            assert_eq!(told.dark(), [0; 4]);
            // One after the other to the same page, with drawing elsewhere in between.
            told.tell(&[FILL, dark[0], dark[1]]);
            for line in [3, 2, 1] {
                told.ram.write(AT + line * 640, [0xFF; 4]);
                assert_eq!(told.dark(), [0, line, 318, 236]);
                told.tell(&[BLACK, rectangle(0, 100, 319, 109)]);
            }
            // All of a line written anew.
            for line in 1..4 {
                (0..640).step_by(8).for_each(|at| told.ram.write(AT + line * 640 + at, [0; 8]));
            }
            assert_eq!(told.dark(), [320, 240, 320, 240]);
        }
    }

    #[test]
    fn a_line_nothing_was_drawn_on_after_all_is_looked_after() {
        let mut told = Told::new(false);
        let at = AT + 0x10_0000;
        // No pixel gets past the threshold.
        let faint = [0xFF10_013F_0020_0000, OVER | 1, PRIMITIVE, 0xFA00_0000_FFFF_FF00];
        told.tell(&faint);
        told.tell(&[0xF900_0000_0000_00FF, rectangle(100, 0, 110, 3)]);
        told.ram.write(at + 640, [0xFF; 4]);
        told.tell(&[FILL, BLACK, rectangle(0, 0, 319, 0)]);
        // On the right it counts as if it had been drawn.
        assert_eq!(told.dark_from(at, (320, 240)), [0, 1, 210, 237]);
    }

    #[test]
    fn a_picture_may_be_where_depths_would_be() {
        for put_off in [false, true] {
            let mut told = Told::new(put_off);
            told.tell(&[0xFE00_0000_0010_0000, FILL, BLACK, rectangle(0, 0, 319, 239)]);
            told.tell(&[PRIMITIVE, 0xFA00_0000_FFFF_FFFF, OVER, rectangle(0, 8, 320, 232)]);
            assert_eq!(told.dark(), [0, 8, 0, 8]);
        }
    }

    #[test]
    fn other_images_drawn_over_a_picture_light_it() {
        let begun = [COLOR, FILL, BLACK, rectangle(0, 0, 319, 239), RED, rectangle(0, 8, 319, 231)];
        // Of 8 bits, or of depths, at its beginning; and one of 64 pixels a line that goes on.
        let small = 0xFF08_013F_0010_0000;
        let depths = 0xFE00_0000_0010_0000;
        for put_off in [false, true] {
            let mut told = Told::new(put_off);
            told.tell(&begun);
            told.tell(&[small, rectangle(0, 0, 319, 3)]);
            assert_eq!(told.dark(), [0, 0, 0, 8]);
            told.tell(&begun);
            assert_eq!(told.dark(), [0, 8, 0, 8]);
            told.tell(&[0xFF10_013F_0020_0000, depths, OVER | 0x24, rectangle(0, 0, 320, 4)]);
            assert_eq!(told.dark(), [0, 0, 0, 8]);
        }
        let mut told = Told::new(false);
        told.tell(&[0xFF10_003F_0010_0000, FILL, BLACK, rectangle(0, 0, 63, 239)]);
        told.tell(&[RED, rectangle(0, 10, 299, 10)]);
        let scan = Scan { stride: 128, size: [64.0, 60.0], ..told.scan(AT) };
        let lit = told.rdp.lit.as_mut().unwrap();
        assert_eq!(lit.dark(&scan, (64, 60), &mut told.ram), [0, 10, 0, 45]);
    }

    #[test]
    fn two_pictures_are_told_apart() {
        let mut told = Told::new(false);
        told.tell(&[FILL, BLACK, rectangle(0, 0, 319, 239)]);
        told.tell(&[0xFF10_013F_0020_0000, RED, rectangle(0, 5, 319, 234)]);
        assert_eq!(told.dark(), [320, 240, 320, 240]);
        assert_eq!(told.dark_from(0x20_0000, (320, 240)), [0, 5, 0, 5]);
        // One that lies over the first has its lines.
        told.tell(&[COLOR + 640 * 100, rectangle(0, 0, 319, 9)]);
        assert_eq!(told.dark(), [0, 100, 0, 130]);
    }
}
