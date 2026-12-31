//! Instructions taken apart ahead of time: each word of code is decoded once, and kept.

/// What an instruction does: one entry for each way `Cpu::execute` goes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Kind {
    /// Not decoded yet.
    Unknown,
    Nop,
    Reserved,
    // Shifts, by `imm` or by rs.
    Sll,
    Srl,
    Sra,
    Sllv,
    Srlv,
    Srav,
    Dsll,
    Dsrl,
    Dsra,
    Dsllv,
    Dsrlv,
    Dsrav,
    // Sums and logic of two registers.
    Add,
    Addu,
    Sub,
    Subu,
    And,
    Or,
    Xor,
    Nor,
    Slt,
    Sltu,
    Dadd,
    Daddu,
    Dsub,
    Dsubu,
    // And of a register and `imm`.
    Addi,
    Addiu,
    Slti,
    Sltiu,
    Andi,
    Ori,
    Xori,
    Lui,
    Daddi,
    Daddiu,
    Mfhi,
    Mthi,
    Mflo,
    Mtlo,
    Mult,
    Multu,
    Div,
    Divu,
    Dmult,
    Dmultu,
    Ddiv,
    Ddivu,
    // Jumps and branches; those ending in L skip the delay slot where they are not taken.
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
    Beql,
    Bnel,
    Blezl,
    Bgtzl,
    Bltzl,
    Bgezl,
    Bltzal,
    Bgezal,
    Bltzall,
    Bgezall,
    Syscall,
    Break,
    Tge,
    Tgeu,
    Tlt,
    Tltu,
    Teq,
    Tne,
    Tgei,
    Tgeiu,
    Tlti,
    Tltiu,
    Teqi,
    Tnei,
    Lb,
    Lbu,
    Lh,
    Lhu,
    Lw,
    Lwu,
    Ld,
    Lwl,
    Lwr,
    Ldl,
    Ldr,
    Sb,
    Sh,
    Sw,
    Sd,
    Swl,
    Swr,
    Sdl,
    Sdr,
    Ll,
    Lld,
    Sc,
    Scd,
    Cache,
    Mfc0,
    Dmfc0,
    Mtc0,
    Dmtc0,
    Tlbr,
    Tlbwi,
    Tlbwr,
    Tlbp,
    Eret,
    /// A coprocessor 0 instruction that does nothing but need the coprocessor.
    Cop0Nop,
    Cop0Reserved,
    Lwc1,
    Ldc1,
    Swc1,
    Sdc1,
    Mfc1,
    Dmfc1,
    Cfc1,
    Mtc1,
    Dmtc1,
    Ctc1,
    Bc1f,
    Bc1t,
    Bc1fl,
    Bc1tl,
    // Arithmetic on singles (S) and doubles (D).
    AddS,
    SubS,
    MulS,
    DivS,
    SqrtS,
    AbsS,
    NegS,
    MovS,
    AddD,
    SubD,
    MulD,
    DivD,
    SqrtD,
    AbsD,
    NegD,
    MovD,
    // Compares, with the condition in `imm`.
    CmpS,
    CmpD,
    // Conversions: from what, to what.
    CvtSD,
    CvtDS,
    CvtWS,
    CvtWD,
    CvtLS,
    CvtLD,
    // To a whole number, rounded as `imm` says: 0-3 as in the FCSR, 4 as the FCSR says.
    CvtSW,
    CvtDW,
    CvtSL,
    CvtDL,
    Cop1Reserved,
    Mfc2,
    Dmfc2,
    Mtc2,
    /// Any other coprocessor 2 instruction.
    Cop2Reserved,
    /// Loads and stores of coprocessor 2, which the VR4300 has not got.
    Cop2Memory,
}

/// Where a result for r0 goes, to be forgotten.
const NOWHERE: u8 = 32;
/// `imm` of a conversion rounded as the FCSR says.
pub const AS_SET: u32 = 4;

/// An instruction's kind and fields. `rd` is the register its result goes to, whichever field
/// named it; for the FPU's, rs, rt and rd are fs, ft and fd.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Op {
    pub kind: Kind,
    pub rs: u8,
    pub rt: u8,
    pub rd: u8,
    pub imm: u32,
}

impl Op {
    pub const UNKNOWN: Self = Self { kind: Kind::Unknown, rs: 0, rt: 0, rd: 0, imm: 0 };

