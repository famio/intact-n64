//! The texture memory: loading it, and taking texels out of it.

use intact_state::snapshot;

use super::modes::{Modes, Table};
use super::{Colors, Half, Image, LANES, Lane, bits, mask, select};
use crate::rdram::Rdram;

/// Where the second half starts, which has the color tables, and the other half of each texel of
/// 32 bits.
const UPPER: usize = 0x800;

const YUV: u32 = 1;
const IA: u32 = 3;

/// One coordinate of a tile.
#[derive(Clone, Copy, Default)]
struct Axis {
    clamp: bool,
    mirror: bool,
    mask: u32,
    shift: u32,
    /// The first texel and the last, in quarters.
    low: i32,
    high: i32,
}
snapshot!(Axis {
    clamp: bool,
    mirror: bool,
    mask: u32,
    shift: u32,
    low: i32,
    high: i32,
});

#[derive(Clone, Copy, Default)]
struct Tile {
    format: u32,
    /// 4 bits a texel, 8, 16 or 32.
    size: u32,
    /// Bytes a line has.
    line: usize,
    at: usize,
    palette: u32,
    s: Axis,
    t: Axis,
}
snapshot!(Tile {
    format: u32,
    size: u32,
    line: usize,
    at: usize,
    palette: u32,
    s: Axis,
    t: Axis,
});

#[derive(Clone)]
pub struct Texture {
    memory: Box<[u8; 0x1000]>,
    tiles: [Tile; 8],
    /// K0 to K3, for YUV.
    pub convert: [i32; 4],
    /// The least a texture is made smaller, for the choice of its level.
    pub smallest: i32,
}
snapshot!(Texture {
    memory: Box<[u8; 0x1000]>,
    tiles: [Tile; 8],
    convert: [i32; 4],
    smallest: i32,
});

/// How a texel is stored, and so what makes a color of it.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    I4,
    Ia4,
    I8,
    Ia8,
    Rgba16,
    Ia16,
    Rgba32,
    Yuv,
    /// An index into a table: of 4 bits, of 8, or the upper 8 of 16.
    Index4,
    Index8,
    Index16,
}

impl Axis {
    /// Which two texels a coordinate (with 5 bits of fraction) is between, and where.
    #[inline(never)]
    fn place(&self, at: &Half, out: &mut [Half; 3]) {
        let (left, right) = if self.shift > 10 { (16 - self.shift, 0) } else { (0, self.shift) };
        let clamps = mask(self.clamp || self.mask == 0);
        let last = (((self.high >> 2) - (self.low >> 2)) & 0x3FF) as i16;
        let within = if self.mask == 0 { 0x3FF } else { (1 << self.mask.min(10)) - 1 };
        let mirror = (self.mirror && self.mask != 0) as i16;
        let turn = self.mask.min(10);
        let (low, high) = ((self.low << 3) as i16, self.high as i16);
        let [first, second, part] = out;
        for n in 0..LANES {
            let at = at[n] << left >> right;
            // What does not fit is above the bits that count.
            let inside = at.wrapping_sub(low);
            let below = clamps & mask(at < low);
            let beyond = clamps & mask(at >> 3 >= high);
            let texel = (inside >> 5 & !below & !beyond) | last & beyond;
            let wrap = |texel: i16| (texel ^ -(texel >> turn & mirror)) & within;
            first[n] = wrap(texel);
            second[n] = wrap(texel + 1);
            part[n] = inside & 31 & !below & !beyond;
        }
    }
}

impl Tile {
    fn kind(&self, table: Table) -> Kind {
        let indexed = table != Table::None;
        match self.size {
            0 if indexed => Kind::Index4,
            1 if indexed => Kind::Index8,
            _ if indexed => Kind::Index16,
            0 if self.format == IA => Kind::Ia4,
            0 => Kind::I4,
            1 if self.format == IA => Kind::Ia8,
            1 => Kind::I8,
            2 if self.format == YUV => Kind::Yuv,
            2 if self.format >= IA => Kind::Ia16,
            2 => Kind::Rgba16,
            _ => Kind::Rgba32,
        }
    }

