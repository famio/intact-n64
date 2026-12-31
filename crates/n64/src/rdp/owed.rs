//! Drawing put off until something asks for what it leaves in memory: where a renderer draws the
//! scene again, finer, most pictures are never looked at in RDRAM.
//!
//! What the RDP is told is kept as it was told, in pieces that each go to one picture, with all
//! the RDP was set to at the start of it. Whatever reads or writes where it would have drawn has
//! it all drawn first, so nobody can tell; and where a texture is written over that it has yet to
//! draw with, that is kept. A picture that another has gone over since is dropped, and with it the
//! random numbers it would have used up.
//!
//! A game's CPU may look at a pixel or two: whether the sun is behind something, by its depth. For
//! those only their line is drawn, on the side, and what is put off stays so.

use std::collections::VecDeque;
use std::ops::Range;

use intact_state::snapshot;

use super::edges::Line;
use super::modes::Cycle;
use super::{Rdp, random};
use crate::rdram::{Rdram, SIZE};

/// Doublewords of commands and old blocks of textures that may be put off: many times what the
/// pictures a game turns between take.
const WORDS: usize = 1 << 17;
const BLOCKS: usize = 1 << 15;
/// Pieces that may be put off: a game with three pictures has a clearing of depths and a picture
/// of each.
const PIECES: usize = 12;
/// Doublewords that a piece has a multiple of.
const EVEN: usize = 1 << 12;
/// Lines that the CPU may look at after a piece was begun, before it has all drawn; and pieces
/// after that until it may again, as it is likely to go through all of them too.
const LOOKS: usize = 4;
const REST: usize = 64;
/// Bytes in a block of what textures came from.
const BLOCK: usize = 16;

/// What the RDP was told from one change of its images to the next.
#[derive(Default)]
pub struct Piece {
    from: Rdp,
    words: Vec<u64>,
    /// Doublewords that came before it, dropped ones too, which is how the time is told here.
    begun: u64,
    /// The turn of its picture that it was drawn in.
    color: u64,
    /// The same of its depths, with those before that showed among them still.
    depths: Vec<u64>,
    /// And of its picture, those that what it wrote among its depths went by.
    colors: Vec<u64>,
    /// Where its textures came from: first bytes and ends.
    sources: Vec<(usize, usize)>,
}
snapshot!(Piece {
    from: Rdp,
    words: Vec<u64>,
    begun: u64,
} skip { color, depths, colors, sources });

impl Piece {
    /// Whether it drew in this turn of its picture or its depths.
    fn is_of(&self, turn: u64) -> bool {
        self.color == turn || self.depths.last() == Some(&turn)
    }
}

/// A block that a texture came from as it was up to a time: its number, the time and its bytes. Of
/// two with the same number and time the first is right.
type Old = ((usize, u64), [u8; BLOCK]);

/// Which pixels, by number.
#[derive(Default)]
struct Pixels(Vec<u64>);

impl Pixels {
    /// The words from pixel `first` to `last`, each with its bits.
    fn parts(first: usize, last: usize) -> impl Iterator<Item = (usize, u64)> {
        (first / 64..=last / 64).map(move |word| {
            let low = if word == first / 64 { !0 << (first % 64) } else { !0 };
            let high = if word == last / 64 { !0 >> (63 - last % 64) } else { !0 };
            (word, low & high)
        })
    }

    fn add(&mut self, first: usize, last: usize) {
        if self.0.len() <= last / 64 {
            self.0.resize(last / 64 + 1, 0);
        }
        Self::parts(first, last).for_each(|(word, bits)| self.0[word] |= bits);
    }

    /// Leaves those out that `other` has; whether there are any more.
    fn take(&mut self, other: &Self) -> bool {
        self.0.iter_mut().zip(&other.0).for_each(|(word, other)| *word &= !other);
        self.0.iter().any(|word| *word != 0)
    }

    fn add_all(&mut self, other: &Self) {
        self.0.resize(self.0.len().max(other.0.len()), 0);
        self.0.iter_mut().zip(&other.0).for_each(|(to, from)| *to |= from);
    }
}

/// A picture, or its depths, that something put off goes to.
struct Place {
    at: usize,
    width: usize,
    bytes: usize,
    /// The bytes that may be drawn on.
    low: usize,
    high: usize,
    /// The present turn: one starts whenever the RDP comes to this as its picture.
    turn: u64,
    /// The turns before with something put off that still shows, and what of it does.
    past: Vec<(u64, Pixels)>,
    /// All of that.
    before: Pixels,
    /// What this turn drew on, and what of it was gone over whatever was there.
    drawn: Pixels,
    over: Pixels,
}

impl Place {
    /// Whether anything of the turns before is still there from pixel `first` to `last`.
    fn shows(&self, first: usize, last: usize) -> bool {
        let of = |pixels: &Pixels, word: usize| pixels.0.get(word).copied().unwrap_or(0);
        Pixels::parts(first, last)
            .any(|(word, bits)| of(&self.before, word) & !of(&self.over, word) & bits != 0)
    }

    /// The turns whose drawing still shows, the present one last.
    fn turns(&self) -> impl DoubleEndedIterator<Item = u64> {
        self.past.iter().map(|(turn, _)| *turn).chain([self.turn])
    }

    /// Forgets the turns before of which nothing shows any longer, or nothing is put off. What was
    /// mixed with a pixel before it was gone over does not show either, but in depths; and those
    /// are only gone over before anything is drawn by them.
    fn forget(&mut self, pieces: &[Piece]) {
        let Self { past, over, .. } = self;
        let turns = past.len();
        past.retain_mut(|(turn, pixels)| {
            pixels.take(over) && pieces.iter().any(|piece| piece.is_of(*turn))
        });
        if past.len() < turns {
            self.before = Pixels::default();
            self.past.iter().for_each(|(_, pixels)| self.before.add_all(pixels));
        }
    }

    /// Begins a turn.
    fn begin(&mut self, turn: u64) {
        let drawn = std::mem::take(&mut self.drawn);
        self.before.add_all(&drawn);
        self.past.push((std::mem::replace(&mut self.turn, turn), drawn));
        self.over = Pixels::default();
    }
}

