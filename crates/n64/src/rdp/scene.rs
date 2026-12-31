//! What the RDP was told to draw, kept for a renderer that draws it again, finer. How it is laid
//! out is told in `gpu.rs`.

use super::modes::{Cycle, Depth, Modes};
use super::edges::Edges;
use super::{Image, Rdp, Scissor, Surface, Values};

/// Words that a draw takes in [`Scene::draws`].
pub const DRAW: usize = 52;
/// Words that what the RDP was set to takes in [`Scene::states`].
pub const STATE: usize = 96;
/// Words that the texture memory takes in [`Scene::textures`].
pub const TEXTURES: usize = 0x400;

/// Draws one after the other that go to the same places in the same way.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Batch {
    /// Where in RDRAM the picture they draw is.
    pub color: usize,
    /// How many pixels a line of it has.
    pub width: usize,
    /// Bytes a pixel, 2 or 4.
    pub bytes: usize,
    /// Where in RDRAM the depths are, two bytes a pixel and as wide.
    pub depth: usize,
    /// What they draw.
    pub kind: Kind,
    /// The first draw's number.
    pub first: u32,
    /// How many draws there are.
    pub count: u32,
}

/// What a [`Batch`] draws.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// Colors.
    Color {
        /// Only where the depth there lets it.
        compares: bool,
        /// Its depths take the place of those there.
        writes: bool,
    },
    /// A rectangle of depths alone: how games begin a picture.
    Depth,
}

/// What the RDP was told to draw.
#[derive(Clone, Default)]
pub struct Scene {
    /// The triangles and rectangles, [`DRAW`] words each.
    pub draws: Vec<u32>,
    /// What the RDP was set to for them, [`STATE`] words each.
    pub states: Vec<u32>,
    /// The texture memory as it was for them, [`TEXTURES`] words each.
    pub textures: Vec<u32>,
    /// The draws in their order, by where they go.
    pub batches: Vec<Batch>,
    /// What `states` and `textures` end in is what the RDP has still.
    pub(super) set: bool,
    pub(super) loaded: bool,
    /// Something is missing between the last scene and this one, as at the first: what was drawn
    /// before is not what this goes on from.
    pub fresh: bool,
}

impl std::fmt::Debug for Scene {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Scene").field("batches", &self.batches).finish_non_exhaustive()
    }
}

impl Scene {
    /// Takes what there is out.
    pub(crate) fn take(&mut self) -> Self {
        std::mem::take(self)
    }

    /// One that nothing comes before.
    pub(crate) fn first() -> Self {
        Self { fresh: true, ..Self::default() }
    }
}

/// Draws a scene has at most, and texture memories: many times what a game has for a picture. One
/// nobody took goes past them, and begins again.
const DRAWS: usize = 1 << 15;
const MEMORIES: usize = 1 << 11;

/// 16.16 and the edges' 18 bits of fraction, whole.
fn whole(value: i32, bits: u32) -> u32 {
    (value as f32 / (1_u32 << bits) as f32).to_bits()
}

impl Rdp {
    /// Keeps a primitive that is about to be drawn.
    pub(super) fn keep(
        &mut self,
        edges: &Edges,
        start: &Values,
        edge: &Values,
        surface: &Surface,
    ) {
        let Some(mut scene) = self.scene.take() else { return };
        if scene.draws.len() >= DRAWS * DRAW || scene.textures.len() >= MEMORIES * TEXTURES {
            *scene = Scene::first();
        }
        if self.color.size >= 2 {
            self.add(&mut scene, edges, start, edge, surface);
        }
        self.scene = Some(scene);
    }

    fn add(
        &self,
        scene: &mut Scene,
        edges: &Edges,
        start: &Values,
        edge: &Values,
        surface: &Surface,
    ) {
        let Modes { cycle, compare_depth, write_depth, depth, primitive_depth, .. } = self.modes;
        let shades = cycle < Cycle::Copy;
        let kind = match cycle {
            Cycle::Fill if self.color.at == self.depth => Kind::Depth,
            // Nothing else draws depths on purpose.
            _ if self.color.at == self.depth => return,
            _ => Kind::Color {
                compares: shades && compare_depth,
                writes: shades && write_depth,
            },
        };
        if !scene.set {
            scene.set = true;
            self.set(&mut scene.states);
        }
        let textured = cycle == Cycle::Copy || shades && self.combiner.textured();
        if textured && !scene.loaded || scene.textures.is_empty() {
            scene.loaded = true;
            scene.textures.extend(self.texture.words());
        }

        let first = (scene.draws.len() / DRAW) as u32;
        let state = (scene.states.len() / STATE - 1) as u32;
        let textures = (scene.textures.len() / TEXTURES - 1) as u32;
        let way = match cycle {
            Cycle::One | Cycle::Two => 0,
            Cycle::Copy => 1,
            Cycle::Fill => 2,
        };
        let decal = (compare_depth && depth == Depth::Decal) as u32;
        let slope = if primitive_depth { self.primitive_slope } else { surface.slope };
        let quarters = |y: i32| (y as f32 / 4.0).to_bits();
        let Scissor { left, top, right, bottom, .. } = self.scissor;
        // The slopes are a quarter of a line's.
        let line = |(x, slope): (i32, i32)| [whole(x, 18), whole(slope, 16)];
        let ([major, by], [upper, upper_by]) = (line(edges.major), line(edges.upper));
        let [lower, lower_by] = line(edges.lower);
        let draws = &mut scene.draws;
        draws.extend([
            state,
            textures,
            way | decal << 2 | (edges.major_left as u32) << 3 | (write_depth as u32) << 4,
            surface.tile as u32 | (surface.levels as u32) << 8,
        ]);
        draws.extend([edges.top, edges.middle, edges.bottom, edges.top & !3].map(quarters));
        draws.extend([major, by, upper, upper_by, lower, lower_by, slope as u32, 0]);
        // Four pixels at a time, or eight, take one step.
        let group = match cycle {
            Cycle::Copy => (8 / self.bytes()) as f32,
            _ => 1.0,
        };
        for values in [start, &surface.along, edge, &surface.down] {
            let by = if std::ptr::eq(values, &surface.along) { group } else { 1.0 };
            draws.extend(values.map(|value| (value as f32 / 65536.0 / by).to_bits()));
        }
        draws.extend([left, top, right, bottom].map(quarters));

        let Image { at: color, width, .. } = self.color;
        let batch = Batch {
            color,
            width,
            bytes: self.bytes(),
            depth: self.depth,
            kind,
            first,
            count: 1,
        };
        match scene.batches.last_mut() {
            Some(last) if (Batch { first, count: 1, ..*last }) == batch => last.count += 1,
            _ => scene.batches.push(batch),
        }
    }

    /// All a draw needs to know of how things are set.
    fn set(&self, out: &mut Vec<u32>) {
        let from = out.len();
        out.extend([(self.mode_word >> 32) as u32, self.mode_word as u32]);
        out.extend(self.combiner.words());
        out.extend([self.fog, self.blend].map(|color| {
            u32::from_le_bytes(color.map(|part| part as u8))
        }));
        out.extend([self.fill, self.primitive_z as u32, self.texture.smallest as u32]);
        out.extend(self.texture.convert.map(|k| k as u32));
        out.resize(from + STATE - 64, 0);
        out.extend(self.texture.tiles());
    }
}