    pub fn decode(word: u32) -> Self {
        use Kind::*;
        let field = |at: u32| (word >> at & 31) as u8;
        let (rs, rt, rd) = (field(21), field(16), field(11));
        let shift = field(6) as u32;
        let signed = word as u16 as i16 as u32;
        let unsigned = word & 0xFFFF;
        let branch = signed << 2;
        let to = |register: u8| if register == 0 { NOWHERE } else { register };

        let register = |kind| Self { kind, rs, rt, rd: to(rd), imm: 0 };
        let shifted = |kind, imm| Self { kind, rs, rt, rd: to(rd), imm };
        let immediate = |kind, imm| Self { kind, rs, rt, rd: to(rt), imm };
        let store = |kind| Self { kind, rs, rt, rd: rt, imm: signed };
        let plain = |kind| Self { kind, rs, rt, rd, imm: 0 };

        match word >> 26 {
            0 => match word & 63 {
                // The canonical NOP, and any other shift into r0.
                0 | 2 | 3 | 4 | 6 | 7 if rd == 0 => plain(Nop),
                0 => shifted(Sll, shift),
                2 => shifted(Srl, shift),
                3 => shifted(Sra, shift),
                4 => register(Sllv),
                6 => register(Srlv),
                7 => register(Srav),
                8 => register(Jr),
                9 => register(Jalr),
                12 => plain(Syscall),
                13 => plain(Break),
                15 => plain(Nop), // SYNC
                16 => register(Mfhi),
                17 => register(Mthi),
                18 => register(Mflo),
                19 => register(Mtlo),
                20 => register(Dsllv),
                22 => register(Dsrlv),
                23 => register(Dsrav),
                24 => register(Mult),
                25 => register(Multu),
                26 => register(Div),
                27 => register(Divu),
                28 => register(Dmult),
                29 => register(Dmultu),
                30 => register(Ddiv),
                31 => register(Ddivu),
                32 => register(Add),
                33 => register(Addu),
                34 => register(Sub),
                35 => register(Subu),
                36 => register(And),
                37 => register(Or),
                38 => register(Xor),
                39 => register(Nor),
                42 => register(Slt),
                43 => register(Sltu),
                44 => register(Dadd),
                45 => register(Daddu),
                46 => register(Dsub),
                47 => register(Dsubu),
                48 => register(Tge),
                49 => register(Tgeu),
                50 => register(Tlt),
                51 => register(Tltu),
                52 => register(Teq),
                54 => register(Tne),
                56 => shifted(Dsll, shift),
                58 => shifted(Dsrl, shift),
                59 => shifted(Dsra, shift),
                60 => shifted(Dsll, shift + 32),
                62 => shifted(Dsrl, shift + 32),
                63 => shifted(Dsra, shift + 32),
                _ => plain(Reserved),
            },
            1 => {
                let kind = match rt {
                    0 => Bltz,
                    1 => Bgez,
                    2 => Bltzl,
                    3 => Bgezl,
                    8 => Tgei,
                    9 => Tgeiu,
                    10 => Tlti,
                    11 => Tltiu,
                    12 => Teqi,
                    14 => Tnei,
                    16 => Bltzal,
                    17 => Bgezal,
                    18 => Bltzall,
                    19 => Bgezall,
                    _ => Reserved,
                };
                Self { imm: if rt & 8 == 0 { branch } else { signed }, ..plain(kind) }
            }
            2 => shifted(J, word << 6 >> 4),
            3 => shifted(Jal, word << 6 >> 4),
            4 => immediate(Beq, branch),
            5 => immediate(Bne, branch),
            6 => immediate(Blez, branch),
            7 => immediate(Bgtz, branch),
            8 => immediate(Addi, signed),
            9 => immediate(Addiu, signed),
            10 => immediate(Slti, signed),
            11 => immediate(Sltiu, signed),
            12 => immediate(Andi, unsigned),
            13 => immediate(Ori, unsigned),
            14 => immediate(Xori, unsigned),
            15 => immediate(Lui, unsigned << 16),
            16 => match rs {
                0 => register(Mfc0).to_rt(),
                1 => register(Dmfc0).to_rt(),
                4 => plain(Mtc0),
                5 => plain(Dmtc0),
                2 | 6 | 8 => plain(Cop0Nop),
                16.. => plain(match word & 63 {
                    1 => Tlbr,
                    2 => Tlbwi,
                    6 => Tlbwr,
                    8 => Tlbp,
                    24 => Eret,
                    16 => Cop0Reserved,
                    _ => Cop0Nop,
                }),
                _ => plain(Cop0Reserved),
            },
            17 => Self::decode_cop1(word),
            18 => match rs {
                0 | 2 => plain(Mfc2).to_rt(),
                1 => plain(Dmfc2).to_rt(),
                4..=6 => plain(Mtc2),
                _ => plain(Cop2Reserved),
            },
            20 => immediate(Beql, branch),
            21 => immediate(Bnel, branch),
            22 => immediate(Blezl, branch),
            23 => immediate(Bgtzl, branch),
            24 => immediate(Daddi, signed),
            25 => immediate(Daddiu, signed),
            26 => immediate(Ldl, signed),
            27 => immediate(Ldr, signed),
            32 => immediate(Lb, signed),
            33 => immediate(Lh, signed),
            34 => immediate(Lwl, signed),
            35 => immediate(Lw, signed),
            36 => immediate(Lbu, signed),
            37 => immediate(Lhu, signed),
            38 => immediate(Lwr, signed),
            39 => immediate(Lwu, signed),
            40 => store(Sb),
            41 => store(Sh),
            42 => store(Swl),
            43 => store(Sw),
            44 => store(Sdl),
            45 => store(Sdr),
            46 => store(Swr),
            47 => store(Cache),
            48 => immediate(Ll, signed),
            49 => store(Lwc1),
            50 | 54 | 58 | 62 => plain(Cop2Memory),
            52 => immediate(Lld, signed),
            53 => store(Ldc1),
            55 => immediate(Ld, signed),
            56 => immediate(Sc, signed),
            57 => store(Swc1),
            60 => immediate(Scd, signed),
            61 => store(Sdc1),
            63 => store(Sd),
            _ => plain(Reserved),
        }
    }

