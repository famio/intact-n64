//! The console: the CPU, everything on its bus, and a cartridge.

use crate::cart::{Cart, Cic};
use crate::cheat::Cheats;
use crate::cpu::Cpu;
use crate::rdram::SIZE;
use crate::gpu::{Scan, Scene};
use crate::{Accessory, Bus, CLOCK_SAVE, GamePak, Pad, SaveError, SaveKind};

/// Why a game was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum RomError {
    /// It is under 4 KB, or doesn't begin as a ROM does, in any of the three byte orders.
    NotARom,
}

impl std::fmt::Display for RomError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotARom => f.write_str("not a Nintendo 64 ROM"),
        }
    }
}

impl std::error::Error for RomError {}

/// A console with a cartridge in.
pub struct N64 {
    pub(crate) cpu: Cpu,
    pub(crate) bus: Bus,
    /// Which game it is, for its states.
    pub(crate) identity: u64,
    cheats: Cheats,
    /// Where in RDRAM the boot code goes to start the game, and whether that is over with, for
    /// the cheats that wait for it.
    entry: u32,
    pub(crate) started: bool,
    /// How many times faster than the console it runs, which the cartridge's clock does not.
    clock_speed: u32,
}

impl std::fmt::Debug for N64 {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("N64").field("save_kind", &self.save_kind()).finish_non_exhaustive()
    }
}

/// Fields the boot code may take. It checks what it loaded, which no cheat may change before.
pub(crate) const BOOT: u64 = 60;

impl N64 {
    /// Powers on with `rom` in, a dump in any byte order (.z64, .v64 or .n64). It runs on the TV of
    /// the country the game's code names: NTSC, PAL or PAL-M. No dump of the console's boot ROM is
    /// needed: it starts as that leaves things, with the cartridge's own boot code about to run.
    pub fn new(rom: Vec<u8>) -> Result<Self, RomError> {
        Ok(Self::with(Cart::new(rom).ok_or(RomError::NotARom)?))
    }

    /// Another with the same cartridge, just powered on, for want of a reset button. It has nothing
    /// saved and nothing in the slots, no cheats, and all else that a host can set as at first.
    pub fn fresh(&self) -> Self {
        Self::with(self.bus.cart.fresh())
    }

    fn with(cart: Cart) -> Self {
        let mut cpu = Cpu::new();
        // What the boot code goes by: a cartridge and not a disk (r19), the TV (r20), a cold
        // start and not the reset button (r21), and the lock-out chip's seed (r22).
        cpu.r[20] = cart.television as u64;
        cpu.r[22] = cart.cic.seed() as u64;
        cpu.r[11] = 0xFFFF_FFFF_A400_0040;
        cpu.r[29] = 0xFFFF_FFFF_A400_1FF0;
        cpu.r[31] = 0xFFFF_FFFF_A400_1550;
        cpu.jump(0xFFFF_FFFF_A400_0040);

        let mut bus = Bus::new(cart);
        bus.sp.memory[..0x1000].copy_from_slice(&bus.cart.rom[..0x1000]);
        bus.rsp.checks = bus.cart.cic == Cic::Nus6105;
        // As the RDRAM counts as set up already, its size has to be there too: where the common
        // boot code leaves it, and where the 6105's does.
        for at in [0x318, 0x3F0] {
            bus.ram.write(at, (SIZE as u32).to_be_bytes());
        }
        // The size, and as much as the boot code checks.
        let rom = &bus.cart.rom;
        let mut known = rom[..rom.len().min(0x10_1000)].to_vec();
        known.extend((rom.len() as u64).to_le_bytes());
        let entry = u32::from_be_bytes(rom[8..12].try_into().unwrap());
        // Two chips' boot code goes elsewhere than the ROM says.
        let entry = entry.wrapping_sub(match bus.cart.cic {
            Cic::Nus6103 => 0x10_0000,
            Cic::Nus6106 => 0x20_0000,
            _ => 0,
        });
        Self {
            cpu,
            identity: intact_state::fingerprint(&known),
            cheats: Cheats::default(),
            entry: entry & 0x1FFF_FFFF,
            started: false,
            clock_speed: 1,
            bus,
        }
    }

    /// Runs until the beam has been over the screen once more: about a 60th of a second, or a 50th
    /// for PAL. `pads` are the controllers in the four ports, `None` where there is none.
    pub fn run_frame(&mut self, pads: [Option<Pad>; 4]) {
        self.bus.si.pads = pads;
        let from = self.bus.now;
        let frame = self.bus.vi.frames;
        if !self.started && self.cheats.boots() {
            self.boot(frame);
        }
        while self.bus.vi.frames == frame {
            let until = self.bus.vi.next;
            self.cpu.run(&mut self.bus, until);
            self.bus.run_events();
        }
        self.bus.ai.run(self.bus.now, &mut self.bus.ram);
        if let Some(clock) = &mut self.bus.cart.save.clock {
            clock.run(self.bus.now - from, self.clock_speed);
        }
        // By the state alone, for one loaded to go on as this does.
        if self.bus.vi.frames > BOOT {
            self.cheats.run(&mut self.bus.ram);
        }
    }

