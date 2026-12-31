//! A Nintendo 64, in safe Rust that depends only on
//! [intact-gb](https://crates.io/crates/intact-gb), for Game Boy cartridges in the Transfer Pak,
//! and [intact-state](https://crates.io/crates/intact-state).
//!
//! ```no_run
//! use intact_n64::{N64, Pad};
//!
//! let mut n64 = N64::new(std::fs::read("game.z64")?)?;
//! if let Ok(save) = std::fs::read("game.sav") {
//!     n64.load_battery_save(&save)?;
//! }
//!
//! let mut audio = Vec::new();
//! for _ in 0..60 {
//!     let pad = Pad { buttons: Pad::START | Pad::A, stick: (0, 80) };
//!     n64.run_frame([Some(pad), None, None, None]);
//!     let (_pixels, (_width, _height)) = n64.picture();
//!     n64.drain_audio(&mut audio);
//! }
//!
//! if let Some(save) = n64.battery_save() {
//!     std::fs::write("game.sav", save)?;
//! }
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```
//!
//! # Controllers
//!
//! There are four ports, 0 to 3. Each controller has a slot, which [`N64::set_accessory`] puts a
//! Controller Pak, a Rumble Pak or a Transfer Pak in. What the first keeps is a save of its own,
//! [`N64::controller_pak`].
//!
//! # Clocks in the cartridge
//!
//! Animal Forest's cartridge has a clock. This crate never asks the system for the time: tell it
//! with [`N64::catch_up_clock`] before each frame, and keep [`N64::clock_save`] with the save.
//!
//! # Finer pictures
//!
//! A host can draw what the game drew again with a GPU, finer than the console does: see [`gpu`].
//! There is no such renderer in this crate.
#![forbid(unsafe_code)]
#![warn(missing_docs)]

mod ai;
mod bus;
mod cart;
pub mod cheat;
mod clock;
mod cpu;
mod dp;
mod filter;
pub mod gpu;
mod joybus;
mod mi;
mod n64;
mod pi;
mod rdp;
mod rdram;
mod resample;
mod rsp;
mod save;
mod si;
mod slot;
mod sp;
mod state;
mod transfer;
mod vi;

pub use clock::{LENGTH as CLOCK_SAVE, split as split_clock};
pub use intact_gb;
pub use intact_gb::GamePak;
pub use intact_state::StateError;
pub use n64::{N64, RomError};
pub use save::{SaveError, SaveKind};
pub use slot::Accessory;

#[cfg(test)]
mod abuse_tests;
#[cfg(test)]
mod bench;
#[cfg(test)]
mod rom_tests;
#[cfg(test)]
mod tests;

use bus::Bus;

/// The CPU's clock, in Hz: what `Bus::now` counts.
const CLOCK: u64 = 93_750_000;

/// Samples a second that [`N64::drain_audio`] gives.
pub const SAMPLE_RATE: u32 = 48_000;

/// A controller's buttons, as it sends them, and its stick.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Pad {
    /// The buttons held: [`Pad::A`] and the others, put together with `|`.
    pub buttons: u16,
    /// The stick, from about -80 to 80 each way: right and up are positive.
    pub stick: (i8, i8),
}

impl Pad {
    /// The A button.
    pub const A: u16 = 1 << 15;
    /// The B button.
    pub const B: u16 = 1 << 14;
    /// The Z trigger, behind the stick.
    pub const Z: u16 = 1 << 13;
    /// The start button.
    pub const START: u16 = 1 << 12;
    /// Up on the directional pad.
    pub const UP: u16 = 1 << 11;
    /// Down on the directional pad.
    pub const DOWN: u16 = 1 << 10;
    /// Left on the directional pad.
    pub const LEFT: u16 = 1 << 9;
    /// Right on the directional pad.
    pub const RIGHT: u16 = 1 << 8;
    /// The left shoulder button.
    pub const L: u16 = 1 << 5;
    /// The right shoulder button.
    pub const R: u16 = 1 << 4;
    /// The upper C button.
    pub const C_UP: u16 = 1 << 3;
    /// The lower C button.
    pub const C_DOWN: u16 = 1 << 2;
    /// The left C button.
    pub const C_LEFT: u16 = 1 << 1;
    /// The right C button.
    pub const C_RIGHT: u16 = 1;
}
