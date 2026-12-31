//! What the CPU and the RCP share: memory, the RCP's interfaces, and the time.

use intact_state::snapshot;

use crate::ai::Ai;
use crate::cart::Cart;
use crate::dp::Dp;
use crate::mi::{Interrupt, Mi};
use crate::pi::Pi;
use crate::rdram::Rdram;
use crate::rsp::{Around, Rsp};
use crate::si::Si;
use crate::sp::{HALTED, Sp};
use crate::vi::Vi;

/// Never.
pub const NEVER: u64 = u64::MAX;
/// Cycles a register of the RCP takes to read, as krom's timing tests have it from a console, and
/// to write: a guess.
const REGISTER_READ: u64 = 22;
const REGISTER_WRITE: u64 = 8;

pub struct Bus {
    /// In CPU cycles since the start.
    pub now: u64,
    /// When the CPU has to look up from its instructions; 0 makes it do so at once.
    pub stop_at: u64,
    pub ram: Rdram,
    pub cart: Cart,
    pub mi: Mi,
    pub vi: Vi,
    pub ai: Ai,
    pub pi: Pi,
    pub si: Si,
    pub sp: Sp,
    pub rsp: Rsp,
    pub dp: Dp,
    /// The registers that set the RDRAM up, held only: the boot code finds them as after a
    /// first boot, and leaves the RDRAM be.
    ri: [u32; 8],
}
// The cartridge's save memory goes into states by itself.
snapshot!(Bus {
    now: u64,
    stop_at: u64,
    ram: Rdram,
    mi: Mi,
    vi: Vi,
    ai: Ai,
    pi: Pi,
    si: Si,
    sp: Sp,
    rsp: Rsp,
    dp: Dp,
    ri: [u32; 8],
} skip { cart });

impl Bus {
    pub fn new(cart: Cart) -> Self {
        let television = cart.television;
        Self {
            now: 0,
            stop_at: 0,
            ram: Rdram::new(),
            cart,
            mi: Mi::default(),
            vi: Vi::new(television),
            ai: Ai::new(television),
            pi: Pi::default(),
            si: Si::default(),
            sp: Sp::new(),
            rsp: Rsp::new(),
            dp: Dp::new(),
            // MODE, CONFIG, CURRENT_LOAD, SELECT, REFRESH, LATENCY, ERROR, BANK_STATUS.
            ri: [0xE, 0x40, 0, 0x14, 0x6_3634, 0, 0, 0],
        }
    }

    pub fn next_event(&self) -> u64 {
        [self.ai.next, self.pi.next, self.si.next, self.sp.next, self.rsp.next, self.dp.next]
            .into_iter()
            .fold(self.vi.next, u64::min)
    }

    /// Does what has come due.
    pub fn run_events(&mut self) {
        while self.vi.next <= self.now {
            if self.vi.half_line() {
                self.mi.raise(Interrupt::Vi);
            }
            if self.vi.frame_over() {
                self.vi.end_field(&self.ram);
            }
        }
        while self.ai.next <= self.now {
            if self.ai.buffer_over(&mut self.ram) {
                self.mi.raise(Interrupt::Ai);
            }
        }
        if self.pi.next <= self.now {
            self.pi.done(&mut self.ram, &mut self.cart);
            self.mi.raise(Interrupt::Pi);
        }
        if self.si.next <= self.now {
            self.si.done();
            self.mi.raise(Interrupt::Si);
        }
        if self.sp.next.min(self.rsp.next) <= self.now {
            self.catch_up();
            self.sp.settle(self.now, &mut self.ram);
        }
        if self.dp.next <= self.now {
            self.dp.wake(self.now, &self.sp.memory[..], &mut self.ram, &mut self.mi);
        }
    }

    /// Lets the RSP do what it had the time for since it last ran.
    fn catch_up(&mut self) {
        if self.sp.status & HALTED != 0 {
            return;
        }
        let mut around =
            Around { sp: &mut self.sp, dp: &mut self.dp, mi: &mut self.mi, ram: &mut self.ram };
        self.rsp.run(self.now, &mut around);
        // It may have set the RDP off, too.
        self.stop_at = self.stop_at.min(self.dp.next);
        if self.mi.line() {
            self.stop_at = 0;
        }
    }

