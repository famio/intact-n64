//! The RSP's loads and stores: any address will do, and past the end is the start again.

use super::Rsp;
use super::decode::{Kind, Op};
use super::vector::{Vector, each};

/// Both memories; only the first 4 KB are in reach here.
pub type Memory = [u8; 0x2000];

fn bytes(v: &Vector) -> [u8; 16] {
    std::array::from_fn(|i| v[i / 2].to_be_bytes()[i & 1])
}

fn vector(bytes: &[u8; 16]) -> Vector {
    each(|i| u16::from_be_bytes([bytes[i * 2], bytes[i * 2 + 1]]))
}

/// Up to four lanes in a row, the first one lowest, with the bytes of each the other way round:
/// all at once, as the host has no reason to take them apart.
#[inline(always)]
fn swapped(row: u64) -> u64 {
    const LOW: u64 = 0x00FF_00FF_00FF_00FF;
    (row & LOW) << 8 | row >> 8 & LOW
}

/// `N` bytes in a row.
#[inline(always)]
pub fn read<const N: usize>(memory: &Memory, address: u32) -> [u8; N] {
    let at = address as usize & 0xFFF;
    if at + N <= 0x1000 {
        memory[at..at + N].try_into().unwrap()
    } else {
        std::array::from_fn(|i| memory[(at + i) & 0xFFF])
    }
}

#[inline(always)]
pub fn write<const N: usize>(memory: &mut Memory, address: u32, bytes: [u8; N]) {
    let at = address as usize & 0xFFF;
    if at + N <= 0x1000 {
        memory[at..at + N].copy_from_slice(&bytes);
    } else {
        for (i, byte) in bytes.into_iter().enumerate() {
            memory[(at + i) & 0xFFF] = byte;
        }
    }
}

impl Rsp {
    #[inline(always)]
    fn vector_address(&self, op: Op) -> u32 {
        self.r[op.rs as usize & 63].wrapping_add(op.imm)
    }

    /// Loads `N` bytes, which are `LANES` lanes, into a register from the element's byte on.
    #[inline(always)]
    fn load_row<const N: usize, const LANES: usize>(&mut self, memory: &Memory, op: Op) {
        let element = op.rd as usize & 15;
        if !element.is_multiple_of(N) {
            return self.load_bytes(memory, op, N);
        }
        let from: [u8; N] = read(memory, self.vector_address(op));
        let mut row = [0; 8];
        row[..N].copy_from_slice(&from);
        let row = swapped(u64::from_le_bytes(row));
        let to = &mut self.v[op.rt as usize & 31].as_chunks_mut::<LANES>().0[element / N];
        for (i, lane) in to.iter_mut().enumerate() {
            *lane = (row >> (i * 16)) as u16;
        }
    }

    /// The same for any element and number of bytes. What does not fit is left out.
    #[inline(never)]
    fn load_bytes(&mut self, memory: &Memory, op: Op, count: usize) {
        let address = self.vector_address(op);
        let element = op.rd as usize & 15;
        let v = &mut self.v[op.rt as usize & 31];
        let mut to = bytes(v);
        for (i, to) in to[element..].iter_mut().take(count).enumerate() {
            [*to] = read(memory, address.wrapping_add(i as u32));
        }
        *v = vector(&to);
    }

    /// Stores `N` bytes, which are `LANES` lanes, from the element's byte on, around the end.
    #[inline(always)]
    fn store_row<const N: usize, const LANES: usize>(&self, memory: &mut Memory, op: Op) {
        let element = op.rd as usize & 15;
        if !element.is_multiple_of(N) {
            return self.store_bytes(memory, op, N);
        }
        let from = &self.v[op.rt as usize & 31].as_chunks::<LANES>().0[element / N];
        let mut row = 0;
        for (i, lane) in from.iter().enumerate() {
            row |= (*lane as u64) << (i * 16);
        }
        let row = swapped(row).to_le_bytes();
        write(memory, self.vector_address(op), *row.first_chunk::<N>().unwrap());
    }

    /// The same for any element and number of bytes.
    #[inline(never)]
    fn store_bytes(&self, memory: &mut Memory, op: Op, count: usize) {
        let address = self.vector_address(op);
        let element = op.rd as usize & 15;
        let from = bytes(&self.v[op.rt as usize & 31]);
        for i in 0..count {
            write(memory, address.wrapping_add(i as u32), [from[(element + i) & 15]]);
        }
    }

