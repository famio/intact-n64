//! How the pixels are drawn: the "other modes".

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Cycle {
    One,
    Two,
    Copy,
    Fill,
}

/// Which depths may be drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Depth {
    Opaque,
    Interpenetrating,
    Transparent,
    Decal,
}

/// What becomes of the coverage in memory.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dest {
    Clamp,
    Wrap,
    Full,
    Save,
}

/// Which pattern a dither takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dither {
    Square,
    Bayer,
    Noise,
    None,
}

/// What a texel that is not in the texture's own color comes from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Table {
    None,
    Rgba,
    Ia,
}

/// Which inputs one cycle of the blender takes: `(p * a + m * b) / (a + b)`.
#[derive(Clone, Copy, Debug)]
pub struct Mix {
    pub p: usize,
    pub a: usize,
    pub m: usize,
    pub b: usize,
}

#[derive(Clone)]
pub struct Modes {
    pub cycle: Cycle,
    pub perspective: bool,
    pub detail: bool,
    pub sharpen: bool,
    /// Textures by distance.
    pub lod: bool,
    pub table: Table,
    /// Between four texels, not the nearest.
    pub filter: bool,
    /// In the middle of four, their mean.
    pub average: bool,
    /// For each of the two textures: it is used as filtered, not converted from YUV.
    pub plain: [bool; 2],
    /// The second texture is the first one converted.
    pub convert_first: bool,
    pub key: bool,
    pub dither: Dither,
    pub alpha_dither: Dither,
    /// The alpha dither goes the other way round.
    pub alpha_inverse: bool,
    pub mix: [Mix; 2],
    pub force_blend: bool,
    pub alpha_from_coverage: bool,
    pub coverage_by_alpha: bool,
    pub depth: Depth,
    pub dest: Dest,
    pub color_on_overflow: bool,
    pub read_image: bool,
    pub write_depth: bool,
    pub compare_depth: bool,
    pub antialias: bool,
    pub primitive_depth: bool,
    pub random_alpha: bool,
    pub alpha_compare: bool,
}

impl Modes {
    pub fn new(word: u64) -> Self {
        let has = |bit: u32| word >> bit & 1 != 0;
        let two = |at: u32| (word >> at & 3) as usize;
        let mix = |at: u32| Mix {
            p: two(at + 14),
            a: two(at + 10),
            m: two(at + 6),
            b: two(at + 2),
        };
        let dither = [Dither::Square, Dither::Bayer, Dither::Noise, Dither::None][two(38)];
        // The pattern goes with the color's, which may have none.
        let pattern = match dither {
            Dither::Square | Dither::Noise => Dither::Square,
            Dither::Bayer | Dither::None => Dither::Bayer,
        };
        Self {
            cycle: [Cycle::One, Cycle::Two, Cycle::Copy, Cycle::Fill][two(52)],
            perspective: has(51),
            detail: has(50),
            sharpen: has(49),
            lod: has(48),
            table: match two(46) {
                2 => Table::Rgba,
                3 => Table::Ia,
                _ => Table::None,
            },
            filter: has(45),
            average: has(44),
            plain: [has(43), has(42)],
            convert_first: has(41),
            key: has(40),
            dither,
            alpha_dither: [pattern, pattern, Dither::Noise, Dither::None][two(36)],
            alpha_inverse: two(36) == 1,
            mix: [mix(16), mix(14)],
            force_blend: has(14),
            alpha_from_coverage: has(13),
            coverage_by_alpha: has(12),
            depth: [Depth::Opaque, Depth::Interpenetrating, Depth::Transparent, Depth::Decal]
                [two(10)],
            dest: [Dest::Clamp, Dest::Wrap, Dest::Full, Dest::Save][two(8)],
            color_on_overflow: has(7),
            read_image: has(6),
            write_depth: has(5),
            compare_depth: has(4),
            antialias: has(3),
            primitive_depth: has(2),
            random_alpha: has(1),
            alpha_compare: has(0),
        }
    }
}