/// How a primitive goes to memory.
#[derive(Clone, Copy)]
pub(super) struct Reach {
    color: usize,
    depth: Option<usize>,
    /// Every pixel it has is drawn whatever is there.
    over: bool,
    /// What it writes among the depths goes by how much of a pixel is covered already.
    tests: bool,
    cycle: Cycle,
}

#[derive(Default)]
pub struct Owed {
    /// Drawing is put off.
    pub on: bool,
    pub pieces: Vec<Piece>,
    /// The last piece goes on.
    open: bool,
    /// Doublewords that all have, and that there ever were.
    words: usize,
    now: u64,
    places: Vec<Place>,
    /// Two of those lie over each other, so none can be told to be gone.
    tangled: bool,
    /// Blocks that textures came from, and are the same still.
    sources: Vec<u64>,
    /// And those written over since, the earliest first; by their numbers while all is drawn.
    old: VecDeque<Old>,
    turn: u64,
    /// The one line that is drawn, while it is on the side.
    pub(super) only: Option<i32>,
    /// A line goes on past the end of its picture's, where the next one is.
    spills: bool,
    /// Lines the CPU looked at since the last piece was begun, pieces to go until it may again,
    /// and the last of the lines.
    looks: usize,
    rests: usize,
    looked: Option<Looked>,
}

/// A line of a picture as it will be, once what was put off up to a time is drawn.
struct Looked {
    now: u64,
    at: usize,
    bytes: Vec<u8>,
}

impl Owed {
    /// What a state has of it, to draw it all.
    pub fn parts(&self) -> (&Vec<Piece>, &VecDeque<Old>) {
        (&self.pieces, &self.old)
    }

    pub fn parts_mut(&mut self) -> (&mut Vec<Piece>, &mut VecDeque<Old>) {
        (&mut self.pieces, &mut self.old)
    }

    /// Works out again what a state leaves out; whether the rest is as it can be.
    pub fn loaded(&mut self) -> bool {
        self.pieces.iter_mut().all(|piece| piece.from.loaded() && piece.begun < 1 << 60)
    }

    /// Which pieces have a part in what the turns in `shown` left.
    fn goes_into(&self, mut shown: Vec<u64>) -> Vec<bool> {
        let mut parts = vec![false; self.pieces.len()];
        for (piece, part) in self.pieces.iter().zip(&mut parts).rev() {
            *part = shown.iter().any(|&turn| piece.is_of(turn));
            if *part {
                // It may be drawn by depths that are gone from memory by now.
                shown.extend(&piece.depths);
                shown.extend(&piece.colors);
            }
        }
        parts
    }

    /// The place in `places` of a picture, or a new one.
    fn place(&mut self, at: usize, width: usize, bytes: usize) -> usize {
        let same = |place: &Place| (place.at, place.width, place.bytes) == (at, width, bytes);
        self.places.iter().position(same).unwrap_or_else(|| {
            self.turn += 1;
            self.places.push(Place {
                at,
                width,
                bytes,
                low: SIZE,
                high: 0,
                turn: self.turn,
                past: Vec::new(),
                before: Pixels::default(),
                drawn: Pixels::default(),
                over: Pixels::default(),
            });
            self.places.len() - 1
        })
    }
}

impl Rdp {
    /// Keeps the command in hand, if drawing is put off.
    pub(super) fn put_off(&mut self, command: u64, words: usize, ram: &mut Rdram) {
        let draws = matches!(command, 0x08..0x10 | 0x24 | 0x25 | 0x36);
        if draws {
            if !ram.owed.open && ram.owed.tangled {
                ram.settle();
            }
            // One at a time, so that no frame has them all to draw.
            while ram.owed.words >= WORDS
                || ram.owed.old.len() >= BLOCKS
                || !ram.owed.open && ram.owed.pieces.len() >= PIECES
            {
                ram.draw_first(ram.owed.pieces[0].words.len());
            }
        }
        if draws && !ram.owed.open {
            self.open(ram);
        }
        if ram.owed.open {
            ram.owed.words += words;
            ram.owed.now += words as u64;
            ram.owed.pieces.last_mut().unwrap().words.extend(&self.command[..words]);
        }
    }

    /// Begins a piece.
    fn open(&mut self, ram: &mut Rdram) {
        let (scene, lit) = (self.scene.take(), self.lit.take());
        let from = self.clone();
        (self.scene, self.lit) = (scene, lit);
        let owed = &mut ram.owed;
        let color = owed.place(self.color.at, self.color.width, self.bytes());
        owed.turn += 1;
        owed.places[color].begin(owed.turn);
        owed.looks = 0;
        owed.rests = owed.rests.saturating_sub(1);
        let color = owed.turn;
        owed.pieces.push(Piece { from, color, begun: owed.now, ..Piece::default() });
        owed.open = true;
    }

    /// Ends the piece, as the RDP is to go to another image.
    pub(super) fn close(&mut self, ram: &mut Rdram) {
        if std::mem::take(&mut ram.owed.open) {
            // Filled up with commands that do nothing: whoever keeps states by what differs from
            // one to the next finds pictures that are alike in the same places.
            let words = &mut ram.owed.pieces.last_mut().unwrap().words;
            words.resize(words.len().next_multiple_of(EVEN), 0);
            ram.drop_covered();
        }
    }

    /// How the primitive in hand, which is put off, would go to memory.
    pub(super) fn reach(&mut self, ram: &mut Rdram) -> Option<Reach> {
        if !ram.owed.open {
            return None;
        }
        // The numbers drawn by do not matter, as long as they are not always the same.
        random(&mut self.noise);
        let modes = &self.modes;
        let shades = modes.cycle < Cycle::Copy;
        let over = match modes.cycle {
            // From an odd address on, filling goes to other bytes than all else does.
            _ if (self.color.at | self.depth) & 1 != 0 => false,
            Cycle::Fill => true,
            Cycle::Copy => !modes.alpha_compare && self.bytes() <= 2,
            _ => {
                !(modes.compare_depth || modes.alpha_compare || modes.antialias || modes.read_image)
            }
        };
        let color = ram.owed.place(self.color.at, self.color.width, self.bytes());
        let depth = (shades && (modes.compare_depth || modes.write_depth))
            .then(|| ram.owed.place(self.depth, self.color.width, 2));
        if let Some(depth) = depth {
            let place = &ram.owed.places[depth];
            let depths = &mut ram.owed.pieces.last_mut().unwrap().depths;
            if depths.last() != Some(&place.turn) {
                *depths = place.turns().collect();
            }
        }
        let tests = shades && modes.compare_depth && modes.write_depth;
        Some(Reach { color, depth, over, tests, cycle: modes.cycle })
    }
}