    #[inline(always)]
    pub(super) fn load_vector(&mut self, memory: &Memory, op: Op) {
        let address = self.vector_address(op);
        let element = op.rd as usize & 15;
        match op.kind {
            Kind::Lbv => self.load_bytes(memory, op, 1),
            Kind::Lsv => self.load_row::<2, 1>(memory, op),
            Kind::Llv => self.load_row::<4, 2>(memory, op),
            Kind::Ldv => self.load_row::<8, 4>(memory, op),
            Kind::Lqv if address & 15 == 0 && element == 0 => {
                self.v[op.rt as usize & 31] = vector(&read(memory, address));
            }
            // Up to the end of the 16 bytes the address is in, and what is left of them there.
            Kind::Lqv | Kind::Lrv => {
                let from: [u8; 16] = read(memory, address & !15);
                let into = address as usize & 15;
                let v = &mut self.v[op.rt as usize & 31];
                let mut to = bytes(v);
                match op.kind {
                    Kind::Lqv => {
                        for (to, from) in to[element..].iter_mut().zip(&from[into..]) {
                            *to = *from;
                        }
                    }
                    _ => {
                        for (to, from) in to[element..].iter_mut().skip(16 - into).zip(from) {
                            *to = from;
                        }
                    }
                }
                *v = vector(&to);
            }
            // A byte to each lane, from the 16 bytes after a multiple of eight, turned.
            _ => {
                let from: [u8; 16] = read(memory, address & !7);
                let turn = (address as usize & 7).wrapping_sub(element);
                let byte = |at: usize| from[turn.wrapping_add(at) & 15] as u16;
                let v = &mut self.v[op.rt as usize & 31];
                match op.kind {
                    Kind::Lpv => *v = each(|i| byte(i) << 8),
                    Kind::Luv => *v = each(|i| byte(i) << 7),
                    Kind::Lhv => *v = each(|i| byte(i * 2) << 7),
                    // Every fourth byte, twice over; and only eight bytes of the outcome stay.
                    _ => {
                        let places = [element * 2, 4, 8, 12, 8, 12, 0, 4];
                        let all = bytes(&places.map(|at| byte(at) << 7));
                        let mut to = bytes(v);
                        let end = (element + 8).min(16);
                        to[element..end].copy_from_slice(&all[element..end]);
                        *v = vector(&to);
                    }
                }
            }
        }
    }

    /// LTV: a lane each of eight registers in a row, down a diagonal.
    #[inline(never)]
    pub(super) fn load_diagonal(&mut self, memory: &Memory, op: Op) {
        let address = self.vector_address(op);
        let from: [u8; 16] = read(memory, address & !7);
        let element = op.rd as usize & 15;
        let turn = (address as usize & 8) + element;
        for lane in 0..8 {
            let at = turn + lane * 2;
            self.v[op.rt as usize & 24 | (element / 2 + lane) & 7][lane] =
                u16::from_be_bytes([from[at & 15], from[(at + 1) & 15]]);
        }
    }

    #[inline(always)]
    pub(super) fn store_vector(&mut self, memory: &mut Memory, op: Op) {
        let address = self.vector_address(op);
        let element = op.rd as usize & 15;
        let v = &self.v[op.rt as usize & 31];
        // Within the 16 bytes after a multiple of eight.
        let turned = |at: usize| (address & !7).wrapping_add(((address & 7) + at as u32) % 16);
        match op.kind {
            Kind::Sbv => self.store_bytes(memory, op, 1),
            Kind::Ssv => self.store_row::<2, 1>(memory, op),
            Kind::Slv => self.store_row::<4, 2>(memory, op),
            Kind::Sdv => self.store_row::<8, 4>(memory, op),
            Kind::Sqv if address & 15 == 0 && element == 0 => {
                let mut row = [0; 16];
                for (to, lane) in row.as_chunks_mut::<2>().0.iter_mut().zip(v) {
                    *to = lane.to_be_bytes();
                }
                write(memory, address, row);
            }
            Kind::Sqv if address & 15 == 0 => self.store_bytes(memory, op, 16),
            Kind::Sqv | Kind::Srv => {
                let from = bytes(v);
                let into = address as usize & 15;
                let (range, base) = match op.kind {
                    Kind::Sqv => (0..16 - into, address),
                    _ => (16 - into..16, address.wrapping_sub(16)),
                };
                for i in range {
                    write(memory, base.wrapping_add(i as u32), [from[(element + i) & 15]]);
                }
            }
            // The lanes' upper bytes, or the eight bits below the sign; past the last lane the
            // two change places.
            Kind::Spv | Kind::Suv => {
                let first = if op.kind == Kind::Spv { 8 } else { 7 };
                let row: [u8; 8] = std::array::from_fn(|i| {
                    let at = element + i;
                    let shift = if at & 8 == 0 { first } else { 15 - first };
                    (v[at & 7] >> shift) as u8
                });
                write(memory, address, row);
            }
            Kind::Shv => {
                let from = bytes(v);
                for i in 0..8 {
                    let at = element + i * 2;
                    let lane = u16::from_be_bytes([from[at & 15], from[(at + 1) & 15]]);
                    write(memory, turned(i * 2), [(lane >> 7) as u8]);
                }
            }
            // Four lanes of one half, for the elements that make sense to the hardware.
            Kind::Sfv => {
                let first = match element {
                    0 | 15 => Some(0),
                    1 => Some(6),
                    4 => Some(1),
                    5 => Some(7),
                    8 => Some(4),
                    11 => Some(3),
                    12 => Some(5),
                    _ => None,
                };
                for i in 0..4 {
                    let lane = first.map_or(0, |first| v[first & 4 | (first + i) & 3]);
                    write(memory, turned(i * 4), [(lane >> 7) as u8]);
                }
            }
            // SWV: all of it, turned.
            _ => {
                let from = bytes(v);
                for i in 0..16 {
                    write(memory, turned(i), [from[(element + i) & 15]]);
                }
            }
        }
    }

    /// STV: LTV the other way.
    #[inline(never)]
    pub(super) fn store_diagonal(&mut self, memory: &mut Memory, op: Op) {
        let address = self.vector_address(op);
        let element = op.rd as usize & 15;
        let turn = address as usize & 8;
        for i in 0..16 {
            let lane = ((i + turn) / 2) & 7;
            // The register is the lane's, less what the address and the element turn it by.
            let register = (i / 2).wrapping_sub(turn / 2).wrapping_add(element / 2) & 7;
            let byte = self.v[op.rt as usize & 24 | register][lane].to_be_bytes()[i & 1];
            write(memory, (address & !7).wrapping_add(((address & 15) + i as u32) % 16), [byte]);
        }
    }
}
