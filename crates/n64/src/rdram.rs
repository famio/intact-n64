//! The main memory: 4 MB, with the Expansion Pak's 4 MB always in.

use std::ops::Range;

use intact_state::{Layout, Reader, Snapshot, StateError};

use crate::cpu::decode::Op;
use crate::rdp::owed::Owed;

pub const SIZE: usize = 0x80_0000;
const PAGE: usize = 12;

/// What is known of the pages, see `Rdram`.
#[derive(PartialEq)]
pub(crate) struct Notes {
    pages: Box<[u8; SIZE >> PAGE]>,
    written: Box<[u64; SIZE >> PAGE]>,
    touched: Vec<usize>,
}

/// Its bytes, big-endian; and beside them what the CPU made of those it ran as code.
pub struct Rdram {
    bytes: Box<[u8; SIZE]>,
    /// Each word as an instruction, or `Op::UNKNOWN` until it runs, or once it changed.
    ops: Box<[Op; SIZE / 4]>,
    /// The ninth bit of each byte, two for each halfword, that only the RDP sees. A store of the
    /// CPU's or a DMA leaves the halfword's lowest bit in both; kept for pages it drew on alone.
    hidden: Box<[u8; SIZE / 2]>,
    /// What pages of 4 KB have besides their bytes: any `ops`, any `hidden`; whether something
    /// else wrote there since the RDP drew last; and whether it is still to draw there, or by
    /// textures from there.
    pages: Box<[u8; SIZE >> PAGE]>,
    /// What something else wrote on what the RDP drew, since the last `forget_written`: a bit for
    /// each 64 bytes of a page, and the pages that have any.
    written: Box<[u64; SIZE >> PAGE]>,
    touched: Vec<usize>,
    /// What the RDP is still to draw.
    pub owed: Owed,
}

const CODE: u8 = 1;
const DRAWN: u8 = 2;
const WRITTEN: u8 = 4;
const OWED: u8 = 8;
const SOURCE: u8 = 16;

fn boxed<T: Clone, const N: usize>(value: T) -> Box<[T; N]> {
    vec![value; N].into_boxed_slice().try_into().ok().unwrap()
}

impl Rdram {
    pub fn new() -> Self {
        Self { bytes: boxed(0), ops: boxed(Op::UNKNOWN), hidden: boxed(0), pages: boxed(0), written: boxed(0), touched: Vec::new(), owed: Owed::default() }
    }

    /// The `N` bytes at `at`, which wraps at the memory's end and is taken as a multiple of `N`.
    #[inline(always)]
    pub fn read<const N: usize>(&mut self, at: usize) -> [u8; N] {
        let at = at & (SIZE - 1) & !(N - 1);
        if self.pages[at >> PAGE] & OWED != 0 {
            self.asked(at, N, false);
        }
        self.peek(at)
    }

    /// The same for the CPU, that may look at a few pixels without having all of it drawn.
    #[inline(always)]
    pub fn look<const N: usize>(&mut self, at: usize) -> [u8; N] {
        let at = at & (SIZE - 1) & !(N - 1);
        if self.pages[at >> PAGE] & OWED != 0 {
            return self.looked_at(at);
        }
        self.peek(at)
    }

    #[inline(never)]
    fn looked_at<const N: usize>(&mut self, at: usize) -> [u8; N] {
        if self.is_owed(at, N) {
            if let Some(bytes) = self.look_ahead(at) {
                return bytes;
            }
            self.settle();
        }
        self.peek(at)
    }

    /// The same as they are, though there may be something still to be drawn.
    #[inline(always)]
    pub fn peek<const N: usize>(&self, at: usize) -> [u8; N] {
        let at = at & (SIZE - 1) & !(N - 1);
        self.bytes[at..at + N].try_into().unwrap()
    }

    #[inline(always)]
    pub fn write<const N: usize>(&mut self, at: usize, value: [u8; N]) {
        let at = at & (SIZE - 1) & !(N - 1);
        let page = self.pages[at >> PAGE];
        if page & (OWED | SOURCE) != 0 {
            self.asked(at, N, true);
        }
        self.bytes[at..at + N].copy_from_slice(&value);
        if page != 0 {
            self.changed(at, N);
        }
    }

    /// Draws first what was put off, if a read or a write is for where that matters.
    #[inline(never)]
    fn asked(&mut self, at: usize, length: usize, write: bool) {
        if self.is_owed(at, length) {
            self.settle();
        } else if write {
            self.keep_source(at);
        }
    }

