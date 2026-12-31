//! The MIPS interface: which parts of the RCP want the CPU's attention.

use intact_state::snapshot;

/// The interrupts, as `INTR` and `MASK` number them.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Interrupt {
    Sp,
    Si,
    Ai,
    Vi,
    Pi,
    Dp,
}

#[derive(Clone, Debug, Default)]
pub struct Mi {
    /// How many bytes, less one, the next store to RDRAM repeats over, and whether it does.
    pub repeat: Option<u32>,
    length: u32,
    /// Held only: the EBUS and upper modes are for the makers' own tests.
    mode: u32,
    pub pending: u32,
    mask: u32,
}
snapshot!(Mi {
    repeat: Option<u32>,
    length: u32,
    mode: u32,
    pending: u32,
    mask: u32,
});

impl Mi {
    /// Whether the CPU's interrupt line is held.
    pub fn line(&self) -> bool {
        self.pending & self.mask != 0
    }

    /// Whether a state left it as it can be.
    pub fn sane(&self) -> bool {
        self.length <= 0x7F && self.repeat.is_none_or(|length| length <= 0x7F)
    }

    pub fn raise(&mut self, interrupt: Interrupt) {
        self.pending |= 1 << interrupt as u32;
    }

    pub fn drop(&mut self, interrupt: Interrupt) {
        self.pending &= !(1 << interrupt as u32);
    }

    pub fn read(&self, at: u32) -> u32 {
        match at >> 2 & 3 {
            0 => self.length | (self.repeat.is_some() as u32) << 7 | self.mode,
            // The RCP's second revision, as in every console sold.
            1 => 0x0202_0102,
            2 => self.pending,
            _ => self.mask,
        }
    }

    pub fn write(&mut self, at: u32, value: u32) {
        match at >> 2 & 3 {
            0 => {
                // Off, or on with a length; both at once do nothing.
                match value >> 7 & 3 {
                    1 => self.repeat = None,
                    2 => {
                        self.length = value & 0x7F;
                        self.repeat = Some(self.length);
                    }
                    _ => {}
                }
                for (clear, bit) in [(9, 8), (12, 9)] {
                    if value & 1 << clear != 0 {
                        self.mode &= !(1 << bit);
                    }
                    if value & 1 << (clear + 1) != 0 {
                        self.mode |= 1 << bit;
                    }
                }
                if value & 1 << 11 != 0 {
                    self.drop(Interrupt::Dp);
                }
            }
            // Two bits an interrupt: one takes it off the mask, the next puts it on.
            3 => {
                for bit in 0..6 {
                    match value >> (bit * 2) & 3 {
                        1 => self.mask &= !(1 << bit),
                        2 => self.mask |= 1 << bit,
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }
}
