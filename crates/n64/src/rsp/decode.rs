//! The RSP's instructions taken apart ahead of time, as the CPU's are.

/// What an instruction does: one entry for each way `Rsp::execute` goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Not decoded yet.
    Unknown,
    Nop,
    Sll,
    Srl,
    Sra,
    Sllv,
    Srlv,
    Srav,
    Add,
    Sub,
    And,
    Or,
    Xor,
    Nor,
    Slt,
    Sltu,
    Addi,
    Slti,
    Sltiu,
    Andi,
    Ori,
    Xori,
    Lui,
    // Jumps and branches, all with a delay slot. The linking ones set rd.
    J,
    Jal,
    Jr,
    Jalr,
    Beq,
    Bne,
    Blez,
    Bgtz,
    Bltz,
    Bgez,
    Bltzal,
    Bgezal,
    Break,
    Lb,
    Lbu,
    Lh,
    Lhu,
    Lw,
    Sb,
    Sh,
    Sw,
    Mfc0,
    Mtc0,
    Mfc2,
    Mtc2,
    Cfc2,
    Ctc2,
    // Vector loads and stores.
    Lbv,
    Lsv,
    Llv,
    Ldv,
    Lqv,
    Lrv,
    Lpv,
    Luv,
    Lhv,
    Lfv,
    Ltv,
    Sbv,
    Ssv,
    Slv,
    Sdv,
    Sqv,
    Srv,
    Spv,
    Suv,
    Shv,
    Sfv,
    Swv,
    Stv,
    // Products.
    Vmulf,
    Vmulu,
    Vrndp,
    Vmulq,
    Vmudl,
    Vmudm,
    Vmudn,
    Vmudh,
    Vmacf,
    Vmacu,
    Vrndn,
    Vmacq,
    Vmadl,
    Vmadm,
    Vmadn,
    Vmadh,
    // Sums, comparisons and logic.
    Vadd,
    Vsub,
    Vabs,
    Vaddc,
    Vsubc,
    Vsar,
    Vlt,
    Veq,
    Vne,
    Vge,
    Vcl,
    Vch,
    Vcr,
    Vmrg,
    Vand,
    Vnand,
    Vor,
    Vnor,
    Vxor,
    Vnxor,
    /// The codes without a name of their own: the sum goes to the accumulator, zero to vd.
    Vzero,
    // Reciprocals, and the move that shares their way.
    Vrcp,
    Vrcpl,
    Vrcph,
    Vmov,
    Vrsq,
    Vrsql,
    Vrsqh,
}

/// An instruction taken apart. For the vector unit's sums rs, rt and rd are vs, vt and vd, and
/// `imm` is the element; for its loads and stores rs is the base, rt is vt and rd the element.
#[derive(Clone, Copy, Debug)]
pub struct Op {
    pub kind: Kind,
    pub rs: u8,
    pub rt: u8,
    pub rd: u8,
    pub imm: u32,
}

impl Op {
    pub const UNKNOWN: Self = Self { kind: Kind::Unknown, rs: 0, rt: 0, rd: 0, imm: 0 };
}

/// Where writes to r0 go.
const NOWHERE: u8 = 32;

