/// Decoded 32-bit PowerPC instruction (covering the full G3/750 subset used by CodeWarrior Carbon binaries).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Insn {
    // --- Branches ---
    B { li: i32, aa: bool, lk: bool },
    Bc { bo: u8, bi: u8, bd: i16, aa: bool, lk: bool },
    Bclr { bo: u8, bi: u8, lk: bool },
    Bcctr { bo: u8, bi: u8, lk: bool },

    // --- Condition Register logical ops ---
    CrAnd { bt: u8, ba: u8, bb: u8 },
    CrAndc { bt: u8, ba: u8, bb: u8 },
    CrEqv { bt: u8, ba: u8, bb: u8 },
    CrNand { bt: u8, ba: u8, bb: u8 },
    CrNor { bt: u8, ba: u8, bb: u8 },
    CrOr { bt: u8, ba: u8, bb: u8 },
    CrOrc { bt: u8, ba: u8, bb: u8 },
    CrXor { bt: u8, ba: u8, bb: u8 },
    Mcrf { bf: u8, bfa: u8 },
    Mfcr { rd: u8 },
    Mtcrf { crm: u8, rs: u8 },

    // --- SPRs ---
    Mfspr { rd: u8, spr: u16 },
    Mtspr { spr: u16, rs: u8 },

    // --- Integer Immediate ALU ---
    Addi { rd: u8, ra: u8, simm: i16 },
    Addis { rd: u8, ra: u8, simm: i16 },
    Addic { rd: u8, ra: u8, simm: i16, rc: bool },
    Subfic { rd: u8, ra: u8, simm: i16 },
    Mulli { rd: u8, ra: u8, simm: i16 },
    AndiDot { ra: u8, rs: u8, uimm: u16 },
    AndisDot { ra: u8, rs: u8, uimm: u16 },
    Ori { ra: u8, rs: u8, uimm: u16 },
    Oris { ra: u8, rs: u8, uimm: u16 },
    Xori { ra: u8, rs: u8, uimm: u16 },
    Xoris { ra: u8, rs: u8, uimm: u16 },

    // --- Integer Compares ---
    Cmpi { crf: u8, ra: u8, simm: i16 },
    Cmpli { crf: u8, ra: u8, uimm: u16 },
    Cmp { crf: u8, ra: u8, rb: u8 },
    Cmpl { crf: u8, ra: u8, rb: u8 },

    // --- Integer Register ALU ---
    Add { rd: u8, ra: u8, rb: u8, rc: bool },
    Addc { rd: u8, ra: u8, rb: u8, rc: bool },
    Adde { rd: u8, ra: u8, rb: u8, rc: bool },
    Addme { rd: u8, ra: u8, rc: bool },
    Addze { rd: u8, ra: u8, rc: bool },
    Subf { rd: u8, ra: u8, rb: u8, rc: bool },
    Subfc { rd: u8, ra: u8, rb: u8, rc: bool },
    Subfe { rd: u8, ra: u8, rb: u8, rc: bool },
    Subfme { rd: u8, ra: u8, rc: bool },
    Subfze { rd: u8, ra: u8, rc: bool },
    Neg { rd: u8, ra: u8, rc: bool },
    Mullw { rd: u8, ra: u8, rb: u8, rc: bool },
    Mulhw { rd: u8, ra: u8, rb: u8, rc: bool },
    Mulhwu { rd: u8, ra: u8, rb: u8, rc: bool },
    Divw { rd: u8, ra: u8, rb: u8, rc: bool },
    Divwu { rd: u8, ra: u8, rb: u8, rc: bool },

    // --- Logical / Bitwise / Shifts / Rotates ---
    And { ra: u8, rs: u8, rb: u8, rc: bool },
    Andc { ra: u8, rs: u8, rb: u8, rc: bool },
    Or { ra: u8, rs: u8, rb: u8, rc: bool },
    Orc { ra: u8, rs: u8, rb: u8, rc: bool },
    Xor { ra: u8, rs: u8, rb: u8, rc: bool },
    Nand { ra: u8, rs: u8, rb: u8, rc: bool },
    Nor { ra: u8, rs: u8, rb: u8, rc: bool },
    Eqv { ra: u8, rs: u8, rb: u8, rc: bool },
    Extsb { ra: u8, rs: u8, rc: bool },
    Extsh { ra: u8, rs: u8, rc: bool },
    Cntlzw { ra: u8, rs: u8, rc: bool },
    Slw { ra: u8, rs: u8, rb: u8, rc: bool },
    Srw { ra: u8, rs: u8, rb: u8, rc: bool },
    Sraw { ra: u8, rs: u8, rb: u8, rc: bool },
    Srawi { ra: u8, rs: u8, sh: u8, rc: bool },
    Rlwinm { ra: u8, rs: u8, sh: u8, mb: u8, me: u8, rc: bool },
    Rlwimi { ra: u8, rs: u8, sh: u8, mb: u8, me: u8, rc: bool },
    Rlwnm { ra: u8, rs: u8, rb: u8, mb: u8, me: u8, rc: bool },

    // --- Integer Loads & Stores ---
    Lbz { rd: u8, ra: u8, d: i16, update: bool },
    Lhz { rd: u8, ra: u8, d: i16, update: bool },
    Lha { rd: u8, ra: u8, d: i16, update: bool },
    Lwz { rd: u8, ra: u8, d: i16, update: bool },
    Stb { rs: u8, ra: u8, d: i16, update: bool },
    Sth { rs: u8, ra: u8, d: i16, update: bool },
    Stw { rs: u8, ra: u8, d: i16, update: bool },
    Lbzx { rd: u8, ra: u8, rb: u8, update: bool },
    Lhzx { rd: u8, ra: u8, rb: u8, update: bool },
    Lhax { rd: u8, ra: u8, rb: u8, update: bool },
    Lwzx { rd: u8, ra: u8, rb: u8, update: bool },
    Stbx { rs: u8, ra: u8, rb: u8, update: bool },
    Sthx { rs: u8, ra: u8, rb: u8, update: bool },
    Stwx { rs: u8, ra: u8, rb: u8, update: bool },
    Lmw { rd: u8, ra: u8, d: i16 },
    Stmw { rs: u8, ra: u8, d: i16 },

    // --- Floating-Point Loads & Stores ---
    Lfs { fd: u8, ra: u8, d: i16, update: bool },
    Lfd { fd: u8, ra: u8, d: i16, update: bool },
    Stfs { fs: u8, ra: u8, d: i16, update: bool },
    Stfd { fs: u8, ra: u8, d: i16, update: bool },
    Lfsx { fd: u8, ra: u8, rb: u8, update: bool },
    Lfdx { fd: u8, ra: u8, rb: u8, update: bool },
    Stfsx { fs: u8, ra: u8, rb: u8, update: bool },
    Stfdx { fs: u8, ra: u8, rb: u8, update: bool },

    // --- Floating-Point Arithmetic & Moves ---
    Fadd { fd: u8, fa: u8, fb: u8, single: bool },
    Fsub { fd: u8, fa: u8, fb: u8, single: bool },
    Fmul { fd: u8, fa: u8, fc: u8, single: bool },
    Fdiv { fd: u8, fa: u8, fb: u8, single: bool },
    Fmadd { fd: u8, fa: u8, fc: u8, fb: u8, single: bool },
    Fmsub { fd: u8, fa: u8, fc: u8, fb: u8, single: bool },
    Fnmadd { fd: u8, fa: u8, fc: u8, fb: u8, single: bool },
    Fnmsub { fd: u8, fa: u8, fc: u8, fb: u8, single: bool },
    Fsel { fd: u8, fa: u8, fc: u8, fb: u8 },
    Fmr { fd: u8, fb: u8 },
    Fneg { fd: u8, fb: u8 },
    Fabs { fd: u8, fb: u8 },
    Fnabs { fd: u8, fb: u8 },
    Frsp { fd: u8, fb: u8 },
    Fctiw { fd: u8, fb: u8 },
    Fctiwz { fd: u8, fb: u8 },
    Fcmpu { crf: u8, fa: u8, fb: u8 },
    Fcmpo { crf: u8, fa: u8, fb: u8 },
    Mffs { fd: u8 },
    Mtfsf { fm: u8, fb: u8 },
    Mtfsb0 { crbd: u8 },
    Mtfsb1 { crbd: u8 },

    // --- Fallback ---
    Unknown(u32),
}