    /// Moves from a coprocessor name the CPU's register rt, and the coprocessor's rd: here the
    /// other way round, so that `rd` is the result's as ever.
    fn to_rt(self) -> Self {
        let from = if self.rd == NOWHERE { 0 } else { self.rd };
        let rd = if self.rt == 0 { NOWHERE } else { self.rt };
        Self { rs: from, rd, ..self }
    }

    fn decode_cop1(word: u32) -> Self {
        use Kind::*;
        let field = |at: u32| (word >> at & 31) as u8;
        let (format, rt, rd) = (field(21), field(16), field(11));
        let moved = |kind| Self { kind, rs: rd, rt, rd: rt, imm: 0 }.to_rt_only();
        let to_fpu = |kind| Self { kind, rs: 0, rt, rd, imm: 0 };
        let with = |kind, imm| Self { kind, rs: field(11), rt, rd: field(6), imm };
        let single = match format {
            0 => return moved(Mfc1),
            1 => return moved(Dmfc1),
            2 => return moved(Cfc1),
            4 => return to_fpu(Mtc1),
            5 => return to_fpu(Dmtc1),
            6 => return to_fpu(Ctc1),
            8 => {
                let kind = match rt {
                    0 => Bc1f,
                    1 => Bc1t,
                    2 => Bc1fl,
                    3 => Bc1tl,
                    _ => Cop1Reserved,
                };
                return with(kind, (word as u16 as i16 as u32) << 2);
            }
            16 => true,
            17 => false,
            20 | 21 => {
                let long = format == 21;
                return with(
                    match word & 63 {
                        32 if long => CvtSL,
                        32 => CvtSW,
                        33 if long => CvtDL,
                        33 => CvtDW,
                        _ => Cop1Reserved,
                    },
                    0,
                );
            }
            _ => return with(Cop1Reserved, 0),
        };
        let pick = |s, d| if single { s } else { d };
        let function = word & 63;
        match function {
            0 => with(pick(AddS, AddD), 0),
            1 => with(pick(SubS, SubD), 0),
            2 => with(pick(MulS, MulD), 0),
            3 => with(pick(DivS, DivD), 0),
            4 => with(pick(SqrtS, SqrtD), 0),
            5 => with(pick(AbsS, AbsD), 0),
            6 => with(pick(MovS, MovD), 0),
            7 => with(pick(NegS, NegD), 0),
            // ROUND, TRUNC, CEIL and FLOOR are numbered as the FCSR's rounding modes are.
            8..=11 => with(pick(CvtLS, CvtLD), function & 3),
            12..=15 => with(pick(CvtWS, CvtWD), function & 3),
            32 if !single => with(CvtSD, 0),
            33 if single => with(CvtDS, 0),
            36 => with(pick(CvtWS, CvtWD), AS_SET),
            37 => with(pick(CvtLS, CvtLD), AS_SET),
            48.. => with(pick(CmpS, CmpD), function & 15),
            _ => with(Cop1Reserved, 0),
        }
    }

    fn to_rt_only(self) -> Self {
        Self { rd: if self.rd == 0 { NOWHERE } else { self.rd }, ..self }
    }
}
