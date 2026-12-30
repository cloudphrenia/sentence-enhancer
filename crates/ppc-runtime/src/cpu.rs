/// 32-bit PowerPC (G3/750, Mac OS PEF/CFM ABI) CPU register state.
/// `#[repr(C)]` guarantees fixed byte offsets for direct loads/stores from Cranelift JIT code.
#[repr(C)]
#[derive(Debug, Clone)]
pub struct CpuState {
    /// General Purpose Registers r0..r31 (r1 = SP, r2 = TOC/RTOC).
    pub r: [u32; 32],
    /// Floating Point Registers f0..f31 (always stored as IEEE-754 f64).
    pub f: [f64; 32],
    /// Condition Register (8 x 4-bit fields CR0..CR7, big-endian bit numbering 0..31).
    pub cr: u32,
    /// Link Register.
    pub lr: u32,
    /// Count Register.
    pub ctr: u32,
    /// Fixed-Point Exception Register (SO=bit0/0x8000_0000, OV=bit1/0x4000_0000, CA=bit2/0x2000_0000).
    pub xer: u32,
    /// Floating-Point Status and Control Register.
    pub fpscr: u32,
    /// Last known guest PC (for diagnostics and stack traces).
    pub pc: u32,
}

pub const XER_SO: u32 = 0x8000_0000;
pub const XER_OV: u32 = 0x4000_0000;
pub const XER_CA: u32 = 0x2000_0000;

/// Guaranteed `#[repr(C)]` field byte offsets inside `CpuState` (verified by unit test).
pub const CPU_OFF_R: i32 = 0;
pub const CPU_OFF_F: i32 = 128;
pub const CPU_OFF_CR: i32 = 384;
pub const CPU_OFF_LR: i32 = 388;
pub const CPU_OFF_CTR: i32 = 392;
pub const CPU_OFF_XER: i32 = 396;
pub const CPU_OFF_FPSCR: i32 = 400;
pub const CPU_OFF_PC: i32 = 404;

impl Default for CpuState {
    fn default() -> Self {
        Self {
            r: [0; 32],
            f: [0.0; 32],
            cr: 0,
            lr: 0,
            ctr: 0,
            xer: 0,
            fpscr: 0,
            pc: 0,
        }
    }
}

impl CpuState {
    #[inline]
    pub fn xer_so(&self) -> bool {
        (self.xer & XER_SO) != 0
    }

    #[inline]
    pub fn xer_ca(&self) -> u32 {
        if (self.xer & XER_CA) != 0 { 1 } else { 0 }
    }

    #[inline]
    pub fn set_xer_ca(&mut self, carry: bool) {
        if carry {
            self.xer |= XER_CA;
        } else {
            self.xer &= !XER_CA;
        }
    }

    /// Read PowerPC CR bit `bi` (0 = MSB of CR0, 31 = LSB of CR7).
    #[inline]
    pub fn cr_bit(&self, bi: u32) -> bool {
        ((self.cr >> (31 - (bi & 31))) & 1) != 0
    }

    /// Write PowerPC CR bit `bi` (0..31).
    #[inline]
    pub fn set_cr_bit(&mut self, bi: u32, val: bool) {
        let mask = 1u32 << (31 - (bi & 31));
        if val {
            self.cr |= mask;
        } else {
            self.cr &= !mask;
        }
    }

    #[inline]
    pub fn set_cr_field(&mut self, crf: u32, nibble: u32) {
        let shift = (7 - (crf & 7)) * 4;
        self.cr = (self.cr & !(0xF << shift)) | ((nibble & 0xF) << shift);
    }

    #[inline]
    pub fn get_cr_field(&self, crf: u32) -> u32 {
        let shift = (7 - (crf & 7)) * 4;
        (self.cr >> shift) & 0xF
    }

    /// Update CR0 from a 32-bit signed result (used by `.` instructions).
    #[inline]
    pub fn update_cr0(&mut self, val: u32) {
        let s = val as i32;
        let mut nib = if s < 0 {
            0b1000
        } else if s > 0 {
            0b0100
        } else {
            0b0010
        };
        if self.xer_so() {
            nib |= 0b0001;
        }
        self.set_cr_field(0, nib);
    }

    /// Signed 32-bit comparison updating CR field `crf`.
    #[inline]
    pub fn cmp_signed(&mut self, crf: u32, a: i32, b: i32) {
        let mut nib = if a < b {
            0b1000
        } else if a > b {
            0b0100
        } else {
            0b0010
        };
        if self.xer_so() {
            nib |= 0b0001;
        }
        self.set_cr_field(crf, nib);
    }

    /// Unsigned 32-bit comparison updating CR field `crf`.
    #[inline]
    pub fn cmp_unsigned(&mut self, crf: u32, a: u32, b: u32) {
        let mut nib = if a < b {
            0b1000
        } else if a > b {
            0b0100
        } else {
            0b0010
        };
        if self.xer_so() {
            nib |= 0b0001;
        }
        self.set_cr_field(crf, nib);
    }

