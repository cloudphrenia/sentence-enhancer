//! `extern "C"` runtime trampolines invoked by Cranelift-compiled PowerPC functions.

use crate::{CpuState, Runtime, RuntimeError};

/// Status code returned by `JitFn`: `0` = Ok, `1` = error stored in `Runtime::last_error`.
pub const JIT_OK: u32 = 0;
pub const JIT_ERR: u32 = 1;

pub unsafe extern "C" fn ppc_rt_read_u8(rt: *mut Runtime, addr: u32) -> u32 {
    unsafe { (*rt).mem.read_u8(addr) as u32 }
}

pub unsafe extern "C" fn ppc_rt_read_u16(rt: *mut Runtime, addr: u32) -> u32 {
    unsafe { (*rt).mem.read_u16(addr) as u32 }
}

pub unsafe extern "C" fn ppc_rt_read_i16(rt: *mut Runtime, addr: u32) -> u32 {
    unsafe { (*rt).mem.read_i16(addr) as i32 as u32 }
}

pub unsafe extern "C" fn ppc_rt_read_u32(rt: *mut Runtime, addr: u32) -> u32 {
    unsafe { (*rt).mem.read_u32(addr) }
}

pub unsafe extern "C" fn ppc_rt_read_f32(rt: *mut Runtime, addr: u32) -> f64 {
    unsafe { (*rt).mem.read_f32(addr) as f64 }
}

pub unsafe extern "C" fn ppc_rt_read_f64(rt: *mut Runtime, addr: u32) -> f64 {
    unsafe { (*rt).mem.read_f64(addr) }
}

pub unsafe extern "C" fn ppc_rt_write_u8(rt: *mut Runtime, addr: u32, v: u32) {
    unsafe { (*rt).mem.write_u8(addr, v as u8) }
}

pub unsafe extern "C" fn ppc_rt_write_u16(rt: *mut Runtime, addr: u32, v: u32) {
    unsafe { (*rt).mem.write_u16(addr, v as u16) }
}

pub unsafe extern "C" fn ppc_rt_write_u32(rt: *mut Runtime, addr: u32, v: u32) {
    unsafe { (*rt).mem.write_u32(addr, v) }
}

pub unsafe extern "C" fn ppc_rt_write_f32(rt: *mut Runtime, addr: u32, v: f64) {
    unsafe { (*rt).mem.write_f32(addr, v as f32) }
}

pub unsafe extern "C" fn ppc_rt_write_f64(rt: *mut Runtime, addr: u32, v: f64) {
    unsafe { (*rt).mem.write_f64(addr, v) }
}

pub unsafe extern "C" fn ppc_rt_call_guest(rt: *mut Runtime, target: u32) -> u32 {
    let rt_ref = unsafe { &mut *rt };
    match rt_ref.call_guest(target) {
        Ok(()) => JIT_OK,
        Err(e) => {
            rt_ref.set_last_error(e);
            JIT_ERR
        }
    }
}

pub unsafe extern "C" fn ppc_rt_unimplemented(rt: *mut Runtime, pc: u32, word: u32) -> u32 {
    let rt_ref = unsafe { &mut *rt };
    rt_ref.set_last_error(RuntimeError::UnimplementedInstruction { pc, word });
    JIT_ERR
}

pub unsafe extern "C" fn ppc_rt_eval_branch(cpu: *mut CpuState, bo: u32, bi: u32) -> u32 {
    if unsafe { (*cpu).eval_branch(bo, bi) } {
        1
    } else {
        0
    }
}

pub unsafe extern "C" fn ppc_rt_update_cr0(cpu: *mut CpuState, val: u32) {
    unsafe { (*cpu).update_cr0(val) }
}

pub unsafe extern "C" fn ppc_rt_cmp_signed(cpu: *mut CpuState, crf: u32, a: i32, b: i32) {
    unsafe { (*cpu).cmp_signed(crf, a, b) }
}

pub unsafe extern "C" fn ppc_rt_cmp_unsigned(cpu: *mut CpuState, crf: u32, a: u32, b: u32) {
    unsafe { (*cpu).cmp_unsigned(crf, a, b) }
}

pub unsafe extern "C" fn ppc_rt_cmp_float(cpu: *mut CpuState, crf: u32, a: f64, b: f64) {
    unsafe { (*cpu).cmp_float(crf, a, b) }
}

pub unsafe extern "C" fn ppc_rt_mtcrf(cpu: *mut CpuState, crm: u32, val: u32) {
    unsafe { (*cpu).mtcrf(crm, val) }
}

pub unsafe extern "C" fn ppc_rt_fctiw(x: f64) -> f64 {
    let iv = x.round().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32;
    f64::from_bits(iv as u64)
}

pub unsafe extern "C" fn ppc_rt_fctiwz(x: f64) -> f64 {
    let iv = x.trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32;
    f64::from_bits(iv as u64)
}

pub unsafe extern "C" fn ppc_rt_fmadd(a: f64, c: f64, b: f64) -> f64 {
    a.mul_add(c, b)
}

pub unsafe extern "C" fn ppc_rt_fmadds(a: f64, c: f64, b: f64) -> f64 {
    (a.mul_add(c, b) as f32) as f64
}