    /// Each half of the memory has two of a texel's four bytes, or the colors and the brightness.
    fn split(&self) -> bool {
        self.size == 3 || self.format == YUV && self.size == 2
    }
}

/// Which three of the four texels around a place it is between: those of the half of the square it
/// is in. It is `x` and `y` away from one, towards those beside it and below, or above.
#[derive(Default)]
struct Corners {
    near_s: Half,
    far_s: Half,
    near_t: Half,
    far_t: Half,
    x: Half,
    y: Half,
}

impl Corners {
    #[inline(never)]
    fn find(&mut self, [s0, s1, right]: &[Half; 3], [t0, t1, down]: &[Half; 3]) {
        for n in 0..LANES {
            let beyond = mask(right[n] + down[n] >= 32);
            self.near_s[n] = select(beyond, s1[n], s0[n]);
            self.far_s[n] = select(beyond, s0[n], s1[n]);
            self.near_t[n] = select(beyond, t1[n], t0[n]);
            self.far_t[n] = select(beyond, t0[n], t1[n]);
            self.x[n] = select(beyond, 32 - right[n], right[n]);
            self.y[n] = select(beyond, 32 - down[n], down[n]);
        }
    }
}

/// From one color towards two others, `x` and `y` 32nds of the way.
#[inline(never)]
fn mix(near: &Colors, beside: &Colors, below: &Colors, x: &Half, y: &Half, out: &mut Colors) {
    for part in 0..4 {
        let (from, out) = (&near[part], &mut out[part]);
        let (beside, below) = (&beside[part], &below[part]);
        for n in 0..LANES {
            let by = x[n] * (beside[n] - from[n]) + y[n] * (below[n] - from[n]);
            out[n] = from[n] + ((by + 0x10) >> 5);
        }
    }
}

/// A texel as it is stored, or as the table has it: 16 bits, and 16 more of the largest.
type Stored = [[u16; LANES]; 2];

/// The colors that `f` makes of what is stored.
#[inline(never)]
fn colors(stored: &Stored, out: &mut Colors, f: impl Fn(u16, u16) -> [u16; 4]) {
    let [r, g, b, a] = out;
    for n in 0..LANES {
        [r[n], g[n], b[n], a[n]] = f(stored[0][n], stored[1][n]).map(|part| part as i16);
    }
}

/// The color a halfword stands for.
#[inline(always)]
fn rgba16(value: u16, _: u16) -> [u16; 4] {
    let (r, g, b) = (value >> 11, value >> 6 & 31, value >> 1 & 31);
    [r << 3 | r >> 2, g << 3 | g >> 2, b << 3 | b >> 2, (value & 1) * 0xFF]
}

#[inline(always)]
fn gray(value: u16, alpha: u16) -> [u16; 4] {
    [value, value, value, alpha]
}

/// Where in memory texels are, by a tile's bytes a texel, in halves: each eight bytes of an odd
/// line are the other way round.
#[inline(never)]
fn addresses(tile: &Tile, halves: u32, s: &Half, t: &Half, out: &mut [u16; LANES]) {
    let (at, line) = (tile.at as u16, tile.line as u16);
    for n in 0..LANES {
        let (s, t) = (s[n] as u16, t[n] as u16);
        let across = s << halves >> 1;
        out[n] = at.wrapping_add(line.wrapping_mul(t)).wrapping_add(across) ^ (t & 1) << 2;
    }
}

impl Texture {
    pub fn new() -> Self {
        Self {
            memory: Box::new([0; 0x1000]),
            tiles: [Tile::default(); 8],
            convert: [0; 4],
            smallest: 0,
        }
    }