    /// Writes for a DMA, whose addresses go on past the memory's end, where nothing is.
    #[inline(always)]
    pub fn receive<const N: usize>(&mut self, at: u32, value: [u8; N]) {
        if (at as usize) < SIZE {
            self.write(at as usize, value);
        }
    }

    pub fn word(&mut self, at: usize) -> u32 {
        u32::from_be_bytes(self.read(at))
    }

    /// Eight bytes hold two instructions, and no store is longer.
    #[inline(never)]
    fn changed(&mut self, at: usize, length: usize) {
        let word = at >> 3 << 1;
        self.ops[word] = Op::UNKNOWN;
        self.ops[word + 1] = Op::UNKNOWN;
        if self.pages[at >> PAGE] & DRAWN != 0 {
            if self.written[at >> PAGE] == 0 {
                self.touched.push(at >> PAGE);
            }
            self.written[at >> PAGE] |= 1 << (at >> 6 & 63);
            self.pages[at >> PAGE] |= WRITTEN;
            for half in at / 2..(at + length).div_ceil(2) {
                self.hidden[half] = self.plain(half);
            }
        }
    }

    /// The hidden bits of a halfword stored without them.
    fn plain(&self, half: usize) -> u8 {
        (self.bytes[half * 2 + 1] & 1) * 3
    }

    /// The halfword at `at` with its hidden bits. Past the memory's end there is nothing.
    #[inline(always)]
    pub fn seen(&self, at: usize) -> (u16, u8) {
        if at >= SIZE {
            return (0, 0);
        }
        let value = u16::from_be_bytes(self.peek(at));
        let drawn = self.pages[at >> PAGE] & DRAWN != 0;
        (value, if drawn { self.hidden[at / 2] } else { (value & 1) as u8 * 3 })
    }

    /// Writes a halfword with its hidden bits.
    #[inline(always)]
    pub fn draw(&mut self, at: usize, value: u16, hidden: u8) {
        if at >= SIZE {
            return;
        }
        if self.pages[at >> PAGE] != DRAWN {
            self.open(at);
        }
        let half = at / 2;
        self.bytes[half * 2..half * 2 + 2].copy_from_slice(&value.to_be_bytes());
        self.hidden[half] = hidden;
    }

    /// Whole halfwords around `range`, as far as there are any, with their hidden bits.
    pub(crate) fn copy_lines(&self, range: Range<usize>) -> (usize, Vec<u8>, Vec<u8>) {
        let (from, to) = (range.start.min(SIZE) / 2, range.end.min(SIZE).div_ceil(2));
        (from, self.bytes[from * 2..to * 2].to_vec(), self.hidden[from..to].to_vec())
    }

    /// Puts those back, as if nothing had been written there since.
    pub(crate) fn put_back(&mut self, (from, bytes, hidden): (usize, Vec<u8>, Vec<u8>)) {
        self.bytes[from * 2..][..bytes.len()].copy_from_slice(&bytes);
        self.hidden[from..][..hidden.len()].copy_from_slice(&hidden);
    }

    /// Eight halfwords from `at` on, with their hidden bits.
    #[inline(always)]
    pub fn seen_all(&self, at: usize) -> ([u16; 8], [u8; 8]) {
        let both = at.min(SIZE - 1) >> PAGE == (at + 15) >> PAGE;
        if !both {
            let all: [_; 8] = std::array::from_fn(|n| self.seen(at + n * 2));
            return (all.map(|(value, _)| value), all.map(|(_, hidden)| hidden));
        }
        let half = at / 2;
        let bytes: &[u8; 16] = self.bytes[half * 2..][..16].try_into().unwrap();
        let values = std::array::from_fn(|n| u16::from_be_bytes([bytes[n * 2], bytes[n * 2 + 1]]));
        let drawn = self.pages[at >> PAGE] & DRAWN != 0;
        let hidden = if drawn {
            self.hidden[half..half + 8].try_into().unwrap()
        } else {
            values.map(|value| (value & 1) as u8 * 3)
        };
        (values, hidden)
    }