    /// Runs one instruction after the other up to the game's first, or while `frame` lasts.
    fn boot(&mut self, frame: u64) {
        self.started = frame > BOOT;
        while !self.started && self.bus.vi.frames == frame {
            if self.cpu.pc as u32 & 0x1FFF_FFFF == self.entry {
                self.started = true;
                self.cheats.boot(&mut self.bus.ram);
            } else {
                let until = self.bus.now + 1;
                self.cpu.run(&mut self.bus, until);
                self.bus.run_events();
            }
        }
    }

    /// Turns on the cheats in `text`, written as [`cheat`](crate::cheat) has it with blank lines
    /// between them, and all others off. One with a line that doesn't read is left out. What they
    /// write before the game starts is written when it next does.
    pub fn set_cheats(&mut self, text: &str) {
        self.cheats = Cheats::new(text);
    }

    /// Moves the sound made since the last call to the end of `out`, left and right in turn, at
    /// [`SAMPLE_RATE`](crate::SAMPLE_RATE). Of a host that doesn't take
    /// it, the core keeps about the last second.
    pub fn drain_audio(&mut self, out: &mut Vec<f32>) {
        self.bus.ai.out.drain(out);
    }

    /// Makes this many times the samples, for a host to keep pace with its audio device's clock:
    /// from 1/2 to 2, and what is outside is brought in.
    pub fn set_resample_ratio(&mut self, ratio: f64) {
        self.bus.ai.out.set_ratio(ratio);
    }

    /// What the cartridge keeps its saves in, as far as the game has shown.
    pub fn save_kind(&self) -> SaveKind {
        self.bus.cart.save.kind()
    }

    /// Changes whenever the save memory does, or the game sets the cartridge's clock.
    pub fn save_generation(&self) -> u64 {
        self.bus.cart.save.generation()
    }

    /// What the save memory holds, to write to a save file; `None` until the game has saved once.
    pub fn battery_save(&self) -> Option<&[u8]> {
        self.bus.cart.save.file()
    }

    /// Puts a save file's bytes into the save memory, before the game starts. Its size tells which
    /// kind of memory the cartridge has, where the ROM does not.
    pub fn load_battery_save(&mut self, save: &[u8]) -> Result<(), SaveError> {
        self.bus.cart.save.load(save)
    }

    /// What the battery keeps of the cartridge's clock, if the game changed anything about it: the
    /// end of a save file, which [`split_clock`](crate::split_clock) finds there.
    pub fn clock_save(&self) -> Option<[u8; CLOCK_SAVE]> {
        self.bus.cart.save.clock.as_ref()?.file()
    }

    /// Puts it back; a cartridge without a clock leaves it.
    pub fn load_clock_save(&mut self, file: &[u8; CLOCK_SAVE]) {
        if let Some(clock) = &mut self.bus.cart.save.clock {
            clock.load(file);
        }
    }

    /// Has the cartridge's clock take the host's local time, in ms since 1970, if it is
    /// `at_least_ms` behind that or far ahead of it; whether it jumped. To be called before each
    /// frame.
    pub fn catch_up_clock(&mut self, now_ms: u64, at_least_ms: u64) -> bool {
        let clock = self.bus.cart.save.clock.as_mut();
        clock.is_some_and(|clock| clock.catch_up(now_ms, at_least_ms))
    }

    /// Tells how many times faster than time frames are run, 1 to 8, so that the cartridge's
    /// clock keeps time in fast-forward.
    pub fn set_clock_speed(&mut self, speed: u32) {
        self.clock_speed = speed.max(1);
    }

