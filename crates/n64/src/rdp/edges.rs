//! Which pixels a primitive covers, and how much of each: it is sampled at sixteen points a
//! pixel, four lines of four.

use super::{Half, LANES, Lane, Scissor};

/// A triangle by its edges: one from top to bottom, and two that meet on the other side. Heights
/// are in quarters of lines, an edge is where it starts and how much it moves a line; X has 18
/// bits of fraction.
pub struct Edges {
    pub top: i32,
    pub middle: i32,
    pub bottom: i32,
    /// The long edge is the left one.
    pub major_left: bool,
    /// These two are given at the top of the line that `top` is in.
    pub major: (i32, i32),
    pub upper: (i32, i32),
    /// This one is given at `middle`.
    pub lower: (i32, i32),
}

/// One line of a primitive.
pub struct Line {
    pub y: i32,
    /// Its first and last pixel.
    pub left: i32,
    pub right: i32,
    /// Where the long edge is at the line's top.
    pub major: i32,
    /// The first and last point covered in each quarter.
    quarters: [(i32, i32); 4],
    /// Pixels between these two are covered all over.
    inner: (i32, i32),
}

/// How much of eight pixels is covered.
pub struct Coverage {
    /// Of the eight points that count.
    pub count: Half,
    /// Where the first of them is, right and down from the pixel's corner in quarters; at the
    /// corner if all are covered.
    pub right: Lane,
    pub down: Lane,
    /// All ones if the corner itself is covered, or 0.
    pub corner: Half,
}

const NONE: (i32, i32) = (i32::MAX, i32::MIN);

impl Edges {
    /// Goes through the lines. `whole`: every pixel an edge goes through is in.
    pub fn lines(&self, scissor: &Scissor, whole: bool, mut draw: impl FnMut(&Line)) {
        // Only on the right and at the bottom does the scissor cut through pixels.
        let left = (scissor.left + 3) >> 2;
        let top = (scissor.top + 3) & !3;
        let last = if whole { scissor.right | 3 } else { scissor.right - 1 };
        let bottom = self.bottom.min(scissor.bottom);

        let first = self.top & !3;
        let mut major = self.major.0;
        let mut minor = if self.middle < first { self.lower } else { self.upper };
        let mut y = first;
        // Down to the scissor at once.
        if top > first {
            let skip = top - first;
            major = major.wrapping_add(self.major.1.wrapping_mul(skip));
            if self.middle < top {
                let below = top - self.middle.max(first);
                minor = self.lower;
                minor.0 = minor.0.wrapping_add(minor.1.wrapping_mul(below));
            } else {
                minor.0 = minor.0.wrapping_add(minor.1.wrapping_mul(skip));
            }
            y = top;
        }
        while y < bottom {
            let mut line = Line {
                y: y >> 2,
                left: i32::MAX,
                right: i32::MIN,
                major,
                quarters: [NONE; 4],
                inner: (i32::MIN, i32::MAX),
            };
            for quarter in &mut line.quarters {
                if y == self.middle {
                    minor = self.lower;
                }
                if y >= self.top && y < bottom {
                    let (from, to) =
                        if self.major_left { (major, minor.0) } else { (minor.0, major) };
                    // The last point that is left of an edge; one that is on it, give or take a
                    // little, is not. A right edge ends there and a left edge begins at the next,
                    // so that two neighbors never share a point.
                    let before = |edge: i32| edge.saturating_sub(8) >> 16;
                    let (from, to) = if whole {
                        (from >> 16, to >> 16)
                    } else {
                        (before(from) + 1, before(to))
                    };
                    let from = from.max(left << 2);
                    let to = to.min(last);
                    if from <= to || whole && from >> 2 <= to >> 2 {
                        *quarter = (from, to);
                        line.left = line.left.min(from >> 2);
                        line.right = line.right.max(to >> 2);
                    }
                }
                line.inner.0 = line.inner.0.max(quarter.0.saturating_add(3) >> 2);
                line.inner.1 = line.inner.1.min(quarter.1.saturating_sub(3) >> 2);
                major = major.wrapping_add(self.major.1);
                minor.0 = minor.0.wrapping_add(minor.1);
                y += 1;
            }
            if line.left <= line.right {
                draw(&line);
            }
        }
    }
}

impl Line {
    /// Whether the eight pixels from `x` on are covered all over.
    pub fn covers(&self, x: i32) -> bool {
        x >= self.inner.0 && x + LANES as i32 - 1 <= self.inner.1
    }

    /// The first and last pixel whose corner is covered.
    pub fn corners(&self) -> (i32, i32) {
        let (from, to) = self.quarters[0];
        (from.saturating_add(3) >> 2, to >> 2)
    }

    pub fn coverage(&self, x: i32) -> Coverage {
        // A line of 32 points for each quarter, of which every other counts, by turns.
        let mut rows = [0_u32; 4];
        let corner = x * 4;
        for (n, row) in rows.iter_mut().enumerate() {
            let (from, to) = self.quarters[n];
            let (from, to) = (from.max(corner), to.min(corner + 31));
            if from <= to {
                let (low, high) = (from - corner, to - corner);
                let points = if n & 1 == 0 { 0x5555_5555 } else { 0xAAAA_AAAA };
                *row = !0 << low & !0 >> (31 - high) & points;
            }
        }
        const ONES: u32 = 0x1111_1111;
        // Four bits a pixel, and how many there are of each.
        let two = |row: u32| (row & ONES) + (row >> 1 & ONES);
        let sum = |row: u32| two(row) + two(row >> 2);
        let counts = sum(rows[0]) + sum(rows[1]) + sum(rows[2]) + sum(rows[3]);
        let mut out = Coverage {
            count: std::array::from_fn(|n| (counts >> (n * 4) & 0xF) as i16),
            right: [0; LANES],
            down: [0; LANES],
            corner: std::array::from_fn(|n| -((rows[0] >> (n * 4) & 1) as i16)),
        };
        for n in 0..LANES {
            if !matches!(out.count[n], 0 | 8) {
                let points = rows.map(|row| row >> (n * 4) & 0xF);
                let first = points.iter().position(|&points| points != 0).unwrap();
                out.down[n] = first as i32;
                out.right[n] = points[first].trailing_zeros() as i32;
            }
        }
        out
    }
}