    /// Writes those of eight halfwords from `at` on whose `live` has all ones.
    #[inline(always)]
    pub fn draw_all(&mut self, at: usize, values: &[u16; 8], hidden: &[u8; 8], live: &[u16; 8]) {
        let page = at >> PAGE;
        if at.min(SIZE - 1) >> PAGE != (at + 15) >> PAGE || self.pages[page] != DRAWN {
            for n in 0..8 {
                if live[n] != 0 {
                    self.draw(at + n * 2, values[n], hidden[n]);
                }
            }
            return;
        }
        let half = at / 2;
        let bytes: &mut [u8; 16] = (&mut self.bytes[half * 2..][..16]).try_into().unwrap();
        for n in 0..8 {
            let old = u16::from_be_bytes([bytes[n * 2], bytes[n * 2 + 1]]);
            let new = (values[n] & live[n] | old & !live[n]).to_be_bytes();
            (bytes[n * 2], bytes[n * 2 + 1]) = (new[0], new[1]);
        }
        let there: &mut [u8; 8] = (&mut self.hidden[half..half + 8]).try_into().unwrap();
        for n in 0..8 {
            there[n] = hidden[n] & live[n] as u8 | there[n] & !live[n] as u8;
        }
    }

    /// Writes halfwords from `at` up to `end`, those at even places and those at odd ones, each
    /// with its lowest bit in both of the hidden ones.
    pub fn draw_over(&mut self, mut at: usize, end: usize, values: [u16; 2]) {
        let end = end.min(SIZE);
        if at & 2 != 0 && at < end {
            self.draw(at, values[1], (values[1] & 1) as u8 * 3);
            at += 2;
        }
        let ([a, b], [c, d]) = (values[0].to_be_bytes(), values[1].to_be_bytes());
        let hidden = values.map(|value| (value & 1) as u8 * 3);
        while at + 3 < end {
            if self.pages[at >> PAGE] != DRAWN {
                self.open(at);
            }
            let to = (((at >> PAGE) + 1) << PAGE).min(end & !3);
            self.bytes[at..to].as_chunks_mut::<4>().0.fill([a, b, c, d]);
            self.hidden[at / 2..to / 2].as_chunks_mut::<2>().0.fill(hidden);
            at = to;
        }
        if at + 1 < end {
            self.draw(at, values[0], hidden[0]);
        }
    }

    /// Makes the page at `at` one the RDP draws on.
    #[inline(never)]
    fn open(&mut self, at: usize) {
        let page = at >> PAGE;
        if self.pages[page] & CODE != 0 {
            self.ops[page << (PAGE - 2)..][..1 << (PAGE - 2)].fill(Op::UNKNOWN);
        }
        if self.pages[page] & DRAWN == 0 {
            for half in page << (PAGE - 1)..(page + 1) << (PAGE - 1) {
                self.hidden[half] = self.plain(half);
            }
        }
        self.pages[page] = self.pages[page] & (OWED | SOURCE) | DRAWN;
    }

    /// Marks the pages from `at` to `end` as ones still to be drawn on. For the rest they count as
    /// drawn on already.
    pub(crate) fn mark_owed(&mut self, at: usize, end: usize) {
        for page in at >> PAGE..end.div_ceil(1 << PAGE) {
            if self.pages[page] & !SOURCE != OWED | DRAWN {
                self.open(page << PAGE);
                self.pages[page] |= OWED;
            }
        }
    }

    pub(crate) fn mark_page_sources(&mut self, at: usize, end: usize) {
        self.pages[at >> PAGE..end.div_ceil(1 << PAGE)].iter_mut().for_each(|page| *page |= SOURCE);
    }

    /// Forgets what is to be drawn where.
    pub(crate) fn unmark(&mut self) {
        self.pages.iter_mut().for_each(|page| *page &= !(OWED | SOURCE));
    }

    /// All that is known of the pages, for `put_back_notes`.
    pub(crate) fn notes(&self) -> Notes {
        Notes {
            pages: self.pages.clone(),
            written: self.written.clone(),
            touched: self.touched.clone(),
        }
    }

    pub(crate) fn put_back_notes(&mut self, notes: Notes) {
        Notes { pages: self.pages, written: self.written, touched: self.touched } = notes;
    }

    /// The pages where something else than the RDP wrote on what that drew.
    pub(crate) fn touched(&self) -> impl Iterator<Item = Range<usize>> {
        self.touched.iter().map(|page| page << PAGE..(page + 1) << PAGE)
    }

