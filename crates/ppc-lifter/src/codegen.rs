use std::collections::BTreeSet;
use std::fmt::Write;

use pef::symbols::{FunctionInfo, FunctionOrigin};
use pef::{LoadedPefImage, IMPORT_THUNK_BASE};

use crate::decode::{decode, Insn};

/// Sanitize a MacsBug / CodeWarrior C++ symbol name into a valid Rust identifier.
pub fn rust_fn_ident(f: &FunctionInfo) -> String {
    let mut s = String::with_capacity(f.name.len() + 16);
    write!(&mut s, "fn_{:06x}_", f.code_offset).unwrap();
    for ch in f.name.chars().take(64) {
        if ch.is_ascii_alphanumeric() || ch == '_' {
            s.push(ch);
        } else {
            s.push('_');
        }
    }
    s
}

#[inline]
fn ea_imm(ra: u8, d: i16) -> String {
    if ra == 0 {
        format!("0x{:08x}u32", d as i32 as u32)
    } else if d == 0 {
        format!("rt.cpu.r[{ra}]")
    } else {
        format!("rt.cpu.r[{ra}].wrapping_add(0x{:08x}u32)", d as i32 as u32)
    }
}

#[inline]
fn ea_idx(ra: u8, rb: u8) -> String {
    if ra == 0 {
        format!("rt.cpu.r[{rb}]")
    } else {
        format!("rt.cpu.r[{ra}].wrapping_add(rt.cpu.r[{rb}])")
    }
}