impl Rdram {
    /// Whether anything is still to be drawn.
    pub fn owes(&self) -> bool {
        !self.owed.pieces.is_empty()
    }

    /// Draws all that was put off.
    pub fn settle(&mut self) {
        if self.owes() {
            self.draw_first(usize::MAX);
            let Owed { on, turn, now, rests, .. } = self.owed;
            self.unmark();
            self.owed = Owed { on, turn, now, rests, ..Owed::default() };
        }
    }

    /// Draws what was put off first, so that a call for each frame has it all drawn in `frames`.
    /// As each comes with more to draw, it is twice what an even share of the rest would be, and
    /// the last has only its own.
    pub fn settle_within(&mut self, frames: usize) {
        if frames < 2 {
            self.settle();
        } else if self.owes() {
            self.draw_first((self.owed.words * 2).div_ceil(frames));
        }
    }

    /// Draws the first `count` doublewords.
    #[inline(never)]
    fn draw_first(&mut self, mut count: usize) {
        let mut owed = std::mem::take(&mut self.owed);
        self.unmark();
        self.owed.old = std::mem::take(&mut owed.old);
        self.owed.old.make_contiguous().sort_by_key(|&(key, _)| key);
        for n in 0..owed.pieces.len() {
            // What a piece is filled up with takes no time.
            let end = owed.pieces.get(n + 1).map_or(owed.now, |next| next.begun);
            let piece = &mut owed.pieces[n];
            let part = count.min(piece.words.len());
            count -= part;
            self.owed.now = piece.begun;
            for word in piece.words.drain(..part) {
                self.owed.now += 1;
                piece.from.take(word, self);
            }
            // That was told as it was put off.
            piece.from.time();
            piece.begun = self.owed.now.min(end);
            if count == 0 {
                break;
            }
        }
        owed.old = std::mem::take(&mut self.owed.old);
        owed.old.make_contiguous().sort_by_key(|&((block, until), _)| (until, block));
        // The open one goes on, if with nothing yet.
        let open = owed.pieces.len() - owed.open as usize;
        let mut n = 0..;
        owed.pieces.retain(|piece| n.next() == Some(open) || !piece.words.is_empty());
        // Where nothing is left to draw, it is as the RDP leaves it.
        let pieces = &owed.pieces;
        owed.places.retain_mut(|place| {
            place.forget(pieces);
            place.turns().any(|turn| pieces.iter().any(|piece| piece.is_of(turn)))
        });
        self.owed = owed;
        self.look_out();
    }

    /// The `N` bytes at `at` as they will be, if that is worth it: by drawing the line they are in
    /// and leaving everything as it was. What goes by the line before in there, as random numbers
    /// and a pixel's first color without a second cycle do, may come out otherwise than later.
    pub(crate) fn look_ahead<const N: usize>(&mut self, at: usize) -> Option<[u8; N]> {
        let owed = &self.owed;
        if owed.tangled || owed.spills || owed.rests != 0 || owed.only.is_some() {
            return None;
        }
        let mut places = owed.places.iter().filter(|place| at < place.high && place.low < at + N);
        let place = places.next()?;
        let length = place.width * place.bytes;
        let line = at.checked_sub(place.at)? / length;
        let start = place.at + line * length;
        let end = start + length;
        if places.next().is_some() || start & 1 != 0 || at + N > end || end > SIZE {
            return None;
        }
        if let Some(looked) = &owed.looked
            && (looked.now, looked.at) == (owed.now, start)
        {
            return looked.bytes[at - start..][..N].try_into().ok();
        }
        if owed.looks == LOOKS {
            self.owed.rests = REST;
            return None;
        }
        let parts = owed.goes_into(place.turns().collect());
        let bytes = self.draw_aside(line, start..end, &parts);
        let value = bytes[at - start..][..N].try_into().ok();
        self.owed.looks += 1;
        self.owed.looked = Some(Looked { now: self.owed.now, at: start, bytes });
        value
    }

    /// What is in `range` once one line of those pieces that `parts` has is drawn, which it then is
    /// not.
    #[inline(never)]
    fn draw_aside(&mut self, line: usize, range: Range<usize>, parts: &[bool]) -> Vec<u8> {
        let mut owed = std::mem::take(&mut self.owed);
        let notes = self.notes();
        self.unmark();
        let there: Vec<_> = owed
            .places
            .iter()
            .map(|place| {
                let start = place.at + line * place.width * place.bytes;
                self.copy_lines(start..start + place.width * place.bytes)
            })
            .collect();
        self.owed.old = std::mem::take(&mut owed.old);
        self.owed.old.make_contiguous().sort_by_key(|&(key, _)| key);
        self.owed.only = Some(line as i32);
        for (piece, _) in owed.pieces.iter().zip(parts).filter(|(_, part)| **part) {
            let mut from = piece.from.clone();
            self.owed.now = piece.begun;
            for &word in &piece.words {
                self.owed.now += 1;
                from.take(word, self);
            }
        }
        let bytes = self.copy_lines(range).1;
        there.into_iter().for_each(|there| self.put_back(there));
        self.put_back_notes(notes);
        owed.old = std::mem::take(&mut self.owed.old);
        owed.old.make_contiguous().sort_by_key(|&((block, until), _)| (until, block));
        self.owed = owed;
        bytes
    }