/// Takes the instruction at `pc` apart. Branches get the address they go to for `imm`.
pub fn decode(word: u32, pc: u32) -> Op {
    let field = |low: u32| (word >> low & 31) as u8;
    let (rs, rt, rd) = (field(21), field(16), field(11));
    let into = |register: u8| if register == 0 { NOWHERE } else { register };
    let signed = word as i16 as u32;
    let branch = pc.wrapping_add(4).wrapping_add(signed << 2) & 0xFFC;
    let op = |kind, rd, imm| Op { kind, rs, rt, rd, imm };
    let nop = op(Kind::Nop, NOWHERE, 0);
    // What rt gets from memory or a sum with an immediate.
    let to_rt = |kind, imm| op(kind, into(rt), imm);
    match word >> 26 {
        0 => {
            let kind = match word & 63 {
                0 => Kind::Sll,
                2 => Kind::Srl,
                3 => Kind::Sra,
                4 => Kind::Sllv,
                6 => Kind::Srlv,
                7 => Kind::Srav,
                8 => Kind::Jr,
                9 => Kind::Jalr,
                13 => Kind::Break,
                // Nothing traps, so the pairs are one.
                32 | 33 => Kind::Add,
                34 | 35 => Kind::Sub,
                36 => Kind::And,
                37 => Kind::Or,
                38 => Kind::Xor,
                39 => Kind::Nor,
                42 => Kind::Slt,
                43 => Kind::Sltu,
                _ => return nop,
            };
            if rd == 0 && !matches!(kind, Kind::Jr | Kind::Jalr | Kind::Break) {
                return nop;
            }
            op(kind, into(rd), field(6) as u32)
        }
        1 => match rt {
            0 => op(Kind::Bltz, NOWHERE, branch),
            1 => op(Kind::Bgez, NOWHERE, branch),
            16 => op(Kind::Bltzal, 31, branch),
            17 => op(Kind::Bgezal, 31, branch),
            _ => nop,
        },
        2 => op(Kind::J, NOWHERE, word << 2 & 0xFFC),
        3 => op(Kind::Jal, 31, word << 2 & 0xFFC),
        4 => op(Kind::Beq, NOWHERE, branch),
        5 => op(Kind::Bne, NOWHERE, branch),
        6 => op(Kind::Blez, NOWHERE, branch),
        7 => op(Kind::Bgtz, NOWHERE, branch),
        8 | 9 => to_rt(Kind::Addi, signed),
        10 => to_rt(Kind::Slti, signed),
        11 => to_rt(Kind::Sltiu, signed),
        12 => to_rt(Kind::Andi, word & 0xFFFF),
        13 => to_rt(Kind::Ori, word & 0xFFFF),
        14 => to_rt(Kind::Xori, word & 0xFFFF),
        15 => to_rt(Kind::Lui, word << 16),
        // `imm` is the register's number.
        16 => match rs {
            0 => to_rt(Kind::Mfc0, rd as u32 & 15),
            4 => op(Kind::Mtc0, NOWHERE, rd as u32 & 15),
            _ => nop,
        },
        18 => vector(word),
        32 => to_rt(Kind::Lb, signed),
        33 => to_rt(Kind::Lh, signed),
        // LWU is here too, and no different.
        35 | 39 => to_rt(Kind::Lw, signed),
        36 => to_rt(Kind::Lbu, signed),
        37 => to_rt(Kind::Lhu, signed),
        40 => op(Kind::Sb, NOWHERE, signed),
        41 => op(Kind::Sh, NOWHERE, signed),
        43 => op(Kind::Sw, NOWHERE, signed),
        way @ (50 | 58) => {
            // The kind of the load, that of the store, and how far the offset is shifted.
            let (load, store, shift) = match rd {
                0 => (Kind::Lbv, Kind::Sbv, 0),
                1 => (Kind::Lsv, Kind::Ssv, 1),
                2 => (Kind::Llv, Kind::Slv, 2),
                3 => (Kind::Ldv, Kind::Sdv, 3),
                4 => (Kind::Lqv, Kind::Sqv, 4),
                5 => (Kind::Lrv, Kind::Srv, 4),
                6 => (Kind::Lpv, Kind::Spv, 3),
                7 => (Kind::Luv, Kind::Suv, 3),
                8 => (Kind::Lhv, Kind::Shv, 4),
                9 => (Kind::Lfv, Kind::Sfv, 4),
                // There is a store of this one only.
                10 => (Kind::Nop, Kind::Swv, 4),
                11 => (Kind::Ltv, Kind::Stv, 4),
                _ => return nop,
            };
            let offset = ((word << 25) as i32 >> 25) << shift;
            op(if way == 50 { load } else { store }, field(7) & 15, offset as u32)
        }
        _ => nop,
    }
}

/// Coprocessor 2: the vector unit.
fn vector(word: u32) -> Op {
    let field = |low: u32| (word >> low & 31) as u8;
    let (rs, rt, rd) = (field(21), field(16), field(11));
    let nop = Op { kind: Kind::Nop, rs: 0, rt: 0, rd: 0, imm: 0 };
    if rs < 16 {
        // rd is the vector or flag register here, and rt the one of the integer unit.
        let to = if rt == 0 { NOWHERE } else { rt };
        let element = field(7) as u32 & 15;
        return match rs {
            0 => Op { kind: Kind::Mfc2, rs: rd, rt, rd: to, imm: element },
            2 => Op { kind: Kind::Cfc2, rs: rd, rt, rd: to, imm: 0 },
            4 => Op { kind: Kind::Mtc2, rs, rt, rd, imm: element },
            6 => Op { kind: Kind::Ctc2, rs, rt, rd, imm: 0 },
            _ => nop,
        };
    }
    let kind = match word & 63 {
        0 => Kind::Vmulf,
        1 => Kind::Vmulu,
        2 => Kind::Vrndp,
        3 => Kind::Vmulq,
        4 => Kind::Vmudl,
        5 => Kind::Vmudm,
        6 => Kind::Vmudn,
        7 => Kind::Vmudh,
        8 => Kind::Vmacf,
        9 => Kind::Vmacu,
        10 => Kind::Vrndn,
        11 => Kind::Vmacq,
        12 => Kind::Vmadl,
        13 => Kind::Vmadm,
        14 => Kind::Vmadn,
        15 => Kind::Vmadh,
        16 => Kind::Vadd,
        17 => Kind::Vsub,
        19 => Kind::Vabs,
        20 => Kind::Vaddc,
        21 => Kind::Vsubc,
        29 => Kind::Vsar,
        32 => Kind::Vlt,
        33 => Kind::Veq,
        34 => Kind::Vne,
        35 => Kind::Vge,
        36 => Kind::Vcl,
        37 => Kind::Vch,
        38 => Kind::Vcr,
        39 => Kind::Vmrg,
        40 => Kind::Vand,
        41 => Kind::Vnand,
        42 => Kind::Vor,
        43 => Kind::Vnor,
        44 => Kind::Vxor,
        45 => Kind::Vnxor,
        48 => Kind::Vrcp,
        49 => Kind::Vrcpl,
        50 => Kind::Vrcph,
        51 => Kind::Vmov,
        52 => Kind::Vrsq,
        53 => Kind::Vrsql,
        54 => Kind::Vrsqh,
        55 | 63 => return nop,
        _ => Kind::Vzero,
    };
    // vd is where a store has its element, and vs where it has its kind.
    Op { kind, rs: rd, rt, rd: field(6), imm: rs as u32 & 15 }
}