/// Lift a single PowerPC function from `image` into a standalone Pure Rust function.
pub fn lift_function(image: &LoadedPefImage, func: &FunctionInfo) -> String {
    let ident = rust_fn_ident(func);
    let mut out = String::with_capacity(1024);

    writeln!(&mut out, "/// Original: `{}` @ 0x{:08x}..0x{:08x}", func.name, image.code_base + func.code_offset, image.code_base + func.code_end).unwrap();
    writeln!(&mut out, "#[allow(unused_mut, unused_variables, unreachable_code, clippy::all)]").unwrap();
    writeln!(&mut out, "pub fn {ident}(rt: &mut ppc_runtime::Runtime) -> Result<(), ppc_runtime::RuntimeError> {{").unwrap();

    // Fast path for resolved cross-TOC import glue stubs!
    if func.origin == FunctionOrigin::ImportGlue {
        if let Some(glue) = image.import_glues.get(&func.code_offset) {
            if let Some(imp_idx) = glue.import_index {
                let thunk = IMPORT_THUNK_BASE + (imp_idx as u32) * 4;
                writeln!(&mut out, "    // Import glue -> {}::{}", glue.library_name.as_deref().unwrap_or("?"), glue.symbol_name.as_deref().unwrap_or("?")).unwrap();
                writeln!(&mut out, "    rt.mem.write_u32(rt.cpu.r[1].wrapping_add(20), rt.cpu.r[2]);").unwrap();
                writeln!(&mut out, "    rt.call_guest(0x{thunk:08x})").unwrap();
                writeln!(&mut out, "}}").unwrap();
                return out;
            }
        }
    }

    let start_off = func.code_offset as usize;
    let end_off = (func.code_end as usize).min(image.code.len());
    if start_off >= end_off {
        writeln!(&mut out, "    Ok(())").unwrap();
        writeln!(&mut out, "}}").unwrap();
        return out;
    }

    let fn_start_va = image.code_base + func.code_offset;
    let fn_end_va = image.code_base + (end_off as u32);

    // Pass 1: discover internal basic-block leaders (including relocated switch jump-table entries!).
    let mut leaders: BTreeSet<u32> = BTreeSet::new();
    leaders.insert(fn_start_va);
    let jt_start = image.jump_table_targets.partition_point(|&off| off < func.code_offset);
    for &jt_off in &image.jump_table_targets[jt_start..] {
        if jt_off >= end_off as u32 {
            break;
        }
        leaders.insert(image.code_base + jt_off);
    }

    let mut off = start_off;
    while off + 4 <= end_off {
        let va = image.code_base + off as u32;
        let next_va = va + 4;
        let w = u32::from_be_bytes(image.code[off..off + 4].try_into().unwrap());
        let insn = decode(w);
        match insn {
            Insn::B { li, aa, lk } => {
                let target = if aa { li as u32 } else { va.wrapping_add(li as u32) };
                if !lk && target >= fn_start_va && target < fn_end_va {
                    leaders.insert(target);
                }
                if next_va < fn_end_va {
                    leaders.insert(next_va);
                }
            }
            Insn::Bc { bd, aa, lk, .. } => {
                let target = if aa { bd as i32 as u32 } else { va.wrapping_add(bd as i32 as u32) };
                if !lk && target >= fn_start_va && target < fn_end_va {
                    leaders.insert(target);
                }
                if next_va < fn_end_va {
                    leaders.insert(next_va);
                }
            }
            Insn::Bclr { .. } | Insn::Bcctr { .. } => {
                if next_va < fn_end_va {
                    leaders.insert(next_va);
                }
            }
            _ => {}
        }
        off += 4;
    }

    let leader_vec: Vec<u32> = leaders.iter().copied().collect();
    let needs_loop = leader_vec.len() > 1;
    let indent = if needs_loop { "                " } else { "    " };

    if needs_loop {
        writeln!(&mut out, "    let mut pc: u32 = 0x{fn_start_va:08x};").unwrap();
        writeln!(&mut out, "    loop {{").unwrap();
        writeln!(&mut out, "        match pc {{").unwrap();
    }

    let mut last_terminated = false;
    for (bi, &blk_start) in leader_vec.iter().enumerate() {
        let blk_end = leader_vec.get(bi + 1).copied().unwrap_or(fn_end_va);
        if needs_loop {
            writeln!(&mut out, "            0x{blk_start:08x} => {{").unwrap();
        }
        let mut terminated = false;
        let mut cur_va = blk_start;
        while cur_va < blk_end {
            let c_off = (cur_va - image.code_base) as usize;
            let w = u32::from_be_bytes(image.code[c_off..c_off + 4].try_into().unwrap());
            let insn = decode(w);
            terminated = emit_insn(
                &mut out,
                indent,
                cur_va,
                w,
                insn,
                fn_start_va,
                fn_end_va,
                needs_loop,
            );
            cur_va += 4;
            if terminated {
                break;
            }
        }
        last_terminated = terminated;
        if needs_loop {
            if !terminated {
                if blk_end < fn_end_va {
                    writeln!(&mut out, "{indent}pc = 0x{blk_end:08x};").unwrap();
                } else if func.origin != FunctionOrigin::TracebackTable
                    && (fn_end_va - image.code_base) < image.code.len() as u32
                {
                    // Unnamed split chunks (such as _savegpr/_restgpr ladders) may fall through into the next label.
                    writeln!(&mut out, "{indent}return rt.call_guest(0x{fn_end_va:08x});").unwrap();
                } else {
                    writeln!(&mut out, "{indent}return Ok(());").unwrap();
                }
            }
            writeln!(&mut out, "            }}").unwrap();
        }
    }

    if needs_loop {
        writeln!(&mut out, "            other => return rt.call_guest(other),").unwrap();
        writeln!(&mut out, "        }}").unwrap();
        writeln!(&mut out, "    }}").unwrap();
    } else if !last_terminated {
        if func.origin != FunctionOrigin::TracebackTable
            && (fn_end_va - image.code_base) < image.code.len() as u32
        {
            writeln!(&mut out, "    rt.call_guest(0x{fn_end_va:08x})").unwrap();
        } else {
            writeln!(&mut out, "    Ok(())").unwrap();
        }
    }

    writeln!(&mut out, "}}").unwrap();
    out
}