    /// Whether a state left it as commands can.
    pub fn sane(&self) -> bool {
        let axis = |axis: &Axis| {
            axis.mask <= 15
                && axis.shift <= 15
                && (0..0x1000).contains(&axis.low)
                && (0..0x1000).contains(&axis.high)
        };
        let tile = |tile: &Tile| {
            tile.format <= 7
                && tile.size <= 3
                && tile.line <= 0xFF8
                && tile.at <= 0xFF8
                && tile.palette <= 15
                && axis(&tile.s)
                && axis(&tile.t)
        };
        self.tiles.iter().all(tile)
            && self.convert.iter().all(|k| (-0x100..0x100).contains(k))
            && (0..32).contains(&self.smallest)
    }

    /// The memory for a scene.
    pub fn words(&self) -> impl Iterator<Item = u32> {
        self.memory.as_chunks().0.iter().map(|&word| u32::from_be_bytes(word))
    }

    /// The tiles for a scene, eight words each.
    pub fn tiles(&self) -> impl Iterator<Item = u32> {
        self.tiles.iter().flat_map(|tile| {
            let Tile { format, size, line, at, palette, s, t } = *tile;
            let axis = |axis: Axis| {
                let Axis { clamp, mirror, mask, shift, low, high } = axis;
                let ways = shift | mask << 4 | (mirror as u32) << 8 | (clamp as u32) << 9;
                [ways, low as u32 | (high as u32) << 16]
            };
            let ([s, s_ends], [t, t_ends]) = (axis(s), axis(t));
            let kind = format | size << 4 | palette << 8;
            [kind, line as u32 | (at as u32) << 16, s, s_ends, t, t_ends, 0, 0]
        })
    }

    pub fn set_tile(&mut self, tile: usize, word: u64) {
        let tile = &mut self.tiles[tile];
        tile.format = bits(word, 53, 3) as u32;
        tile.size = bits(word, 51, 2) as u32;
        tile.line = bits(word, 41, 9) as usize * 8;
        tile.at = bits(word, 32, 9) as usize * 8;
        tile.palette = bits(word, 20, 4) as u32;
        for (axis, at) in [(&mut tile.s, 0), (&mut tile.t, 10)] {
            axis.shift = bits(word, at, 4) as u32;
            axis.mask = bits(word, at + 4, 4) as u32;
            axis.mirror = bits(word, at + 8, 1) != 0;
            axis.clamp = bits(word, at + 9, 1) != 0;
        }
    }

    pub fn set_size(&mut self, tile: usize, word: u64) {
        let Tile { s, t, .. } = &mut self.tiles[tile];
        (s.low, t.low) = (bits(word, 44, 12), bits(word, 32, 12));
        (s.high, t.high) = (bits(word, 12, 12), bits(word, 0, 12));
    }

    /// Puts eight bytes of an image into place `n` of a line that starts at `at`.
    fn store(&mut self, split: bool, yuv: bool, at: usize, n: usize, odd: bool, bytes: [u8; 8]) {
        // Odd lines have the two words of each eight bytes the other way round.
        let swap = if odd { 4 } else { 0 };
        for (from, &byte) in bytes.iter().enumerate() {
            let to = if split {
                // Of 32 bits red and green go below; of YUV the two color parts.
                let (upper, to) = if yuv {
                    (from & 1 != 0, n * 4 + from / 2)
                } else {
                    (from & 2 != 0, n * 4 + from / 4 * 2 + (from & 1))
                };
                ((at + to) ^ swap) & (UPPER - 1) | if upper { UPPER } else { 0 }
            } else {
                ((at + n * 8 + from) ^ swap) & 0xFFF
            };
            self.memory[to] = byte;
        }
    }