    /// Notes one line of a primitive that is put off.
    pub(super) fn owe(&mut self, reach: &Reach, line: &Line) {
        let (left, right) = if reach.over && reach.cycle < Cycle::Copy {
            line.corners()
        } else {
            (line.left, line.right)
        };
        if left > right {
            return;
        }
        self.owed.spills |= right as usize >= self.owed.places[reach.color].width;
        for (which, over) in [(Some(reach.color), reach.over), (reach.depth, false)] {
            let Some(which) = which else { continue };
            let place = &mut self.owed.places[which];
            let row = line.y as usize * place.width;
            let (first, last) = (row + left as usize, row + right as usize);
            if reach.tests && which == reach.color && place.shows(first, last) {
                let colors = &mut self.owed.pieces.last_mut().unwrap().colors;
                if colors.is_empty() {
                    *colors = place.turns().collect();
                }
            }
            place.drawn.add(first, last);
            if over {
                place.over.add(first, last);
            }
            let from = (place.at + first * place.bytes).min(SIZE) & !7;
            let to = (place.at + (last + 1) * place.bytes).next_multiple_of(8).min(SIZE);
            if from < place.low || to > place.high {
                (place.low, place.high) = (place.low.min(from), place.high.max(to));
                let (low, high) = (place.low, place.high);
                let others = self.owed.places.iter().enumerate();
                self.owed.tangled |= others
                    .filter(|&(n, _)| n != which)
                    .any(|(_, other)| other.low < high && low < other.high);
            }
            self.mark_owed(from, to);
        }
    }

    /// The `N` bytes at `at` for a texture: as they were, if this is drawn later.
    pub(super) fn source<const N: usize>(&mut self, at: usize) -> [u8; N] {
        let at = at & (SIZE - 1) & !(N - 1);
        let mut bytes = self.read(at);
        if self.owed.open {
            self.note_source(at, at + N);
        }
        if !self.owed.on && !self.owed.old.is_empty() {
            let old = &self.owed.old;
            let next = old.partition_point(|&(key, _)| key < (at / BLOCK, self.owed.now));
            if let Some(((block, _), old)) = old.get(next)
                && *block == at / BLOCK
            {
                bytes.copy_from_slice(&old[at % BLOCK..][..N]);
            }
        }
        bytes
    }

    /// Keeps the block at `at`, about to be written over, for the textures it is in.
    pub(crate) fn keep_source(&mut self, at: usize) {
        let block = at / BLOCK;
        let Some(word) = self.owed.sources.get_mut(block / 64) else { return };
        if *word >> (block % 64) & 1 != 0 {
            *word &= !(1 << (block % 64));
            let bytes = self.peek(at);
            self.owed.old.push_back(((block, self.owed.now), bytes));
        }
    }

    /// Notes that the piece in hand has textures from here.
    #[inline(never)]
    fn note_source(&mut self, at: usize, end: usize) {
        let sources = &mut self.owed.pieces.last_mut().unwrap().sources;
        match sources.last_mut() {
            Some(last) if last.1 == at => last.1 = end,
            _ => sources.push((at, end)),
        }
        self.mark_source(at, end);
    }

    fn mark_source(&mut self, at: usize, end: usize) {
        self.owed.sources.resize(SIZE / BLOCK / 64, 0);
        for block in at / BLOCK..=(end - 1) / BLOCK {
            self.owed.sources[block / 64] |= 1 << (block % 64);
        }
        self.mark_page_sources(at, end);
    }

    /// Whether a read or a write at `at` has to wait for what is put off.
    pub(crate) fn is_owed(&self, at: usize, length: usize) -> bool {
        self.owed.places.iter().any(|place| at < place.high && place.low < at + length)
    }

    /// Drops the pieces of which nothing shows any longer.
    fn drop_covered(&mut self) {
        let owed = &mut self.owed;
        if owed.tangled {
            return;
        }
        let pieces = &owed.pieces;
        owed.places.iter_mut().for_each(|place| place.forget(pieces));
        let kept = owed.goes_into(owed.places.iter().flat_map(Place::turns).collect());
        if kept.contains(&false) {
            let mut kept = kept.into_iter();
            owed.pieces.retain(|_| kept.next() == Some(true));
            self.look_out();
        }
    }