    /// Whether it did within the 64 bytes that `at` is in.
    pub(crate) fn is_written(&self, at: usize) -> bool {
        at < SIZE && self.written[at >> PAGE] >> (at >> 6 & 63) & 1 != 0
    }

    pub(crate) fn forget_written(&mut self) {
        for page in self.touched.drain(..) {
            self.written[page] = 0;
        }
    }

    /// Has the writes from `at` to `end` noted, as if the RDP had drawn there. What is there now
    /// still counts as written by others (see `is_drawn`).
    pub(crate) fn watch(&mut self, at: usize, end: usize) {
        for page in at >> PAGE..end.min(SIZE).div_ceil(1 << PAGE) {
            if self.pages[page] & DRAWN == 0 {
                self.open(page << PAGE);
                self.pages[page] |= WRITTEN;
            }
        }
    }

    /// Whether the RDP drew on all the pages from `at` to `end`: only there are writes noted.
    pub(crate) fn is_watched(&self, at: usize, end: usize) -> bool {
        end <= SIZE && (at >> PAGE..=(end - 1) >> PAGE).all(|page| self.pages[page] & DRAWN != 0)
    }

    /// Whether what is in `length` bytes from `at` on is the RDP's, by and large.
    pub fn is_drawn(&self, at: usize, length: usize) -> bool {
        let pages = &self.pages[at.min(SIZE) >> PAGE..(at + length).min(SIZE).div_ceil(1 << PAGE)];
        let drawn = pages.iter().filter(|&&page| page & (DRAWN | WRITTEN) == DRAWN).count();
        !pages.is_empty() && drawn * 4 >= pages.len() * 3
    }

    /// The instruction at `at`, or `Op::UNKNOWN` until `decode` was there.
    #[inline(always)]
    pub fn op(&self, at: usize) -> Op {
        self.ops[at >> 2 & (SIZE / 4 - 1)]
    }

    #[cold]
    #[inline(never)]
    pub fn decode(&mut self, at: usize) {
        let at = at & (SIZE - 1);
        self.ops[at >> 2] = Op::decode(self.word(at));
        self.pages[at >> PAGE] |= CODE;
    }
}

/// The bytes, the hidden bits of the pages that have some, four halfwords in a byte, and which
/// pages those are.
impl Snapshot for Rdram {
    fn layout(out: &mut String) {
        <((Vec<u8>, Vec<u8>), Vec<bool>)>::layout(out);
    }

    fn save_to(&self, out: &mut Vec<u8>) {
        let drawn: Vec<bool> = self.pages.iter().map(|page| page & DRAWN != 0).collect();
        let hidden = self.hidden.chunks(1 << (PAGE - 1)).zip(&drawn).filter(|(_, drawn)| **drawn);
        let hidden: Vec<u8> = hidden
            .flat_map(|(page, _)| page.as_chunks::<4>().0)
            .map(|&[a, b, c, d]| a | b << 2 | c << 4 | d << 6)
            .collect();
        (self.bytes.len() as u32).save_to(out);
        out.extend_from_slice(&self.bytes[..]);
        hidden.save_to(out);
        drawn.save_to(out);
    }

    fn load_from(&mut self, r: &mut Reader, from: &Layout) -> Result<(), StateError> {
        let ((mut bytes, mut hidden), mut drawn) =
            ((Vec::new(), Vec::<u8>::new()), Vec::new());
        ((&mut bytes, &mut hidden), &mut drawn).load_from(r, from)?;
        let bytes: Box<[u8]> = Vec::into_boxed_slice(bytes);
        self.bytes = bytes.try_into().map_err(|_| StateError::Corrupt)?;
        self.ops.fill(Op::UNKNOWN);
        const PACKED: usize = 1 << (PAGE - 3);
        let pages = drawn.iter().filter(|&&drawn| drawn).count();
        if drawn.len() != self.pages.len() || hidden.len() != pages * PACKED {
            return Err(StateError::Corrupt);
        }
        let mut hidden = hidden.chunks(PACKED);
        for (page, &drawn) in drawn.iter().enumerate() {
            self.pages[page] = if drawn { DRAWN } else { 0 };
            if drawn {
                let halves = self.hidden[page << (PAGE - 1)..].as_chunks_mut::<4>().0;
                for (four, packed) in halves.iter_mut().zip(hidden.next().unwrap()) {
                    *four = [0, 2, 4, 6].map(|at| packed >> at & 3);
                }
            }
        }
        Ok(())
    }
}