    /// Returns the cycles it takes: a guess, as with the other two.
    pub fn load_tile(&mut self, tile: usize, word: u64, from: Image, ram: &mut Rdram) -> u64 {
        self.set_size(tile, word);
        let Tile { s, t, line, at, .. } = self.tiles[tile];
        let (split, yuv) = (self.tiles[tile].split(), self.tiles[tile].format == YUV);
        let (left, top) = (s.low as usize >> 2, t.low as usize >> 2);
        let width = (s.high as usize >> 2).wrapping_sub(left).wrapping_add(1) & 0xFFF;
        let height = (t.high as usize >> 2).wrapping_sub(top).wrapping_add(1) & 0xFFF;
        let words = (width << from.size >> 1).div_ceil(8);
        // 512 lines or eight bytes on, it is all gone over once more.
        for y in height.saturating_sub(512)..height {
            let row = from.at + ((from.width * (top + y) + left) << from.size >> 1);
            for n in words.saturating_sub(512)..words {
                let bytes = read(ram, row + n * 8);
                self.store(split, yuv, at + line * y, n, y & 1 != 0, bytes);
            }
        }
        (words * height) as u64 + 8
    }

    pub fn load_block(&mut self, tile: usize, word: u64, from: Image, ram: &mut Rdram) -> u64 {
        self.set_size(tile, word);
        let Tile { line, at, .. } = self.tiles[tile];
        let (split, yuv) = (self.tiles[tile].split(), self.tiles[tile].format == YUV);
        // Whole texels here, and how much of a line eight bytes are.
        let (left, top) = (bits(word, 44, 12) as usize, bits(word, 32, 12) as usize);
        let count = (bits(word, 12, 12) as usize).wrapping_sub(left).wrapping_add(1) & 0xFFF;
        let step = bits(word, 0, 12) as usize;
        let words = (count.min(2048) << from.size >> 1).div_ceil(8);
        let row = from.at + ((from.width * top + left) << from.size >> 1);
        let mut down = 0;
        for n in 0..words {
            let y = down >> 11;
            self.store(split, yuv, at + line * y, n, y & 1 != 0, read(ram, row + n * 8));
            down += step;
        }
        words as u64 + 8
    }

    /// A color table has each entry four times over. Software gives the tile 4 bits a texel;
    /// with more the entries come to lie further apart.
    pub fn load_table(&mut self, tile: usize, word: u64, from: Image, ram: &mut Rdram) -> u64 {
        self.set_size(tile, word);
        let Tile { s, t, at, size, .. } = self.tiles[tile];
        let (first, last) = (s.low as usize >> 2, s.high as usize >> 2);
        let row = from.at + ((from.width * (t.low as usize >> 2) + first) << from.size >> 1);
        let count = last.wrapping_sub(first).wrapping_add(1) & 0x3FF;
        for n in 0..count {
            let entry = [ram_byte(ram, row + n * 2), ram_byte(ram, row + n * 2 + 1)];
            for copy in 0..4 {
                let to = (at + ((n * 8) << size.min(2)) + copy * 2) & 0xFFF;
                self.memory[to..to + 2].copy_from_slice(&entry);
            }
        }
        count as u64 + 8
    }

    #[inline(always)]
    fn half(&self, at: usize) -> u32 {
        u16::from_be_bytes([self.memory[at & 0xFFE], self.memory[at & 0xFFE | 1]]) as u32
    }

    /// A table's entry.
    #[inline(always)]
    fn entry(&self, index: u32) -> u32 {
        self.half(UPPER + index as usize * 8)
    }

