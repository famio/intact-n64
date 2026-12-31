//! What the RDP was told to draw, for a host that draws it again with a GPU, finer than the
//! console does.
//!
//! After [`N64::keep_scene`](crate::N64::keep_scene), [`N64::scene`](crate::N64::scene) hands out
//! after each frame what was drawn in it, and [`N64::scan`](crate::N64::scan) tells which part of
//! memory is on the TV. A renderer keeps a finer picture for each address that is drawn to, draws
//! each [`Batch`] into the one its `color` names, and shows the one that `scan` is in. Such a host
//! can also have the core leave out the drawing nobody asks for, by
//! [`N64::put_off_drawing`](crate::N64::put_off_drawing).
//!
//! Everything is in words of 32 bits, to be given to a shader as they are. In the tables below "F"
//! are the bits of an `f32`, "I" is a whole number, with its sign where it can have one, and "C" is
//! a color: red in the lowest byte, then green, blue and alpha. "The RDP's own" are bits as the
//! console's commands have them.
//!
//! # A draw, [`DRAW`] words
//!
//! | Words | | |
//! |---|---|---|
//! | 0 | I | The number of its state in [`Scene::states`] |
//! | 1 | I | The number of its texture memory in [`Scene::textures`] |
//! | 2 | I | Bits 0-1: 0 in one or two cycles, 1 copies a texture, 2 fills with one color. Bit 2: a decal, drawn only on what is as far away. Bit 3: the long edge is the left one. Bit 4: writes depths. Bits 2 and 4 count in one or two cycles only |
//! | 3 | I | Bits 0-7: its tile. From bit 8 on: the number of its smallest texture, counted from its largest |
//! | 4-6 | F | The lines where it begins, where the two short edges meet, and where it ends |
//! | 7 | F | The line that the next four words, and 16-23, are given at |
//! | 8-9 | F | Where the long edge is, and how far it moves a line |
//! | 10-11 | F | The same of the upper short edge |
//! | 12-13 | F | The same of the lower one, from where the two meet |
//! | 14 | I | How much the depth changes from a pixel to the next, for decals |
//! | 15 | | 0 |
//! | 16-23 | F | At the long edge: red, green, blue, alpha, S, T, W and the depth |
//! | 24-31 | F | How much these change a pixel to the right |
//! | 32-39 | F | And a line down along the long edge |
//! | 40-47 | F | And a line straight down |
//! | 48-51 | F | The pixels it stays within: left, top, right and bottom |
//!
//! Lines and pixels are the game's, and shades go from 0 to 255. S and T are in 32nds of texels; in
//! perspective (bit 19 of a state's word 0) they are to be divided by W / 0x8000. A rectangle's
//! edges go straight down. A depth goes from 0, the nearest, to 0x8000.
//!
//! Copies and fills draw every pixel they touch, and copies are never in perspective. What goes to
//! a picture with 8 bits a pixel or less is not in a scene, and neither is that a game draws every
//! other line only.
//!
//! # A state, [`STATE`] words
//!
//! | Words | | |
//! |---|---|---|
//! | 0-1 | | The modes (the command Set Other Modes), upper word first: the RDP's own |
//! | 2-9 | I | Where the color combiner's inputs come from: words for red, green, blue and alpha in the first cycle, and four for the second. The bytes are A, B, C and D of `(A - B) * C / 256 + D`, the lowest first, by the table below. In one cycle both are the same |
//! | 10 | I | Bits 0-7: how many cycles. Bit 8: the first asks for what the pixel before came to |
//! | 11, 12 | C | The primitive color, and the environment's |
//! | 13, 14 | C | The color key's center and scale |
//! | 15, 16 | I | K4 and K5 |
//! | 17 | I | The primitive's level of detail |
//! | 18 | I | The color key's widths, 9 bits each; 256 is for a part without a key |
//! | 19, 20 | C | The fog's color, and the blender's |
//! | 21 | | What it fills with: the RDP's own |
//! | 22 | I | The primitive's depth, which takes the place of a draw's own if bit 2 of word 1 is set |
//! | 23 | I | The least level of detail |
//! | 24-27 | I | K0 to K3, for YUV |
//! | 28-31 | | 0 |
//! | 32-95 | | Tiles 0 to 7, eight words each |
//!
//! An input is one of these times 4, and then 0 to 3 for red, green, blue and alpha: 0 what the
//! cycle before came to, 1 and 2 the two texels, 3 the primitive color, 4 the shade, 5 the
//! environment's color, 6 is 256, 7 is 0, 8 a random number, 9 the key's center, 10 its scale, 12
//! what the cycle before came to with its sign, and 13 the next pixel's first texel. 44 to 47
//! are K4, K5, the level's fraction and the primitive's level.
//!
//! # A tile, in a state
//!
//! | Words | |
//! |---|---|
//! | 0 | Bits 0-3: its format (0 RGBA, 1 YUV, 2 by a table, 3 intensity and alpha, 4 intensity). Bits 4-7: 4 bits a texel, 8, 16 or 32, as 0 to 3. From bit 8 on: its palette |
//! | 1 | Bits 0-15: bytes a line. Bits 16-31: where it begins in the texture memory |
//! | 2 | For S, bits 0-3: its shift. Bits 4-7: its mask's bits. Bit 8: mirrors. Bit 9: clamps |
//! | 3 | For S, bits 0-15: its first texel, and bits 16-31 its last, in quarters |
//! | 4-5 | The same for T |
//! | 6-7 | 0 |
//!
//! # A texture memory, [`TEXTURES`] words
//!
//! Its 4 KB as the console has them, the first byte in a word's highest bits. So in odd lines the
//! two words of each eight bytes are the other way round. Of textures with 32 bits red and green are
//! in the lower half, blue and alpha in the upper one; of YUV U and V in the lower, and Y in the
//! upper. The colors of tables are in the upper half too, one of 16 bits every eight bytes.

pub use crate::rdp::scene::{Batch, DRAW, Kind, STATE, Scene, TEXTURES};
pub use crate::vi::Scan;