/// Emit Rust statements for a single decoded PowerPC instruction. Returns `true` if control flow terminated the block.
#[allow(clippy::too_many_arguments)]
fn emit_insn(
    out: &mut String,
    ind: &str,
    va: u32,
    raw: u32,
    insn: Insn,
    fn_start: u32,
    fn_end: u32,
    in_loop: bool,
) -> bool {
    let next_va = va + 4;
    match insn {
        Insn::B { li, aa, lk } => {
            let target = if aa { li as u32 } else { va.wrapping_add(li as u32) };
            if lk {
                writeln!(out, "{ind}rt.cpu.lr = 0x{next_va:08x}; rt.call_guest(0x{target:08x})?;").unwrap();
                false
            } else if in_loop && target >= fn_start && target < fn_end {
                writeln!(out, "{ind}pc = 0x{target:08x}; continue;").unwrap();
                true
            } else {
                writeln!(out, "{ind}return rt.call_guest(0x{target:08x});").unwrap();
                true
            }
        }
        Insn::Bc { bo, bi, bd, aa, lk } => {
            let target = if aa { bd as i32 as u32 } else { va.wrapping_add(bd as i32 as u32) };
            if lk {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ rt.cpu.lr = 0x{next_va:08x}; rt.call_guest(0x{target:08x})?; }}").unwrap();
                false
            } else if in_loop && target >= fn_start && target < fn_end {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ pc = 0x{target:08x}; continue; }}").unwrap();
                false
            } else {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ return rt.call_guest(0x{target:08x}); }}").unwrap();
                false
            }
        }
        Insn::Bclr { bo, bi, lk } => {
            if !lk && (bo & 0x14) == 0x14 {
                writeln!(out, "{ind}return Ok(());").unwrap();
                true
            } else if !lk {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ return Ok(()); }}").unwrap();
                false
            } else {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ let t = rt.cpu.lr; rt.cpu.lr = 0x{next_va:08x}; rt.call_guest(t)?; }}").unwrap();
                false
            }
        }
        Insn::Bcctr { bo, bi, lk } => {
            let uncond = (bo & 0x10) != 0;
            if lk {
                if uncond {
                    writeln!(out, "{ind}rt.cpu.lr = 0x{next_va:08x}; rt.call_guest(rt.cpu.ctr)?;").unwrap();
                } else {
                    writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ rt.cpu.lr = 0x{next_va:08x}; rt.call_guest(rt.cpu.ctr)?; }}").unwrap();
                }
                false
            } else if uncond {
                if in_loop {
                    writeln!(out, "{ind}let t = rt.cpu.ctr; if t >= 0x{fn_start:08x} && t < 0x{fn_end:08x} {{ pc = t; continue; }} else {{ return rt.call_guest(t); }}").unwrap();
                } else {
                    writeln!(out, "{ind}return rt.call_guest(rt.cpu.ctr);").unwrap();
                }
                true
            } else {
                writeln!(out, "{ind}if rt.cpu.eval_branch({bo}, {bi}) {{ let t = rt.cpu.ctr; return rt.call_guest(t); }}").unwrap();
                false
            }
        }

        // --- CR ops ---
        Insn::CrAnd { bt, ba, bb } => { writeln!(out, "{ind}let v = rt.cpu.cr_bit({ba}) & rt.cpu.cr_bit({bb}); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrAndc { bt, ba, bb } => { writeln!(out, "{ind}let v = rt.cpu.cr_bit({ba}) & !rt.cpu.cr_bit({bb}); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrEqv { bt, ba, bb } => { writeln!(out, "{ind}let v = !(rt.cpu.cr_bit({ba}) ^ rt.cpu.cr_bit({bb})); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrNand { bt, ba, bb } => { writeln!(out, "{ind}let v = !(rt.cpu.cr_bit({ba}) & rt.cpu.cr_bit({bb})); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrNor { bt, ba, bb } => { writeln!(out, "{ind}let v = !(rt.cpu.cr_bit({ba}) | rt.cpu.cr_bit({bb})); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrOr { bt, ba, bb } => { writeln!(out, "{ind}let v = rt.cpu.cr_bit({ba}) | rt.cpu.cr_bit({bb}); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrOrc { bt, ba, bb } => { writeln!(out, "{ind}let v = rt.cpu.cr_bit({ba}) | !rt.cpu.cr_bit({bb}); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::CrXor { bt, ba, bb } => { writeln!(out, "{ind}let v = rt.cpu.cr_bit({ba}) ^ rt.cpu.cr_bit({bb}); rt.cpu.set_cr_bit({bt}, v);").unwrap(); false }
        Insn::Mcrf { bf, bfa } => { writeln!(out, "{ind}let nib = rt.cpu.get_cr_field({bfa}); rt.cpu.set_cr_field({bf}, nib);").unwrap(); false }
        Insn::Mfcr { rd } => { writeln!(out, "{ind}rt.cpu.r[{rd}] = rt.cpu.cr;").unwrap(); false }
        Insn::Mtcrf { crm, rs } => { writeln!(out, "{ind}rt.cpu.mtcrf({crm}, rt.cpu.r[{rs}]);").unwrap(); false }
        Insn::Mfspr { rd, spr } => { writeln!(out, "{ind}rt.cpu.r[{rd}] = rt.cpu.mfspr({spr});").unwrap(); false }
        Insn::Mtspr { spr, rs } => { writeln!(out, "{ind}rt.cpu.mtspr({spr}, rt.cpu.r[{rs}]);").unwrap(); false }

        // --- Immediate Integer ALU ---
        Insn::Addi { rd, ra, simm } => {
            if ra == 0 {
                writeln!(out, "{ind}rt.cpu.r[{rd}] = 0x{:08x};", simm as i32 as u32).unwrap();
            } else {
                writeln!(out, "{ind}rt.cpu.r[{rd}] = rt.cpu.r[{ra}].wrapping_add(0x{:08x});", simm as i32 as u32).unwrap();
            }
            false
        }
        Insn::Addis { rd, ra, simm } => {
            let imm = (simm as u16 as u32) << 16;
            if ra == 0 {
                writeln!(out, "{ind}rt.cpu.r[{rd}] = 0x{imm:08x};").unwrap();
            } else {
                writeln!(out, "{ind}rt.cpu.r[{rd}] = rt.cpu.r[{ra}].wrapping_add(0x{imm:08x});").unwrap();
            }
            false
        }
        Insn::Addic { rd, ra, simm, rc } => {
            let imm = simm as i32 as u32;
            writeln!(out, "{ind}let (res, ca) = rt.cpu.r[{ra}].overflowing_add(0x{imm:08x}); rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca(ca);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subfic { rd, ra, simm } => {
            let imm = simm as i32 as u32;
            writeln!(out, "{ind}let a = !rt.cpu.r[{ra}]; let s1 = (a as u64) + (0x{imm:08x}u64) + 1; rt.cpu.r[{rd}] = s1 as u32; rt.cpu.set_xer_ca((s1 >> 32) != 0);").unwrap();
            false
        }
        Insn::Mulli { rd, ra, simm } => {
            writeln!(out, "{ind}rt.cpu.r[{rd}] = (rt.cpu.r[{ra}] as i32).wrapping_mul({simm}i32) as u32;").unwrap();
            false
        }
        Insn::AndiDot { ra, rs, uimm } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{rs}] & 0x{uimm:04x}; rt.cpu.r[{ra}] = res; rt.cpu.update_cr0(res);").unwrap();
            false
        }
        Insn::AndisDot { ra, rs, uimm } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{rs}] & 0x{:08x}; rt.cpu.r[{ra}] = res; rt.cpu.update_cr0(res);", (uimm as u32) << 16).unwrap();
            false
        }
        Insn::Ori { ra, rs, uimm } => {
            if !(ra == 0 && rs == 0 && uimm == 0) {
                writeln!(out, "{ind}rt.cpu.r[{ra}] = rt.cpu.r[{rs}] | 0x{uimm:04x};").unwrap();
            }
            false
        }
        Insn::Oris { ra, rs, uimm } => {
            writeln!(out, "{ind}rt.cpu.r[{ra}] = rt.cpu.r[{rs}] | 0x{:08x};", (uimm as u32) << 16).unwrap();
            false
        }
        Insn::Xori { ra, rs, uimm } => {
            writeln!(out, "{ind}rt.cpu.r[{ra}] = rt.cpu.r[{rs}] ^ 0x{uimm:04x};").unwrap();
            false
        }
        Insn::Xoris { ra, rs, uimm } => {
            writeln!(out, "{ind}rt.cpu.r[{ra}] = rt.cpu.r[{rs}] ^ 0x{:08x};", (uimm as u32) << 16).unwrap();
            false
        }

        // --- Compares ---
        Insn::Cmpi { crf, ra, simm } => { writeln!(out, "{ind}rt.cpu.cmp_signed({crf}, rt.cpu.r[{ra}] as i32, {simm}i32);").unwrap(); false }
        Insn::Cmpli { crf, ra, uimm } => { writeln!(out, "{ind}rt.cpu.cmp_unsigned({crf}, rt.cpu.r[{ra}], {uimm}u32);").unwrap(); false }
        Insn::Cmp { crf, ra, rb } => { writeln!(out, "{ind}rt.cpu.cmp_signed({crf}, rt.cpu.r[{ra}] as i32, rt.cpu.r[{rb}] as i32);").unwrap(); false }
        Insn::Cmpl { crf, ra, rb } => { writeln!(out, "{ind}rt.cpu.cmp_unsigned({crf}, rt.cpu.r[{ra}], rt.cpu.r[{rb}]);").unwrap(); false }

        // --- Register ALU ---
        Insn::Add { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{ra}].wrapping_add(rt.cpu.r[{rb}]); rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Addc { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let (res, ca) = rt.cpu.r[{ra}].overflowing_add(rt.cpu.r[{rb}]); rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca(ca);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Adde { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let s = (rt.cpu.r[{ra}] as u64) + (rt.cpu.r[{rb}] as u64) + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Addme { rd, ra, rc } => {
            writeln!(out, "{ind}let s = (rt.cpu.r[{ra}] as u64) + 0xFFFF_FFFFu64 + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Addze { rd, ra, rc } => {
            writeln!(out, "{ind}let s = (rt.cpu.r[{ra}] as u64) + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subf { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{rb}].wrapping_sub(rt.cpu.r[{ra}]); rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subfc { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let s = (!rt.cpu.r[{ra}] as u64) + (rt.cpu.r[{rb}] as u64) + 1; let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subfe { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let s = (!rt.cpu.r[{ra}] as u64) + (rt.cpu.r[{rb}] as u64) + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subfme { rd, ra, rc } => {
            writeln!(out, "{ind}let s = (!rt.cpu.r[{ra}] as u64) + 0xFFFF_FFFFu64 + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Subfze { rd, ra, rc } => {
            writeln!(out, "{ind}let s = (!rt.cpu.r[{ra}] as u64) + (rt.cpu.xer_ca() as u64); let res = s as u32; rt.cpu.r[{rd}] = res; rt.cpu.set_xer_ca((s >> 32) != 0);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Neg { rd, ra, rc } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{ra}].wrapping_neg(); rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Mullw { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let res = rt.cpu.r[{ra}].wrapping_mul(rt.cpu.r[{rb}]); rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Mulhw { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let res = (((rt.cpu.r[{ra}] as i32 as i64) * (rt.cpu.r[{rb}] as i32 as i64)) >> 32) as u32; rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Mulhwu { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let res = (((rt.cpu.r[{ra}] as u64) * (rt.cpu.r[{rb}] as u64)) >> 32) as u32; rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Divw { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let a = rt.cpu.r[{ra}] as i32; let b = rt.cpu.r[{rb}] as i32; let res = if b == 0 || (a == i32::MIN && b == -1) {{ 0 }} else {{ a.wrapping_div(b) as u32 }}; rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Divwu { rd, ra, rb, rc } => {
            writeln!(out, "{ind}let b = rt.cpu.r[{rb}]; let res = if b == 0 {{ 0 }} else {{ rt.cpu.r[{ra}] / b }}; rt.cpu.r[{rd}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }

        // --- Bitwise / Shifts / Rotates ---
        Insn::And { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}] & rt.cpu.r[{rb}]; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Andc { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}] & !rt.cpu.r[{rb}]; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Or { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}] | rt.cpu.r[{rb}]; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Orc { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}] | !rt.cpu.r[{rb}]; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Xor { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}] ^ rt.cpu.r[{rb}]; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Nand { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = !(rt.cpu.r[{rs}] & rt.cpu.r[{rb}]); rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Nor { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = !(rt.cpu.r[{rs}] | rt.cpu.r[{rb}]); rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Eqv { ra, rs, rb, rc } => { writeln!(out, "{ind}let res = !(rt.cpu.r[{rs}] ^ rt.cpu.r[{rb}]); rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Extsb { ra, rs, rc } => { writeln!(out, "{ind}let res = (rt.cpu.r[{rs}] as i8 as i32) as u32; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Extsh { ra, rs, rc } => { writeln!(out, "{ind}let res = (rt.cpu.r[{rs}] as i16 as i32) as u32; rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Cntlzw { ra, rs, rc } => { writeln!(out, "{ind}let res = rt.cpu.r[{rs}].leading_zeros(); rt.cpu.r[{ra}] = res;").unwrap(); if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); } false }
        Insn::Slw { ra, rs, rb, rc } => {
            writeln!(out, "{ind}let sh = rt.cpu.r[{rb}] & 0x3F; let res = if sh < 32 {{ rt.cpu.r[{rs}] << sh }} else {{ 0 }}; rt.cpu.r[{ra}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Srw { ra, rs, rb, rc } => {
            writeln!(out, "{ind}let sh = rt.cpu.r[{rb}] & 0x3F; let res = if sh < 32 {{ rt.cpu.r[{rs}] >> sh }} else {{ 0 }}; rt.cpu.r[{ra}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Sraw { ra, rs, rb, rc } => {
            writeln!(out, "{ind}let s = rt.cpu.r[{rs}] as i32; let sh = rt.cpu.r[{rb}] & 0x3F; let (res, ca) = if sh == 0 {{ (s as u32, false) }} else if sh < 32 {{ ((s >> sh) as u32, s < 0 && ((rt.cpu.r[{rs}] & ((1u32 << sh) - 1)) != 0)) }} else {{ ((s >> 31) as u32, s < 0) }}; rt.cpu.r[{ra}] = res; rt.cpu.set_xer_ca(ca);").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Srawi { ra, rs, sh, rc } => {
            if sh == 0 {
                writeln!(out, "{ind}let res = rt.cpu.r[{rs}]; rt.cpu.r[{ra}] = res; rt.cpu.set_xer_ca(false);").unwrap();
            } else {
                let mask = (1u32 << sh) - 1;
                writeln!(out, "{ind}let s = rt.cpu.r[{rs}] as i32; let res = (s >> {sh}) as u32; rt.cpu.r[{ra}] = res; rt.cpu.set_xer_ca(s < 0 && (rt.cpu.r[{rs}] & 0x{mask:08x}) != 0);").unwrap();
            }
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Rlwinm { ra, rs, sh, mb, me, rc } => {
            let mask = ppc_mask(mb as u32, me as u32);
            writeln!(out, "{ind}let res = rt.cpu.r[{rs}].rotate_left({sh}) & 0x{mask:08x}; rt.cpu.r[{ra}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Rlwimi { ra, rs, sh, mb, me, rc } => {
            let mask = ppc_mask(mb as u32, me as u32);
            writeln!(out, "{ind}let res = (rt.cpu.r[{rs}].rotate_left({sh}) & 0x{mask:08x}) | (rt.cpu.r[{ra}] & !0x{mask:08x}); rt.cpu.r[{ra}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }
        Insn::Rlwnm { ra, rs, rb, mb, me, rc } => {
            let mask = ppc_mask(mb as u32, me as u32);
            writeln!(out, "{ind}let res = rt.cpu.r[{rs}].rotate_left(rt.cpu.r[{rb}] & 31) & 0x{mask:08x}; rt.cpu.r[{ra}] = res;").unwrap();
            if rc { writeln!(out, "{ind}rt.cpu.update_cr0(res);").unwrap(); }
            false
        }

        // --- Integer Loads & Stores ---
        Insn::Lbz { rd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u8(ea) as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lhz { rd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u16(ea) as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lha { rd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_i16(ea) as i32 as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lwz { rd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u32(ea);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stb { rs, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u8(ea, rt.cpu.r[{rs}] as u8);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Sth { rs, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u16(ea, rt.cpu.r[{rs}] as u16);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stw { rs, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u32(ea, rt.cpu.r[{rs}]);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lbzx { rd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u8(ea) as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lhzx { rd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u16(ea) as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lhax { rd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_i16(ea) as i32 as u32;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lwzx { rd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.r[{rd}] = rt.mem.read_u32(ea);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stbx { rs, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u8(ea, rt.cpu.r[{rs}] as u8);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Sthx { rs, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u16(ea, rt.cpu.r[{rs}] as u16);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stwx { rs, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_u32(ea, rt.cpu.r[{rs}]);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lmw { rd, ra, d } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let mut ea = {ea}; for reg in {rd}..32 {{ rt.cpu.r[reg] = rt.mem.read_u32(ea); ea = ea.wrapping_add(4); }}").unwrap();
            false
        }
        Insn::Stmw { rs, ra, d } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let mut ea = {ea}; for reg in {rs}..32 {{ rt.mem.write_u32(ea, rt.cpu.r[reg]); ea = ea.wrapping_add(4); }}").unwrap();
            false
        }

        // --- FP Loads & Stores ---
        Insn::Lfs { fd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.f[{fd}] = rt.mem.read_f32(ea) as f64;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lfd { fd, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.f[{fd}] = rt.mem.read_f64(ea);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stfs { fs, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_f32(ea, rt.cpu.f[{fs}] as f32);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stfd { fs, ra, d, update } => {
            let ea = ea_imm(ra, d);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_f64(ea, rt.cpu.f[{fs}]);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lfsx { fd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.f[{fd}] = rt.mem.read_f32(ea) as f64;").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Lfdx { fd, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.cpu.f[{fd}] = rt.mem.read_f64(ea);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stfsx { fs, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_f32(ea, rt.cpu.f[{fs}] as f32);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }
        Insn::Stfdx { fs, ra, rb, update } => {
            let ea = ea_idx(ra, rb);
            writeln!(out, "{ind}let ea = {ea}; rt.mem.write_f64(ea, rt.cpu.f[{fs}]);").unwrap();
            if update { writeln!(out, "{ind}rt.cpu.r[{ra}] = ea;").unwrap(); }
            false
        }

        // --- FP Arithmetic ---
        Insn::Fadd { fd, fa, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((rt.cpu.f[{fa}] + rt.cpu.f[{fb}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}] + rt.cpu.f[{fb}];").unwrap(); }
            false
        }
        Insn::Fsub { fd, fa, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((rt.cpu.f[{fa}] - rt.cpu.f[{fb}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}] - rt.cpu.f[{fb}];").unwrap(); }
            false
        }
        Insn::Fmul { fd, fa, fc, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((rt.cpu.f[{fa}] * rt.cpu.f[{fc}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}] * rt.cpu.f[{fc}];").unwrap(); }
            false
        }
        Insn::Fdiv { fd, fa, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((rt.cpu.f[{fa}] / rt.cpu.f[{fb}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}] / rt.cpu.f[{fb}];").unwrap(); }
            false
        }
        Insn::Fmadd { fd, fa, fc, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = (rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], rt.cpu.f[{fb}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], rt.cpu.f[{fb}]);").unwrap(); }
            false
        }
        Insn::Fmsub { fd, fa, fc, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = (rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], -rt.cpu.f[{fb}]) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], -rt.cpu.f[{fb}]);").unwrap(); }
            false
        }
        Insn::Fnmadd { fd, fa, fc, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((-rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], rt.cpu.f[{fb}])) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = -rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], rt.cpu.f[{fb}]);").unwrap(); }
            false
        }
        Insn::Fnmsub { fd, fa, fc, fb, single } => {
            if single { writeln!(out, "{ind}rt.cpu.f[{fd}] = ((-rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], -rt.cpu.f[{fb}])) as f32) as f64;").unwrap(); }
            else { writeln!(out, "{ind}rt.cpu.f[{fd}] = -rt.cpu.f[{fa}].mul_add(rt.cpu.f[{fc}], -rt.cpu.f[{fb}]);").unwrap(); }
            false
        }
        Insn::Fsel { fd, fa, fc, fb } => {
            writeln!(out, "{ind}rt.cpu.f[{fd}] = if rt.cpu.f[{fa}] >= 0.0 {{ rt.cpu.f[{fc}] }} else {{ rt.cpu.f[{fb}] }};").unwrap();
            false
        }
        Insn::Fmr { fd, fb } => { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fb}];").unwrap(); false }
        Insn::Fneg { fd, fb } => { writeln!(out, "{ind}rt.cpu.f[{fd}] = -rt.cpu.f[{fb}];").unwrap(); false }
        Insn::Fabs { fd, fb } => { writeln!(out, "{ind}rt.cpu.f[{fd}] = rt.cpu.f[{fb}].abs();").unwrap(); false }
        Insn::Fnabs { fd, fb } => { writeln!(out, "{ind}rt.cpu.f[{fd}] = -rt.cpu.f[{fb}].abs();").unwrap(); false }
        Insn::Frsp { fd, fb } => { writeln!(out, "{ind}rt.cpu.f[{fd}] = (rt.cpu.f[{fb}] as f32) as f64;").unwrap(); false }
        Insn::Fctiw { fd, fb } => {
            writeln!(out, "{ind}let iv = rt.cpu.f[{fb}].round().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32; rt.cpu.f[{fd}] = f64::from_bits(iv as u64);").unwrap();
            false
        }
        Insn::Fctiwz { fd, fb } => {
            writeln!(out, "{ind}let iv = rt.cpu.f[{fb}].trunc().clamp(i32::MIN as f64, i32::MAX as f64) as i32 as u32; rt.cpu.f[{fd}] = f64::from_bits(iv as u64);").unwrap();
            false
        }
        Insn::Fcmpu { crf, fa, fb } | Insn::Fcmpo { crf, fa, fb } => {
            writeln!(out, "{ind}rt.cpu.cmp_float({crf}, rt.cpu.f[{fa}], rt.cpu.f[{fb}]);").unwrap();
            false
        }
        Insn::Mffs { fd } => {
            writeln!(out, "{ind}rt.cpu.f[{fd}] = f64::from_bits(rt.cpu.fpscr as u64);").unwrap();
            false
        }
        Insn::Mtfsf { fm, fb } => {
            writeln!(out, "{ind}let _ = ({fm}, rt.cpu.f[{fb}]); // mtfsf").unwrap();
            false
        }
        Insn::Mtfsb0 { crbd } => {
            writeln!(out, "{ind}rt.cpu.fpscr &= !(1u32 << (31 - {crbd}));").unwrap();
            false
        }
        Insn::Mtfsb1 { crbd } => {
            writeln!(out, "{ind}rt.cpu.fpscr |= 1u32 << (31 - {crbd});").unwrap();
            false
        }
        Insn::Unknown(_) => {
            writeln!(out, "{ind}return Err(ppc_runtime::RuntimeError::UnimplementedInstruction {{ pc: 0x{va:08x}, word: 0x{raw:08x} }});").unwrap();
            true
        }
    }
}

const fn ppc_mask(mb: u32, me: u32) -> u32 {
    let mb = mb & 31;
    let me = me & 31;
    let left = 0xFFFF_FFFFu32 >> mb;
    let right = 0xFFFF_FFFFu32 << (31 - me);
    if mb <= me { left & right } else { left | right }
}