    /// What is stored for eight texels, or what the table has for them.
    #[inline(always)]
    fn stored(&self, tile: &Tile, kind: Kind, s: &Half, t: &Half, out: &mut Stored) {
        let halves = match kind {
            Kind::I4 | Kind::Ia4 | Kind::Index4 => 0,
            Kind::I8 | Kind::Ia8 | Kind::Index8 | Kind::Yuv => 1,
            _ => 2,
        };
        let mut places = [0; LANES];
        addresses(tile, halves, s, t, &mut places);
        let pairs = self.memory.as_chunks::<2>().0;
        let pair = |at: u16| pairs[at as usize >> 1 & 0x7FF];
        let byte = |at: u16| self.memory[at as usize & 0xFFF] as u16;
        // With a table on, texels come out of the lower half alone, as the first half of those
        // that are split does.
        let lower = |at: u16| at & (UPPER as u16 - 1);
        let table = |index: u16| u16::from_be_bytes(pair(UPPER as u16 + index * 8));
        let nibble = |n: usize, byte: u16| byte >> (4 - (s[n] as u32 & 1) * 4) & 0xF;
        let [first, second] = out;
        for n in 0..LANES {
            let at = places[n];
            first[n] = match kind {
                Kind::I4 | Kind::Ia4 => nibble(n, byte(at)),
                Kind::I8 | Kind::Ia8 => byte(at),
                Kind::Rgba16 | Kind::Ia16 => u16::from_be_bytes(pair(at)),
                Kind::Rgba32 => {
                    second[n] = u16::from_be_bytes(pair(lower(at) | UPPER as u16));
                    u16::from_be_bytes(pair(lower(at)))
                }
                Kind::Yuv => {
                    second[n] = byte(lower(at) | UPPER as u16) * 0x101;
                    // Two texels have their color parts together.
                    u16::from_be_bytes(pair(lower(at)))
                }
                Kind::Index4 => {
                    table((tile.palette as u16) << 4 | nibble(n, byte(lower(at))))
                }
                Kind::Index8 | Kind::Index16 => table(byte(lower(at))),
            };
        }
    }

    /// The colors of eight texels.
    #[inline(always)]
    fn gather(&self, tile: &Tile, table: Table, s: &Half, t: &Half, out: &mut Colors) {
        let mut stored = [[0; LANES]; 2];
        macro_rules! by_kind {
            ($($name:ident: $colors:expr,)*) => {
                match tile.kind(table) {
                    $(Kind::$name => {
                        self.stored(tile, Kind::$name, s, t, &mut stored);
                        colors(&stored, out, $colors);
                    })*
                }
            };
        }
        let bytes = |v: u16, w: u16| [v >> 8, v & 0xFF, w >> 8, w & 0xFF];
        let both = |v: u16, _| gray(v >> 8, v & 0xFF);
        let entry = |v: u16, w| if table == Table::Ia { both(v, w) } else { rgba16(v, w) };
        by_kind! {
            I4: |v, _| gray(v * 0x11, v * 0x11),
            Ia4: |v, _| gray(v >> 1 << 5 | v >> 1 << 2 | v >> 2, (v & 1) * 0xFF),
            I8: |v, _| gray(v, v),
            Ia8: |v, _| gray((v >> 4) * 0x11, (v & 0xF) * 0x11),
            Rgba16: rgba16,
            Ia16: both,
            Rgba32: bytes,
            Yuv: bytes,
            Index4: entry,
            Index8: entry,
            Index16: entry,
        }
    }

    /// The colors at eight places in a tile, whose coordinates have 5 bits of fraction. `second`:
    /// it is the second texture.
    pub fn sample(
        &self,
        tile: usize,
        s: &Half,
        t: &Half,
        modes: &Modes,
        second: bool,
        out: &mut Colors,
    ) {
        let tile = &self.tiles[tile & 7];
        let (at_s, at_t) = (s, t);
        let (mut s, mut t) = ([[0; LANES]; 3], [[0; LANES]; 3]);
        tile.s.place(at_s, &mut s);
        tile.t.place(at_t, &mut t);
        let plain = modes.plain[second as usize];
        if !modes.filter || !plain {
            self.gather(tile, modes.table, &s[0], &t[0], out);
            if !plain {
                self.to_rgb(out);
            }
            return;
        }
        let mut corners = Corners::default();
        corners.find(&s, &t);
        let Corners { near_s, far_s, near_t, far_t, x, y } = &corners;
        let mut near = [[0; LANES]; 4];
        let mut beside = [[0; LANES]; 4];
        let mut below = [[0; LANES]; 4];
        self.gather(tile, modes.table, near_s, near_t, &mut near);
        self.gather(tile, modes.table, far_s, near_t, &mut beside);
        self.gather(tile, modes.table, near_s, far_t, &mut below);
        mix(&near, &beside, &below, x, y, out);
        if modes.average {
            // In the very middle it is all four.
            let mut across = [[0; LANES]; 4];
            self.gather(tile, modes.table, far_s, far_t, &mut across);
            for n in (0..LANES).filter(|&n| s[2][n] == 16 && t[2][n] == 16) {
                for part in 0..4 {
                    let all = near[part][n] + beside[part][n] + below[part][n] + across[part][n];
                    out[part][n] = (all + 2) >> 2;
                }
            }
        }
    }