    /// Notes anew what is to be looked out for, after some pieces are gone.
    fn look_out(&mut self) {
        let owed = &mut self.owed;
        owed.words = owed.pieces.iter().map(|piece| piece.words.len()).sum();
        let begun = owed.pieces.first().map_or(owed.now, |piece| piece.begun);
        while owed.old.front().is_some_and(|((_, until), _)| *until <= begun) {
            owed.old.pop_front();
        }
        owed.sources.fill(0);
        self.unmark();
        let sources: Vec<(usize, usize)> =
            self.owed.pieces.iter().flat_map(|piece| &piece.sources).copied().collect();
        sources.into_iter().for_each(|(at, end)| self.mark_source(at, end));
        let places: Vec<(usize, usize)> =
            self.owed.places.iter().map(|place| (place.low, place.high)).collect();
        places.into_iter().for_each(|(low, high)| self.mark_owed(low, high));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEPTHS: usize = 0x1_0400;
    const PICTURES: [usize; 3] = [0x4_0000, 0x6_5800, 0x8_B000];
    const TEXTURES: usize = 0x10_0000;
    const WIDTH: u64 = 320;

    /// Two of the RDP with a memory each, told the same: one draws at once, one later.
    struct Both {
        rdps: [Rdp; 2],
        rams: [Rdram; 2],
        random: u32,
    }

    impl Both {
        fn new(seed: u32) -> Self {
            let mut new = Self {
                rdps: [Rdp::new(), Rdp::new()],
                rams: [Rdram::new(), Rdram::new()],
                random: seed,
            };
            for at in 0..0x400 {
                new.write(TEXTURES + at * 8);
            }
            new.rams[1].owed.on = true;
            new
        }

        fn below(&mut self, most: u32) -> u32 {
            random(&mut self.random) as u32 % most
        }

        fn any(&mut self) -> u64 {
            (0..4).fold(0, |all, _| all << 16 | self.below(1 << 16) as u64)
        }

        fn write(&mut self, at: usize) {
            let bytes = self.any().to_be_bytes();
            self.rams.iter_mut().for_each(|ram| ram.write(at, bytes));
        }

        fn read(&mut self, at: usize) {
            let [now, later] = self.rams.each_mut().map(|ram| ram.read::<8>(at));
            assert_eq!(now, later, "{at:x}");
        }

        fn look<const N: usize>(&mut self, at: usize) {
            let [now, later] = self.rams.each_mut().map(|ram| ram.look::<N>(at));
            assert_eq!(now, later, "{at:x}");
        }

        fn tell(&mut self, words: &[u64]) {
            for word in words {
                for (rdp, ram) in self.rdps.iter_mut().zip(&mut self.rams) {
                    rdp.take(*word, ram);
                }
                assert_eq!(self.rdps[0].time(), self.rdps[1].time());
            }
        }

        fn color(&mut self, at: usize) {
            self.tell(&[0x3F << 56 | 2 << 51 | (WIDTH - 1) << 32 | at as u64]);
        }

        fn fill(&mut self, top: u64, bottom: u64) {
            let value = self.any() & 0xFFFF_FFFF;
            self.tell(&[
                0x2F << 56 | 3 << 52,
                0x37 << 56 | value,
                0x36 << 56 | (WIDTH - 1) << 46 | bottom << 34 | top << 2,
            ]);
        }

        /// Clears the depths and begins a picture, all of it or some.
        fn begin(&mut self, at: usize, whole: bool) {
            self.begin_with(at, whole, 239);
        }

        /// The same with depths cleared down to a line.
        fn begin_with(&mut self, at: usize, whole: bool, cleared: u64) {
            self.tell(&[
                0x3E << 56 | DEPTHS as u64,
                0x2D << 56 | WIDTH << 14 | 240 << 2,
            ]);
            self.color(DEPTHS);
            self.fill(0, cleared);
            self.color(at);
            let bottom = if whole { 239 } else { 100 };
            self.fill(0, bottom);
        }

        fn load(&mut self) {
            let from = TEXTURES + self.below(0x300) as usize * 8;
            self.tell(&[
                0x3D << 56 | 2 << 51 | from as u64,
                0x35 << 56 | 2 << 51 | 8 << 41 | 5 << 14 | 5 << 4,
                0x33 << 56 | 511 << 12,
            ]);
        }

        /// A primitive in any mode without random numbers and what the pixel before came to.
        fn shape(&mut self) {
            self.shape_with(0);
        }

        /// The same with some modes set.
        fn shape_with(&mut self, set: u64) {
            let cycle = (self.below(8) == 0) as u64;
            // Dithers without noise, and no random alpha.
            let modes = self.any() & 0xF_4000_FFFD & !(2 << 38) & !(2 << 36) | cycle << 52 | set;
            // The shade, the texture, and both.
            let combine = [0xFCFF_FFFF_FFFE_793C, 0xFCFF_FFFF_FFFC_F279, 0xFC12_1824_FF33_FFFF];
            let combine = combine[self.below(3) as usize];
            self.tell(&[0x2F << 56 | modes, combine]);
            let (left, top) = (self.below(250) as u64, self.below(180) as u64);
            let (right, bottom) = (left + self.below(69) as u64, top + self.below(59) as u64);
            if self.below(3) == 0 {
                let texture = self.any() & 0xFFFF_FFFF_0000_0000 | 0x0400_0400;
                self.tell(&[
                    0x24 << 56 | right << 46 | bottom << 34 | left << 14 | top << 2,
                    texture,
                ]);
                return;
            }
            let slope = |both: &mut Self| both.below(0x1_0000) as i32 as u64;
            let mut words = vec![
                0x0F << 56 | 1 << 55 | bottom << 34 | (top + bottom) / 2 << 18 | top << 2,
                right << 48 | slope(self),
                left << 48 | slope(self),
                right << 48 | slope(self),
            ];
            words.extend((0..18).map(|_| self.any() & 0x7FFF_7FFF_7FFF_7FFF));
            self.tell(&words);
        }

        fn is_same(&mut self) {
            self.rams[1].settle();
            assert!(!self.rams[1].owes());
            for at in (0..SIZE).step_by(2) {
                assert_eq!(self.rams[0].seen(at), self.rams[1].seen(at), "{at:x}");
            }
        }
    }

    #[test]
    fn what_is_put_off_comes_out_the_same() {
        let mut dropped = 0;
        for seed in 1..12 {
            let mut both = Both::new(seed);
            for turn in 0..9 {
                let whole = seed % 3 != 0 || both.below(2) == 0;
                both.begin(PICTURES[turn % 3], whole);
                let pieces = both.rams[1].owed.pieces.len();
                dropped += (turn >= 6 && (1..=6).contains(&pieces)) as u32;
                for _ in 0..12 {
                    if both.below(3) == 0 {
                        both.load();
                    }
                    both.shape();
                    if both.below(3) == 0 {
                        let at = TEXTURES + both.below(0x400) as usize * 8;
                        both.write(at);
                    }
                }
                match (seed % 4, turn) {
                    // Of a picture, of depths, and next to them.
                    (0, 4) => both.read(PICTURES[both.random as usize % 3] + 0x4008),
                    (1, 5) => both.read(DEPTHS + 0x8000),
                    (2, 4) => both.write(PICTURES[1] + 0x2008),
                    (3, 7) => both.write(DEPTHS - 0x100),
                    _ => {}
                }
            }
            both.is_same();
        }
        assert!(dropped > 10, "{dropped}");
    }

    /// A picture gone over by one primitive, in every way that could or could not cover it all.
    #[test]
    fn only_what_covers_a_picture_takes_the_place_of_the_last() {
        let (compare, alpha, smooth, look, force) = (1 << 4, 1, 1 << 3, 1 << 6, 1 << 14);
        // Over what was there: the color, times 0, and that times 1; and half of each.
        let (over, half) = (3 << 26 | 2 << 18, 1 << 22);
        let modes = [
            force | over,
            over,
            force | over | compare,
            force | over | alpha,
            force | over | smooth,
            force | half | look,
            over | smooth | look,
            1 << 52 | force | over,
            2 << 52,
            2 << 52 | alpha,
            3 << 52,
        ];
        let mut dropped = Vec::new();
        for (n, modes) in modes.into_iter().enumerate() {
            for last in [239, 200] {
                let mut both = Both::new(n as u32 + 1);
                both.begin(PICTURES[0], true);
                (0..8).for_each(|_| both.shape());
                both.begin(PICTURES[1], true);
                both.tell(&[
                    // What is nearer, and a color that half of all alphas are too low for.
                    0x2E << 56 | 0x7FFF << 16,
                    0x39 << 56 | 0x8040_2080,
                ]);
                both.load();
                both.color(PICTURES[0]);
                let before = both.rams[1].owed.pieces.len();
                both.tell(&[
                    0x2F << 56 | 3 << 38 | 3 << 36 | modes,
                    0xFCFF_FFFF_FFFC_F279,
                    0x24 << 56 | (WIDTH * 4 - 1) << 44 | (last * 4 + 3) << 32,
                    0x0400_0400,
                ]);
                // Has it look what is covered.
                both.color(PICTURES[2]);
                assert!(before > 0 && both.rams[1].owes());
                if both.rams[1].owed.pieces.len() <= before {
                    dropped.push((n, last));
                }
                both.is_same();
            }
        }
        assert_eq!(dropped, [0, 1, 7, 8, 10].map(|n| (n, 239)));
    }

    /// The depths of the picture before go on where they were not cleared.
    #[test]
    fn depths_may_be_from_long_before() {
        for seed in 1..12 {
            let mut both = Both::new(seed);
            // Not so many that it gives up.
            for turn in 0..6 {
                let cleared = if both.below(2) == 0 { 239 } else { both.below(200) as u64 };
                both.begin_with(PICTURES[turn % 3], true, cleared);
                (0..8).for_each(|_| both.shape());
            }
            assert!(both.rams[1].owes());
            both.is_same();
        }
    }

    /// Depths that are never cleared, drawn over what of the picture is gone by the end.
    #[test]
    fn depths_go_by_how_much_of_the_picture_was_covered() {
        for seed in 1..12 {
            let mut both = Both::new(seed);
            both.tell(&[0x3E << 56 | DEPTHS as u64, 0x2D << 56 | WIDTH << 14 | 240 << 2]);
            both.color(PICTURES[0]);
            both.fill(0, 239);
            both.color(PICTURES[1]);
            both.color(PICTURES[0]);
            for _ in 0..4 {
                // One that antialiases, compares and writes depths, or any.
                both.shape_with(1 << 3 | 1 << 4 | 1 << 5);
                both.shape();
            }
            both.color(PICTURES[1]);
            both.color(PICTURES[0]);
            both.fill(0, 239);
            both.color(PICTURES[1]);
            assert_eq!(both.rams[1].owed.pieces.len(), 3);
            both.is_same();
        }
    }

    /// The same where a picture is begun anew without another in between, and by depths from before.
    #[test]
    fn a_picture_goes_by_depths_that_went_by_the_last() {
        for seed in 1..60 {
            let mut both = Both::new(seed);
            both.begin(PICTURES[0], true);
            both.color(PICTURES[1]);
            both.color(PICTURES[0]);
            (0..4).for_each(|_| both.shape_with(1 << 3 | 1 << 4 | 1 << 5));
            both.fill(0, 239);
            (0..6).for_each(|_| both.shape_with(1 << 4));
            both.color(DEPTHS);
            both.fill(0, 239);
            both.color(PICTURES[1]);
            both.is_same();
        }
    }

    /// Pictures that are only covered in the end are dropped, if what goes by depths kept clear
    /// of what was not covered yet: as games have it that draw their borders last.
    #[test]
    fn a_picture_may_be_covered_late() {
        for (top, waiting) in [(20, 8), (4, PIECES)] {
            let mut both = Both::new(4);
            let mut most = 0;
            for turn in 0..20 {
                both.tell(&[0x3E << 56 | DEPTHS as u64, 0x2D << 56 | WIDTH << 14 | 240 << 2]);
                both.color(DEPTHS);
                both.fill(0, 239);
                both.color(PICTURES[turn % 3]);
                both.fill(8, 239);
                // Compares, writes and antialiases, by one depth for all of it.
                both.tell(&[
                    0x2E << 56 | 0x1000 << 16,
                    0x2F << 56 | 3 << 38 | 3 << 36 | 1 << 5 | 1 << 4 | 1 << 3 | 1 << 2,
                    0x24 << 56 | 200 << 46 | 60 << 34 | 9 << 14 | top << 2,
                    0x0400_0400,
                ]);
                both.fill(0, 7);
                most = most.max(both.rams[1].owed.pieces.len());
            }
            assert_eq!(most, waiting, "{top}");
            both.is_same();
        }
    }

    /// What a picture has that was drawn once and never gone over, as borders are, is drawn once.
    #[test]
    fn what_stays_from_long_before_keeps_nothing_waiting() {
        let mut both = Both::new(7);
        let mut first = Vec::new();
        for turn in 0..40 {
            let (top, bottom) = if turn < 3 { (0, 239) } else { (8, 231) };
            both.tell(&[0x3E << 56 | DEPTHS as u64, 0x2D << 56 | WIDTH << 14 | 240 << 2]);
            both.color(DEPTHS);
            both.fill(top, bottom);
            both.color(PICTURES[turn % 3]);
            both.fill(top, bottom);
            // Compares and writes, by one depth for all of it.
            both.tell(&[
                0x2E << 56 | 0x1000 << 16,
                0x2F << 56 | 3 << 38 | 3 << 36 | 1 << 5 | 1 << 4 | 1 << 2,
                0x24 << 56 | 200 << 46 | 60 << 34 | 9 << 14 | 20 << 2,
                0x0400_0400,
            ]);
            // The earliest that waits would be drawn first.
            if turn >= 12 {
                first.push(both.rams[1].owed.pieces[0].color);
            }
        }
        assert!(first.iter().all(|&turn| turn == first[0]), "{first:?}");
        // Those that are drawn are forgotten.
        both.rams[1].settle_within(2);
        let owed = &both.rams[1].owed;
        let past = owed.places.iter().flat_map(|place| &place.past);
        let waits = |turn: u64| owed.pieces.iter().any(|piece| piece.is_of(turn));
        assert!(both.rams[1].owes() && past.into_iter().all(|(turn, _)| waits(*turn)));
        both.is_same();
    }

    /// The CPU sees what it would if all was drawn at once, and all still waits after.
    #[test]
    fn the_cpu_may_look_at_a_line_or_two() {
        let mut ahead = 0;
        for seed in 1..25 {
            let mut both = Both::new(seed);
            for turn in 0..8 {
                let (whole, cleared) = (both.below(3) != 0, both.below(3) as u64 * 119);
                both.begin_with(PICTURES[turn % 3], whole, cleared);
                for _ in 0..8 {
                    both.load();
                    both.shape();
                    for _ in 0..40 {
                        let at = TEXTURES + both.below(0x400) as usize * 8;
                        both.write(at);
                    }
                }
                let place = if both.below(2) == 0 { DEPTHS } else { PICTURES[turn % 3] };
                for _ in 0..both.below(3) {
                    let at = place + both.below(320 * 240 * 2) as usize;
                    let waits = both.rams[1].owes();
                    match both.below(4) {
                        0 => both.look::<1>(at),
                        1 => both.look::<2>(at),
                        2 => both.look::<4>(at),
                        _ => both.look::<8>(at),
                    }
                    // The rest of the line.
                    let line = at - (at - place) % 640;
                    (0..640).step_by(8).for_each(|n| both.look::<8>(line + n));
                    assert_eq!(both.rams[1].owes(), waits);
                    ahead += waits as u32;
                    if both.below(3) == 0 {
                        // Over there.
                        both.shape();
                        both.fill(100, 239);
                        both.look::<2>(at);
                    }
                    if both.below(4) == 0 {
                        both.rams[1].settle_within(3);
                    }
                }
            }
            both.is_same();
        }
        assert!(ahead > 100, "{ahead}");
    }

    /// Of two pictures that lie over each other none can be drawn on its own.
    #[test]
    fn the_cpu_may_look_where_pictures_lie_over_each_other() {
        for seed in 1..60 {
            let mut both = Both::new(seed);
            for turn in 0..4 {
                both.begin(PICTURES[0] + turn % 2 * 0x1000, true);
                (0..6).for_each(|_| both.shape());
                let at = PICTURES[0] + 0x1000 + both.below(0x2_0000) as usize;
                (0..640).step_by(8).for_each(|n| both.look::<8>(at + n));
            }
            both.is_same();
        }
    }

    /// Depths that come to lie in another picture only by the first shape that compares them.
    #[test]
    fn the_cpu_may_look_where_depths_lie_in_another_picture() {
        let mut both = Both::new(1);
        both.tell(&[0x2D << 56 | 320 << 14 | 240 << 2, 0x3E << 56 | 0x1_0000]);
        both.color(0x1_1000);
        both.tell(&[0x2F << 56 | 3 << 52, 0x37 << 56 | 0xFFFC_FFFC]);
        both.tell(&[0x36 << 56 | 319 << 46 | 200 << 34]);
        both.color(0x8_0000);
        both.tell(&[0x2E << 56 | 0x1000 << 16, 0x2F << 56 | 3 << 38 | 3 << 36 | 1 << 4 | 1 << 2]);
        both.tell(&[0xFCFF_FFFF_FFFD_F6FB, 0xFA << 56 | 0x8888_88FF]);
        both.tell(&[0x24 << 56 | 320 << 46 | 200 << 34, 0]);
        both.look::<2>(0x8_0000 + 100 * 640 + 20);
        both.is_same();
    }

    /// From an odd address on, filling and shading go to bytes that are one apart.
    #[test]
    fn at_an_odd_address_nothing_is_gone_over() {
        let fill = [
            0x2F << 56 | 3 << 52,
            0x37 << 56 | 0x7777_7777,
            0x36 << 56 | 63 << 46 | 59 << 34,
        ];
        let shade = [
            0x2F << 56 | 3 << 38 | 3 << 36,
            0xFCFF_FFFF_FFFD_F6FB,
            0xFA << 56 | 0x2222_22FF,
            0x24 << 56 | 64 << 46 | 60 << 34,
            0,
        ];
        for [first, second] in [[&fill[..], &shade], [&shade[..], &fill]] {
            for size in [2, 3] {
                let mut both = Both::new(1);
                let color = |at: u64| 0x3F << 56 | size << 51 | 63 << 32 | at;
                both.tell(&[0x2D << 56 | 64 << 14 | 60 << 2, color(0x4_0001)]);
                both.tell(first);
                both.tell(&[color(0x8_0000)]);
                both.tell(&fill);
                both.tell(&[color(0x4_0001)]);
                both.tell(second);
                both.tell(&[color(0x8_0000)]);
                both.is_same();
            }
        }
    }

    /// A line that is wider than its picture ends in the next.
    #[test]
    fn the_cpu_may_look_where_a_line_goes_on_into_the_next() {
        let mut both = Both::new(8);
        both.begin(PICTURES[0], true);
        // One pixel more than there is, on ten lines.
        both.tell(&[0x37 << 56 | 0x7777_7777, 0x36 << 56 | 320 << 46 | 9 << 34]);
        both.look::<2>(PICTURES[0] + 10 * 640);
        both.look::<2>(PICTURES[0] + 9 * 640);
        both.is_same();
    }

    /// A block of a texture that is written over twice, with a look or some drawing between.
    #[test]
    fn a_texture_may_be_written_over_again_after_a_look() {
        for seed in 1..40 {
            for looks in [true, false] {
                let mut both = Both::new(seed);
                both.begin(PICTURES[0], true);
                (0..100).for_each(|_| both.tell(&[0x27 << 56]));
                (0..4).for_each(|_| {
                    both.load();
                    both.shape();
                });
                let all: Vec<usize> = (0..0x400).map(|n| TEXTURES + n * 8).collect();
                all.iter().for_each(|&at| both.write(at));
                if looks {
                    both.look::<2>(PICTURES[0] + 0x8000);
                } else {
                    both.rams[1].draw_first(50);
                }
                assert!(both.rams[1].owes());
                all.iter().rev().for_each(|&at| both.write(at));
                both.is_same();
            }
        }
    }

    /// Nothing is left of a look: neither in memory nor in what is known of it.
    #[test]
    fn a_look_leaves_no_trace() {
        for seed in 1..20 {
            let mut both = Both::new(seed);
            both.begin(PICTURES[0], true);
            (0..8).for_each(|_| both.shape());
            // And one of 8 bits a pixel, which are drawn another way.
            both.tell(&[0x3F << 56 | 1 << 51 | 319 << 32 | PICTURES[1] as u64]);
            both.fill(0, 239);
            (0..4).for_each(|_| both.shape());
            let ram = &mut both.rams[1];
            let all = |ram: &Rdram| {
                let bytes: Vec<_> = (0..SIZE).step_by(2).map(|at| ram.seen(at)).collect();
                (bytes, ram.notes(), ram.owed.sources.clone(), ram.owed.old.clone())
            };
            let before = all(ram);
            ram.look::<2>(PICTURES[0] + 100 * 640);
            ram.look::<2>(PICTURES[1] + 100 * 320);
            let after = all(ram);
            assert_eq!(ram.owed.looks, 2);
            assert!(after.0 == before.0, "bytes");
            assert!(after.1 == before.1, "notes");
            assert!(after.2 == before.2 && after.3 == before.3, "blocks of textures");
        }
    }

    #[test]
    fn a_cpu_that_looks_at_more_has_it_all_drawn() {
        let mut both = Both::new(6);
        both.begin(PICTURES[0], true);
        (0..8).for_each(|_| both.shape());
        for line in 0..=LOOKS {
            assert!(both.rams[1].owes());
            both.look::<4>(PICTURES[0] + line * 640 + 80);
        }
        assert!(!both.rams[1].owes());
        // The next ones at the first look, for a while.
        let mut waits = 0;
        for _ in 0..REST {
            both.color(PICTURES[1]);
            both.fill(0, 239);
            both.look::<4>(PICTURES[1]);
            waits += both.rams[1].owes() as usize;
            both.color(PICTURES[0]);
        }
        assert_eq!(waits, 1);
        both.is_same();
    }

    /// Of pictures that cover nothing for sure a few wait, and are drawn one after the other.
    #[test]
    fn what_never_is_gone_over_is_drawn_in_turn() {
        let mut both = Both::new(2);
        for turn in 0..40 {
            both.color(PICTURES[turn % 3]);
            both.shape_with(1 << 3);
            // Another image, of which only the last is kept.
            both.color(PICTURES[2] + 0x3_0000);
            both.fill(0, 9);
            both.color(PICTURES[0]);
            let waiting = both.rams[1].owed.pieces.len();
            assert!(waiting <= PIECES && (turn < 20 || waiting >= PIECES - 2), "{waiting}");
        }
        both.is_same();
    }

    /// Some of it drawn at any time leaves the rest as it was to be.
    #[test]
    fn a_part_of_it_can_be_drawn_first() {
        for seed in 1..12 {
            let mut both = Both::new(seed);
            for turn in 0..16 {
                let (whole, cleared) = (both.below(3) != 0, both.below(3) as u64 * 119);
                both.begin_with(PICTURES[turn % 3], whole, cleared);
                for _ in 0..8 {
                    both.load();
                    both.shape();
                    let at = TEXTURES + both.below(0x400) as usize * 8;
                    both.write(at);
                    if both.below(6) == 0 {
                        let frames = both.below(4) as usize + 1;
                        both.rams[1].settle_within(frames);
                    }
                }
            }
            assert!(both.rams[1].owes());
            // Every frame has its share.
            both.color(PICTURES[0]);
            for frames in (1..5).rev() {
                assert!(both.rams[1].owes());
                both.rams[1].settle_within(frames);
            }
            assert!(!both.rams[1].owes());
            both.is_same();
        }
    }

    #[test]
    fn a_picture_can_be_the_next_one_s_texture() {
        let mut both = Both::new(5);
        both.load();
        both.begin(PICTURES[0], true);
        both.shape();
        // Eight lines of it, which has it drawn.
        both.tell(&[
            0x3D << 56 | 2 << 51 | PICTURES[0] as u64,
            0x33 << 56 | 1023 << 12,
        ]);
        assert!(!both.rams[1].owes());
        both.begin(PICTURES[1], false);
        (0..20).for_each(|_| both.shape());
        assert!(both.rams[1].owes());
        both.is_same();
    }

    #[test]
    fn a_game_that_never_begins_anew_is_drawn_now_and_then() {
        let mut both = Both::new(9);
        both.begin(PICTURES[0], true);
        let mut most = 0;
        for _ in 0..WORDS / 20 {
            // Empty ones, for time's sake.
            both.tell(&[0x36 << 56 | 1 << 46 | 1 << 34 | 200 << 14 | 200 << 2]);
            both.tell(&[0x27 << 56; 24]);
            most = most.max(both.rams[1].owed.words);
        }
        assert!((WORDS..WORDS + 100).contains(&most), "{most}");
        both.is_same();
    }

    #[test]
    fn pictures_that_lie_over_each_other_are_all_drawn() {
        let mut both = Both::new(3);
        for turn in 0..8 {
            both.begin(PICTURES[0] + turn % 2 * 0x1000, true);
            (0..6).for_each(|_| both.shape());
        }
        both.is_same();
    }

    /// Time was told as it was put off, and must not pile up in what is kept.
    #[test]
    fn what_is_drawn_later_takes_no_time() {
        let mut both = Both::new(9);
        let list = [0xFF10_013F_0004_0000, 0x2D00_0000_0050_03C0, 0xEF30_0000_0000_0000];
        let fill = 0xF64F_C3BC_0000_0000;
        let [_, rdp] = &mut both.rdps;
        let [_, ram] = &mut both.rams;
        for word in list.into_iter().chain([fill; 8]) {
            rdp.take(word, ram);
        }
        ram.settle_within(2);
        assert!(ram.owes());
        assert!(ram.owed.pieces.iter_mut().all(|piece| piece.from.time() == 0));
        assert!(ram.owed.loaded());
        // What a state could not have.
        ram.owed.pieces[0].from.color.width = 0;
        assert!(!ram.owed.loaded());
        ram.owed.pieces[0].from.color.width = 320;
        ram.owed.pieces[0].begun = u64::MAX;
        assert!(!ram.owed.loaded());
    }
}