    /// IEEE-754 floating-point comparison updating CR field `crf` (LT/GT/EQ/UN).
    #[inline]
    pub fn cmp_float(&mut self, crf: u32, a: f64, b: f64) {
        let nib = if a.is_nan() || b.is_nan() {
            0b0001
        } else if a < b {
            0b1000
        } else if a > b {
            0b0100
        } else {
            0b0010
        };
        self.set_cr_field(crf, nib);
    }

    /// Evaluate PowerPC `BO`/`BI` branch condition (decrementing CTR if BO[2]==0).
    #[inline]
    pub fn eval_branch(&mut self, bo: u32, bi: u32) -> bool {
        let ctr_ok = if (bo & 0x04) == 0 {
            self.ctr = self.ctr.wrapping_sub(1);
            let zero_branch = (bo & 0x02) != 0;
            if zero_branch {
                self.ctr == 0
            } else {
                self.ctr != 0
            }
        } else {
            true
        };
        let cond_ok = if (bo & 0x10) == 0 {
            let expected = (bo & 0x08) != 0;
            self.cr_bit(bi) == expected
        } else {
            true
        };
        ctr_ok && cond_ok
    }

    /// `mtcrf` helper: writes `val` to CR fields selected by 8-bit `crm`.
    #[inline]
    pub fn mtcrf(&mut self, crm: u32, val: u32) {
        let mut mask = 0u32;
        for i in 0..8 {
            if (crm & (1 << (7 - i))) != 0 {
                mask |= 0xF << ((7 - i) * 4);
            }
        }
        self.cr = (self.cr & !mask) | (val & mask);
    }

    /// Read SPR (`mfspr`): 1=XER, 8=LR, 9=CTR.
    #[inline]
    pub fn mfspr(&self, spr: u32) -> u32 {
        match spr {
            1 => self.xer,
            8 => self.lr,
            9 => self.ctr,
            _ => 0,
        }
    }

    /// Write SPR (`mtspr`): 1=XER, 8=LR, 9=CTR.
    #[inline]
    pub fn mtspr(&mut self, spr: u32, val: u32) {
        match spr {
            1 => self.xer = val,
            8 => self.lr = val,
            9 => self.ctr = val,
            _ => {}
        }
    }
}

/// PowerPC 32-bit circular bitmask from bit `mb` through `me` inclusive (0 = MSB, 31 = LSB).
#[inline]
pub const fn ppc_mask(mb: u32, me: u32) -> u32 {
    let mb = mb & 31;
    let me = me & 31;
    let left = 0xFFFF_FFFFu32 >> mb;
    let right = 0xFFFF_FFFFu32 << (31 - me);
    if mb <= me {
        left & right
    } else {
        left | right
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn test_ppc_mask() {
        assert_eq!(ppc_mask(0, 31), 0xFFFF_FFFF);
        assert_eq!(ppc_mask(0, 0), 0x8000_0000);
        assert_eq!(ppc_mask(31, 31), 0x0000_0001);
        assert_eq!(ppc_mask(24, 31), 0x0000_00FF);
        assert_eq!(ppc_mask(28, 3), 0xF000_000F);
    }

    #[test]
    fn test_cr_and_branch() {
        let mut cpu = CpuState::default();
        cpu.cmp_signed(0, -5, 10);
        assert!(cpu.cr_bit(0)); // LT
        assert!(!cpu.cr_bit(1)); // GT
        assert!(!cpu.cr_bit(2)); // EQ
        assert!(cpu.eval_branch(12, 0)); // blt
        assert!(!cpu.eval_branch(4, 0)); // bge

        cpu.ctr = 2;
        assert!(cpu.eval_branch(16, 0)); // bdnz -> ctr=1, taken
        assert!(!cpu.eval_branch(16, 0)); // bdnz -> ctr=0, not taken
    }

    #[test]
    fn test_cpu_state_repr_c_offsets() {
        assert_eq!(std::mem::offset_of!(CpuState, r) as i32, CPU_OFF_R);
        assert_eq!(std::mem::offset_of!(CpuState, f) as i32, CPU_OFF_F);
        assert_eq!(std::mem::offset_of!(CpuState, cr) as i32, CPU_OFF_CR);
        assert_eq!(std::mem::offset_of!(CpuState, lr) as i32, CPU_OFF_LR);
        assert_eq!(std::mem::offset_of!(CpuState, ctr) as i32, CPU_OFF_CTR);
        assert_eq!(std::mem::offset_of!(CpuState, xer) as i32, CPU_OFF_XER);
        assert_eq!(std::mem::offset_of!(CpuState, fpscr) as i32, CPU_OFF_FPSCR);
        assert_eq!(std::mem::offset_of!(CpuState, pc) as i32, CPU_OFF_PC);
    }
}