    /// The RSP's memories and registers, as the CPU sees them.
    fn read_sp(&mut self, address: u32) -> u32 {
        self.catch_up();
        match address & 0xF_FFFF {
            0..0x4_0000 => self.sp.read_memory(address),
            0x4_0000..0x8_0000 => self.sp.register(address >> 2, self.now, &mut self.ram),
            _ if address & 4 == 0 => self.rsp.pc,
            _ => 0,
        }
    }

    fn write_sp(&mut self, address: u32, value: u32) {
        self.catch_up();
        match address & 0xF_FFFF {
            0..0x4_0000 => self.sp.write_memory(address, value),
            0x4_0000..0x8_0000 => {
                let halted = self.sp.status & HALTED != 0;
                let (ram, mi) = (&mut self.ram, &mut self.mi);
                self.sp.set_register(address >> 2, value, self.now, ram, mi);
                if halted && self.sp.status & HALTED == 0 {
                    self.rsp.check(&mut self.sp);
                }
                match self.sp.status & HALTED != 0 {
                    false if halted => self.rsp.start(self.now),
                    true => self.rsp.next = NEVER,
                    false => {}
                }
            }
            _ if address & 4 == 0 => self.rsp.jump(value),
            _ => {}
        }
    }

    /// The word at a physical address that is not in RDRAM: the one that holds it, save on the
    /// cartridge.
    #[inline(never)]
    pub fn read_word(&mut self, address: u32) -> u32 {
        self.now += REGISTER_READ;
        match address >> 20 {
            // Past the memory there is nothing, and nothing answers.
            0x000..0x03F => 0,
            0x03F => 0,
            0x040 => self.read_sp(address),
            0x041 => {
                self.catch_up();
                self.dp.read(address >> 2, self.now)
            }
            0x043 => {
                self.catch_up();
                self.mi.read(address)
            }
            0x044 => self.vi.read(address, self.now),
            0x045 => self.ai.read(address, self.now),
            0x046 => self.pi.read(address, self.now),
            0x047 => self.ri[address as usize >> 2 & 7],
            0x048 => self.si.read(address),
            0x1FC if address & 0xF_FFFF >= 0x7C0 => self.si.pif_word(address),
            // The boot ROM is out of reach once the boot is over.
            0x1FC => 0,
            0x050..0x1FC | 0x1FD.. if address < 0x8000_0000 => {
                self.pi.read_cart(address, &self.cart, &mut self.now)
            }
            _ => 0,
        }
    }

    /// Writes a word to a physical address that is not in RDRAM.
    #[inline(never)]
    pub fn write_word(&mut self, address: u32, value: u32) {
        self.now += REGISTER_WRITE;
        match address >> 20 {
            0x040 => self.write_sp(address, value),
            0x041 => {
                self.catch_up();
                self.dp.write(address >> 2, value, self.now);
                self.dp.run(self.now, &self.sp.memory[..], &mut self.ram, &mut self.mi);
            }
            0x043 => self.mi.write(address, value),
            0x044 => self.vi.write(address, value, self.now, &mut self.mi),
            0x045 => self.ai.write(address, value, self.now, &mut self.ram, &mut self.mi),
            0x046 => self.pi.write(address, value, self.now, &mut self.mi),
            0x047 => self.ri[address as usize >> 2 & 7] = value,
            0x048 => {
                let save = &mut self.cart.save;
                self.si.write(address, value, self.now, &mut self.ram, save, &mut self.mi);
            }
            0x1FC if address & 0xF_FFFF >= 0x7C0 => self.si.write_pif_word(address, value),
            0x050..0x1FC | 0x1FD.. if address < 0x8000_0000 => {
                self.pi.write_cart(address, value, &mut self.cart, self.now);
            }
            _ => {}
        }
        // Whatever this set off may come before what was next, or be an interrupt.
        self.stop_at = 0;
    }

    /// A store while the MI repeats it: the eight bytes on the bus over and over, up to
    /// `length` + 1 bytes counted from the doubleword's start.
    pub fn repeat_store(&mut self, address: u32, value: u64, length: u32) {
        let bytes = value.to_be_bytes();
        let end = (address & !7) + length + 1;
        for at in address..end {
            // It stays in the memory's page of 2 KB.
            let at = address & !0x7FF | at & 0x7FF;
            self.ram.write(at as usize, [bytes[at as usize & 7]]);
        }
    }
}