    /// Makes colors of what is YUV: U in red's place, V in green's, Y in blue's.
    pub fn to_rgb(&self, colors: &mut Colors) {
        let [k0, k1, k2, k3] = self.convert;
        for n in 0..LANES {
            let [u, v, y] = [0, 1, 2].map(|part| colors[part][n] as i32);
            let (u, v) = (u - 128, v - 128);
            colors[0][n] = (y + ((k0 * v + 0x40) >> 7)) as i16;
            colors[1][n] = (y + ((k1 * u + k2 * v + 0x40) >> 7)) as i16;
            colors[2][n] = (y + ((k3 * u + 0x40) >> 7)) as i16;
            colors[3][n] = y as i16;
        }
    }

    /// The texel at a place, as 16 bits for the copy mode.
    pub fn raw(&self, tile: usize, s: i32, t: i32, modes: &Modes) -> u16 {
        let tile = &self.tiles[tile];
        let place = |axis: &Axis, at: i32| {
            let mut out = [[0; LANES]; 3];
            axis.place(&[at as i16; LANES], &mut out);
            out[0][0]
        };
        let (s, t) = (place(&tile.s, s), place(&tile.t, t));
        let line = tile.at + tile.line * t as usize;
        let swap = (t as usize & 1) << 2;
        let byte = |at: usize| self.memory[(at ^ swap) & 0xFFF] as u32;
        let s = s as usize;
        let nibble = byte(line + s / 2) >> (4 - (s & 1) * 4) & 0xF;
        (match (tile.size, modes.table != Table::None) {
            (0, true) => self.entry(tile.palette << 4 | nibble),
            (1, true) => self.entry(byte(line + s)),
            (0, false) => nibble * 0x1111,
            (1, false) => byte(line + s) * 0x101,
            _ => self.half((line + s * 2) ^ swap),
        }) as u16
    }

    /// Which tiles eight pixels take, by how far apart their texels are, and how far between the
    /// two. `far` is that distance, in 32nds of texels.
    pub fn levels(&self, far: &Lane, tile: usize, most: i32, modes: &Modes) -> [Half; 3] {
        let mut out = [[0; LANES]; 3];
        for n in 0..LANES {
            let far = far[n].clamp(self.smallest, 0x7FFF);
            let near = far < 32;
            let level = if near { 0 } else { (far >> 5).ilog2() as i32 };
            let last = level >= most;
            let level = level.min(most);
            let mut part = (far << 3 >> level) & 0xFF;
            if near && modes.sharpen {
                part -= 0x100;
            } else if near && !modes.detail {
                part = 0;
            } else if last && !near && !modes.sharpen && !modes.detail {
                part = 0xFF;
            }
            // The first texture is the detail then, and the others one further on.
            let first = level + (modes.detail && !near) as i32;
            let second = if modes.detail || !last && (!near || modes.sharpen) { 1 } else { 0 };
            out[0][n] = ((tile as i32 + first) & 7) as i16;
            out[1][n] = ((tile as i32 + first + second) & 7) as i16;
            out[2][n] = part as i16;
        }
        out
    }
}

fn ram_byte(ram: &mut Rdram, at: usize) -> u8 {
    let [byte] = ram.source(at);
    byte
}

/// Eight bytes from any place in RDRAM.
fn read(ram: &mut Rdram, at: usize) -> [u8; 8] {
    if at & 7 == 0 { ram.source(at) } else { std::array::from_fn(|n| ram_byte(ram, at + n)) }
}