pub fn decode(w: u32) -> Insn {
    let op = (w >> 26) & 0x3F;
    let rd = ((w >> 21) & 0x1F) as u8;
    let rs = rd;
    let ra = ((w >> 16) & 0x1F) as u8;
    let rb = ((w >> 11) & 0x1F) as u8;
    let rc_reg = ((w >> 6) & 0x1F) as u8;
    let rc = (w & 1) != 0;
    let simm = (w & 0xFFFF) as i16;
    let uimm = (w & 0xFFFF) as u16;

    match op {
        7 => Insn::Mulli { rd, ra, simm },
        8 => Insn::Subfic { rd, ra, simm },
        10 => Insn::Cmpli { crf: (rd >> 2) & 7, ra, uimm },
        11 => Insn::Cmpi { crf: (rd >> 2) & 7, ra, simm },
        12 => Insn::Addic { rd, ra, simm, rc: false },
        13 => Insn::Addic { rd, ra, simm, rc: true },
        14 => Insn::Addi { rd, ra, simm },
        15 => Insn::Addis { rd, ra, simm },
        16 => {
            let bd = (w & 0xFFFC) as i16;
            Insn::Bc {
                bo: rd,
                bi: ra,
                bd,
                aa: (w & 2) != 0,
                lk: rc,
            }
        }
        18 => {
            let mut li = (w & 0x03FF_FFFC) as i32;
            if (li & 0x0200_0000) != 0 {
                li |= !0x03FF_FFFF;
            }
            Insn::B {
                li,
                aa: (w & 2) != 0,
                lk: rc,
            }
        }
        19 => {
            let xo = (w >> 1) & 0x3FF;
            match xo {
                0 => Insn::Mcrf { bf: (rd >> 2) & 7, bfa: (ra >> 2) & 7 },
                16 => Insn::Bclr { bo: rd, bi: ra, lk: rc },
                33 => Insn::CrNor { bt: rd, ba: ra, bb: rb },
                129 => Insn::CrAndc { bt: rd, ba: ra, bb: rb },
                193 => Insn::CrXor { bt: rd, ba: ra, bb: rb },
                225 => Insn::CrNand { bt: rd, ba: ra, bb: rb },
                257 => Insn::CrAnd { bt: rd, ba: ra, bb: rb },
                289 => Insn::CrEqv { bt: rd, ba: ra, bb: rb },
                417 => Insn::CrOrc { bt: rd, ba: ra, bb: rb },
                449 => Insn::CrOr { bt: rd, ba: ra, bb: rb },
                528 => Insn::Bcctr { bo: rd, bi: ra, lk: rc },
                _ => Insn::Unknown(w),
            }
        }
        20 => Insn::Rlwimi { ra, rs, sh: rb, mb: rc_reg, me: ((w >> 1) & 0x1F) as u8, rc },
        21 => Insn::Rlwinm { ra, rs, sh: rb, mb: rc_reg, me: ((w >> 1) & 0x1F) as u8, rc },
        23 => Insn::Rlwnm { ra, rs, rb, mb: rc_reg, me: ((w >> 1) & 0x1F) as u8, rc },
        24 => Insn::Ori { ra, rs, uimm },
        25 => Insn::Oris { ra, rs, uimm },
        26 => Insn::Xori { ra, rs, uimm },
        27 => Insn::Xoris { ra, rs, uimm },
        28 => Insn::AndiDot { ra, rs, uimm },
        29 => Insn::AndisDot { ra, rs, uimm },
        31 => {
            let xo = (w >> 1) & 0x3FF;
            let spr = (((rb as u16) << 5) | (ra as u16)) & 0x3FF;
            match xo {
                0 => Insn::Cmp { crf: (rd >> 2) & 7, ra, rb },
                8 => Insn::Subfc { rd, ra, rb, rc },
                10 => Insn::Addc { rd, ra, rb, rc },
                11 => Insn::Mulhwu { rd, ra, rb, rc },
                19 => Insn::Mfcr { rd },
                23 => Insn::Lwzx { rd, ra, rb, update: false },
                24 => Insn::Slw { ra, rs, rb, rc },
                26 => Insn::Cntlzw { ra, rs, rc },
                28 => Insn::And { ra, rs, rb, rc },
                32 => Insn::Cmpl { crf: (rd >> 2) & 7, ra, rb },
                40 => Insn::Subf { rd, ra, rb, rc },
                55 => Insn::Lwzx { rd, ra, rb, update: true },
                60 => Insn::Andc { ra, rs, rb, rc },
                75 => Insn::Mulhw { rd, ra, rb, rc },
                87 => Insn::Lbzx { rd, ra, rb, update: false },
                104 => Insn::Neg { rd, ra, rc },
                119 => Insn::Lbzx { rd, ra, rb, update: true },
                124 => Insn::Nor { ra, rs, rb, rc },
                136 => Insn::Subfe { rd, ra, rb, rc },
                138 => Insn::Adde { rd, ra, rb, rc },
                144 => Insn::Mtcrf { crm: ((w >> 12) & 0xFF) as u8, rs },
                151 => Insn::Stwx { rs, ra, rb, update: false },
                183 => Insn::Stwx { rs, ra, rb, update: true },
                200 => Insn::Subfze { rd, ra, rc },
                202 => Insn::Addze { rd, ra, rc },
                215 => Insn::Stbx { rs, ra, rb, update: false },
                232 => Insn::Subfme { rd, ra, rc },
                234 => Insn::Addme { rd, ra, rc },
                235 => Insn::Mullw { rd, ra, rb, rc },
                247 => Insn::Stbx { rs, ra, rb, update: true },
                266 => Insn::Add { rd, ra, rb, rc },
                279 => Insn::Lhzx { rd, ra, rb, update: false },
                284 => Insn::Eqv { ra, rs, rb, rc },
                311 => Insn::Lhzx { rd, ra, rb, update: true },
                316 => Insn::Xor { ra, rs, rb, rc },
                339 => Insn::Mfspr { rd, spr },
                343 => Insn::Lhax { rd, ra, rb, update: false },
                375 => Insn::Lhax { rd, ra, rb, update: true },
                407 => Insn::Sthx { rs, ra, rb, update: false },
                412 => Insn::Orc { ra, rs, rb, rc },
                439 => Insn::Sthx { rs, ra, rb, update: true },
                444 => Insn::Or { ra, rs, rb, rc },
                459 => Insn::Divwu { rd, ra, rb, rc },
                467 => Insn::Mtspr { spr, rs },
                476 => Insn::Nand { ra, rs, rb, rc },
                491 => Insn::Divw { rd, ra, rb, rc },
                535 => Insn::Lfsx { fd: rd, ra, rb, update: false },
                536 => Insn::Srw { ra, rs, rb, rc },
                567 => Insn::Lfsx { fd: rd, ra, rb, update: true },
                599 => Insn::Lfdx { fd: rd, ra, rb, update: false },
                631 => Insn::Lfdx { fd: rd, ra, rb, update: true },
                663 => Insn::Stfsx { fs: rs, ra, rb, update: false },
                695 => Insn::Stfsx { fs: rs, ra, rb, update: true },
                727 => Insn::Stfdx { fs: rs, ra, rb, update: false },
                759 => Insn::Stfdx { fs: rs, ra, rb, update: true },
                792 => Insn::Sraw { ra, rs, rb, rc },
                824 => Insn::Srawi { ra, rs, sh: rb, rc },
                922 => Insn::Extsh { ra, rs, rc },
                954 => Insn::Extsb { ra, rs, rc },
                _ => Insn::Unknown(w),
            }
        }
        32 => Insn::Lwz { rd, ra, d: simm, update: false },
        33 => Insn::Lwz { rd, ra, d: simm, update: true },
        34 => Insn::Lbz { rd, ra, d: simm, update: false },
        35 => Insn::Lbz { rd, ra, d: simm, update: true },
        36 => Insn::Stw { rs, ra, d: simm, update: false },
        37 => Insn::Stw { rs, ra, d: simm, update: true },
        38 => Insn::Stb { rs, ra, d: simm, update: false },
        39 => Insn::Stb { rs, ra, d: simm, update: true },
        40 => Insn::Lhz { rd, ra, d: simm, update: false },
        41 => Insn::Lhz { rd, ra, d: simm, update: true },
        42 => Insn::Lha { rd, ra, d: simm, update: false },
        43 => Insn::Lha { rd, ra, d: simm, update: true },
        44 => Insn::Sth { rs, ra, d: simm, update: false },
        45 => Insn::Sth { rs, ra, d: simm, update: true },
        46 => Insn::Lmw { rd, ra, d: simm },
        47 => Insn::Stmw { rs, ra, d: simm },
        48 => Insn::Lfs { fd: rd, ra, d: simm, update: false },
        49 => Insn::Lfs { fd: rd, ra, d: simm, update: true },
        50 => Insn::Lfd { fd: rd, ra, d: simm, update: false },
        51 => Insn::Lfd { fd: rd, ra, d: simm, update: true },
        52 => Insn::Stfs { fs: rs, ra, d: simm, update: false },
        53 => Insn::Stfs { fs: rs, ra, d: simm, update: true },
        54 => Insn::Stfd { fs: rs, ra, d: simm, update: false },
        55 => Insn::Stfd { fs: rs, ra, d: simm, update: true },
        59 => {
            let xo5 = (w >> 1) & 0x1F;
            match xo5 {
                18 => Insn::Fdiv { fd: rd, fa: ra, fb: rb, single: true },
                20 => Insn::Fsub { fd: rd, fa: ra, fb: rb, single: true },
                21 => Insn::Fadd { fd: rd, fa: ra, fb: rb, single: true },
                25 => Insn::Fmul { fd: rd, fa: ra, fc: rc_reg, single: true },
                28 => Insn::Fmsub { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: true },
                29 => Insn::Fmadd { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: true },
                30 => Insn::Fnmsub { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: true },
                31 => Insn::Fnmadd { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: true },
                _ => Insn::Unknown(w),
            }
        }
        63 => {
            let xo5 = (w >> 1) & 0x1F;
            let xo10 = (w >> 1) & 0x3FF;
            match xo5 {
                18 => Insn::Fdiv { fd: rd, fa: ra, fb: rb, single: false },
                20 => Insn::Fsub { fd: rd, fa: ra, fb: rb, single: false },
                21 => Insn::Fadd { fd: rd, fa: ra, fb: rb, single: false },
                23 => Insn::Fsel { fd: rd, fa: ra, fc: rc_reg, fb: rb },
                25 => Insn::Fmul { fd: rd, fa: ra, fc: rc_reg, single: false },
                28 => Insn::Fmsub { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: false },
                29 => Insn::Fmadd { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: false },
                30 => Insn::Fnmsub { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: false },
                31 => Insn::Fnmadd { fd: rd, fa: ra, fc: rc_reg, fb: rb, single: false },
                _ => match xo10 {
                    0 => Insn::Fcmpu { crf: (rd >> 2) & 7, fa: ra, fb: rb },
                    12 => Insn::Frsp { fd: rd, fb: rb },
                    14 => Insn::Fctiw { fd: rd, fb: rb },
                    15 => Insn::Fctiwz { fd: rd, fb: rb },
                    32 => Insn::Fcmpo { crf: (rd >> 2) & 7, fa: ra, fb: rb },
                    38 => Insn::Mtfsb1 { crbd: rd },
                    40 => Insn::Fneg { fd: rd, fb: rb },
                    70 => Insn::Mtfsb0 { crbd: rd },
                    72 => Insn::Fmr { fd: rd, fb: rb },
                    136 => Insn::Fnabs { fd: rd, fb: rb },
                    264 => Insn::Fabs { fd: rd, fb: rb },
                    583 => Insn::Mffs { fd: rd },
                    711 => Insn::Mtfsf { fm: ((w >> 17) & 0xFF) as u8, fb: rb },
                    _ => Insn::Unknown(w),
                },
            }
        }
        _ => Insn::Unknown(w),
    }
}