    /// What is in the slot of the controller in `port`.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn accessory(&self, port: usize) -> Accessory {
        self.bus.si.slots[port].accessory()
    }

    /// Changes what is in the slot of a port's controller.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn set_accessory(&mut self, port: usize, accessory: Accessory) {
        self.bus.si.slots[port].put(accessory);
    }

    /// The 32 KB of a port's Controller Pak, whether it is in the slot or not. A state has them,
    /// too, as it has the cartridge's.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn controller_pak(&self, port: usize) -> &[u8] {
        &self.bus.si.slots[port].memory
    }

    /// Changes whenever that memory does.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn controller_pak_generation(&self, port: usize) -> u64 {
        self.bus.si.slots[port].generation()
    }

    /// Puts such 32 KB back.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn load_controller_pak(&mut self, port: usize, file: &[u8]) -> Result<(), SaveError> {
        self.bus.si.slots[port].load(file)
    }

    /// The Game Boy cartridge in a port's Transfer Pak, whether that is in the slot or not.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn game_pak(&self, port: usize) -> Option<&GamePak> {
        self.bus.si.slots[port].transfer.game()
    }

    /// The same to run its clock, which the console does not.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn game_pak_mut(&mut self, port: usize) -> Option<&mut GamePak> {
        self.bus.si.slots[port].transfer.game_mut()
    }

    /// Puts another cartridge in, or takes out what is there: `GamePak::new` of the
    /// `Cartridge` that [`intact_gb`] makes of a ROM. No state has it, nor what it saved.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn set_game_pak(&mut self, port: usize, game: Option<GamePak>) {
        self.bus.si.slots[port].transfer.insert(game);
    }

    /// Whether a port's Rumble Pak shakes.
    ///
    /// # Panics
    ///
    /// With a `port` over 3.
    pub fn rumble(&self, port: usize) -> bool {
        self.bus.si.slots[port].motor
    }

    /// Ticks of the video clock a field takes, and that clock's rate in Hz.
    pub fn timing(&self) -> (u32, u32) {
        self.bus.vi.timing()
    }

    /// Where on the TV the picture is, of 640 across and 480 down: left, top, width and height.
    /// It may reach past the TV's edges.
    pub fn place(&self) -> [i32; 4] {
        self.bus.vi.place()
    }

    /// The picture last shown, row by row, each pixel red, green, blue and 255. It is made out of
    /// the memory as that is now.
    pub fn picture(&self) -> (Vec<[u8; 4]>, (usize, usize)) {
        let (width, height) = self.picture_size();
        let mut picture = Vec::with_capacity(width * height);
        self.paint(|row| picture.extend_from_slice(row));
        (picture, (width, height))
    }

    /// The width and height of [`N64::picture`], which can change from frame to frame. While the
    /// game shows nothing, the picture is black and stays as large as it was, at first 320 by 240.
    pub fn picture_size(&self) -> (usize, usize) {
        self.bus.vi.size
    }

    /// Hands out the picture's rows, from the top down.
    pub fn paint(&self, each: impl FnMut(&[[u8; 4]])) {
        match self.settled() {
            Some(settled) => self.bus.vi.paint(&settled.bus.ram, each),
            None => self.bus.vi.paint(&self.bus.ram, each),
        }
    }

    /// Has the RDP put off drawing until something asks for what it leaves in memory, or no
    /// longer: for a host that draws [`N64::scene`] itself, and shows that. The console goes on
    /// the same either way, but for the numbers random pixels are drawn by: so a game that looks at
    /// such a pixel may see another one than after a state from just before was loaded. Pictures
    /// and states are as ever, and take long then unless [`N64::settle`] is called before.
    pub fn put_off_drawing(&mut self, on: bool) {
        if !on {
            self.settle();
        }
        self.bus.ram.owed.on = on;
    }

    /// Draws all that was put off.
    pub fn settle(&mut self) {
        self.bus.ram.settle();
    }

    /// Draws some of it, so that a call for each of the next `frames` has it all drawn in the end.
    pub fn settle_within(&mut self, frames: usize) {
        self.bus.ram.settle_within(frames);
    }

    /// Has what the RDP draws kept for [`N64::scene`], or no longer.
    pub fn keep_scene(&mut self, on: bool) {
        let scene = &mut self.bus.dp.rdp.scene;
        if scene.is_some() != on {
            *scene = on.then(|| Box::new(Scene::first()));
        }
    }

    /// What the RDP was told to draw since the last call; `None` without [`N64::keep_scene`].
    pub fn scene(&mut self) -> Option<Scene> {
        self.bus.dp.rdp.scene.as_mut().map(|scene| scene.take())
    }

    /// How many pixels of the picture last shown are black from each edge on, for a host that
    /// leaves them out: left, top, right and bottom. It goes by where the game drew anything but
    /// black, so a dark scene has none; or by the pixels where the RDP drew nothing. All of them,
    /// each way, if there is nothing else.
    pub fn dark_edges(&mut self) -> [usize; 4] {
        let (width, height) = self.picture_size();
        match (self.bus.vi.scan, &mut self.bus.dp.rdp.lit) {
            (Some(scan), Some(lit)) => lit.dark(&scan, (width, height), &mut self.bus.ram),
            _ => [width, height, width, height],
        }
    }

    /// Where in RDRAM the picture last shown came from, if there was one. Right after a state is
    /// loaded it is what the game has set by then, which need not be of the picture's size yet.
    pub fn scan(&self) -> Option<Scan> {
        self.bus.vi.scan
    }
}
