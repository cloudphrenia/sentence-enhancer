//! Pure-Rust In-App Cranelift PowerPC -> Native (`x86_64` / `arm64`) JIT Recompiler.
//!
//! Compiles PowerPC G3/750 functions from a `LoadedPefImage` directly into native host
//! machine code on demand, with bit-for-bit parity against `ppc-lifter` (`spt-recomp`).

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::sync::Arc;

use cranelift_codegen::ir::condcodes::{FloatCC, IntCC};
use cranelift_codegen::ir::{types, AbiParam, Block, FuncRef, InstBuilder, MemFlags, Signature, Value};
use cranelift_codegen::settings::{self, Configurable};
use cranelift_codegen::Context;
use cranelift_frontend::{FunctionBuilder, FunctionBuilderContext, Switch};
use cranelift_jit::{JITBuilder, JITModule};
use cranelift_module::{FuncId, Linkage, Module};
use pef::symbols::{FunctionInfo, FunctionOrigin};
use pef::{LoadedPefImage, IMPORT_THUNK_BASE};
use ppc_runtime::decode::{decode, Insn};
use ppc_runtime::jit_abi::{
    ppc_rt_call_guest, ppc_rt_cmp_float, ppc_rt_cmp_signed, ppc_rt_cmp_unsigned, ppc_rt_eval_branch,
    ppc_rt_fctiw, ppc_rt_fctiwz, ppc_rt_fmadd, ppc_rt_fmadds, ppc_rt_mtcrf, ppc_rt_read_f32,
    ppc_rt_read_f64, ppc_rt_read_i16, ppc_rt_read_u16, ppc_rt_read_u32, ppc_rt_read_u8,
    ppc_rt_unimplemented, ppc_rt_update_cr0, ppc_rt_write_f32, ppc_rt_write_f64, ppc_rt_write_u16,
    ppc_rt_write_u32, ppc_rt_write_u8, JIT_ERR, JIT_OK,
};
use ppc_runtime::{
    ppc_mask, JitCompiler, JitFn, RuntimeError, CPU_OFF_CR, CPU_OFF_CTR, CPU_OFF_F, CPU_OFF_FPSCR,
    CPU_OFF_LR, CPU_OFF_R, CPU_OFF_XER, XER_CA,
};

struct HelperIds {
    read_u8: FuncId,
    read_u16: FuncId,
    read_i16: FuncId,
    read_u32: FuncId,
    read_f32: FuncId,
    read_f64: FuncId,
    write_u8: FuncId,
    write_u16: FuncId,
    write_u32: FuncId,
    write_f32: FuncId,
    write_f64: FuncId,
    call_guest: FuncId,
    unimplemented: FuncId,
    eval_branch: FuncId,
    update_cr0: FuncId,
    cmp_signed: FuncId,
    cmp_unsigned: FuncId,
    cmp_float: FuncId,
    mtcrf: FuncId,
    fctiw: FuncId,
    fctiwz: FuncId,
    fmadd: FuncId,
    fmadds: FuncId,
}

struct HelperRefs {
    read_u8: FuncRef,
    read_u16: FuncRef,
    read_i16: FuncRef,
    read_u32: FuncRef,
    read_f32: FuncRef,
    read_f64: FuncRef,
    write_u8: FuncRef,
    write_u16: FuncRef,
    write_u32: FuncRef,
    write_f32: FuncRef,
    write_f64: FuncRef,
    call_guest: FuncRef,
    unimplemented: FuncRef,
    eval_branch: FuncRef,
    update_cr0: FuncRef,
    cmp_signed: FuncRef,
    cmp_unsigned: FuncRef,
    cmp_float: FuncRef,
    mtcrf: FuncRef,
    fctiw: FuncRef,
    fctiwz: FuncRef,
    fmadd: FuncRef,
    fmadds: FuncRef,
}

/// On-demand Cranelift JIT backend for PowerPC PEF executables.
pub struct PpcJitCompiler {
    image: Arc<LoadedPefImage>,
    fn_by_addr: HashMap<u32, usize>,
    module: JITModule,
    ctx: Context,
    fb_ctx: FunctionBuilderContext,
    ptr_ty: types::Type,
    helpers: HelperIds,
    compiled_count: usize,
}

impl PpcJitCompiler {
    pub fn new(image: Arc<LoadedPefImage>) -> Result<Self, RuntimeError> {
        let mut flag_builder = settings::builder();
        flag_builder
            .set("use_colocated_libcalls", "false")
            .map_err(|e| RuntimeError::Custom(format!("cranelift flag error: {e}")))?;
        flag_builder
            .set("is_pic", "false")
            .map_err(|e| RuntimeError::Custom(format!("cranelift flag error: {e}")))?;
        flag_builder
            .set("opt_level", "speed")
            .map_err(|e| RuntimeError::Custom(format!("cranelift flag error: {e}")))?;

        let isa_builder = cranelift_native::builder()
            .map_err(|e| RuntimeError::Custom(format!("host ISA unsupported by Cranelift: {e}")))?;
        let isa = isa_builder
            .finish(settings::Flags::new(flag_builder))
            .map_err(|e| RuntimeError::Custom(format!("cranelift ISA error: {e}")))?;

        let mut builder = JITBuilder::with_isa(isa, cranelift_module::default_libcall_names());
        builder.symbol("ppc_rt_read_u8", ppc_rt_read_u8 as *const u8);
        builder.symbol("ppc_rt_read_u16", ppc_rt_read_u16 as *const u8);
        builder.symbol("ppc_rt_read_i16", ppc_rt_read_i16 as *const u8);
        builder.symbol("ppc_rt_read_u32", ppc_rt_read_u32 as *const u8);
        builder.symbol("ppc_rt_read_f32", ppc_rt_read_f32 as *const u8);
        builder.symbol("ppc_rt_read_f64", ppc_rt_read_f64 as *const u8);
        builder.symbol("ppc_rt_write_u8", ppc_rt_write_u8 as *const u8);
        builder.symbol("ppc_rt_write_u16", ppc_rt_write_u16 as *const u8);
        builder.symbol("ppc_rt_write_u32", ppc_rt_write_u32 as *const u8);
        builder.symbol("ppc_rt_write_f32", ppc_rt_write_f32 as *const u8);
        builder.symbol("ppc_rt_write_f64", ppc_rt_write_f64 as *const u8);
        builder.symbol("ppc_rt_call_guest", ppc_rt_call_guest as *const u8);
        builder.symbol("ppc_rt_unimplemented", ppc_rt_unimplemented as *const u8);
        builder.symbol("ppc_rt_eval_branch", ppc_rt_eval_branch as *const u8);
        builder.symbol("ppc_rt_update_cr0", ppc_rt_update_cr0 as *const u8);
        builder.symbol("ppc_rt_cmp_signed", ppc_rt_cmp_signed as *const u8);
        builder.symbol("ppc_rt_cmp_unsigned", ppc_rt_cmp_unsigned as *const u8);
        builder.symbol("ppc_rt_cmp_float", ppc_rt_cmp_float as *const u8);
        builder.symbol("ppc_rt_mtcrf", ppc_rt_mtcrf as *const u8);
        builder.symbol("ppc_rt_fctiw", ppc_rt_fctiw as *const u8);
        builder.symbol("ppc_rt_fctiwz", ppc_rt_fctiwz as *const u8);
        builder.symbol("ppc_rt_fmadd", ppc_rt_fmadd as *const u8);
        builder.symbol("ppc_rt_fmadds", ppc_rt_fmadds as *const u8);

        let mut module = JITModule::new(builder);
        let ptr_ty = module.target_config().pointer_type();

        let decl = |m: &mut JITModule,
                    name: &str,
                    params: &[types::Type],
                    rets: &[types::Type]|
         -> Result<FuncId, RuntimeError> {
            let mut sig = m.make_signature();
            for &p in params {
                sig.params.push(AbiParam::new(p));
            }
            for &r in rets {
                sig.returns.push(AbiParam::new(r));
            }
            m.declare_function(name, Linkage::Import, &sig)
                .map_err(|e| RuntimeError::Custom(format!("declare {name}: {e}")))
        };

        let helpers = HelperIds {
            read_u8: decl(&mut module, "ppc_rt_read_u8", &[ptr_ty, types::I32], &[types::I32])?,
            read_u16: decl(&mut module, "ppc_rt_read_u16", &[ptr_ty, types::I32], &[types::I32])?,
            read_i16: decl(&mut module, "ppc_rt_read_i16", &[ptr_ty, types::I32], &[types::I32])?,
            read_u32: decl(&mut module, "ppc_rt_read_u32", &[ptr_ty, types::I32], &[types::I32])?,
            read_f32: decl(&mut module, "ppc_rt_read_f32", &[ptr_ty, types::I32], &[types::F64])?,
            read_f64: decl(&mut module, "ppc_rt_read_f64", &[ptr_ty, types::I32], &[types::F64])?,
            write_u8: decl(&mut module, "ppc_rt_write_u8", &[ptr_ty, types::I32, types::I32], &[])?,
            write_u16: decl(&mut module, "ppc_rt_write_u16", &[ptr_ty, types::I32, types::I32], &[])?,
            write_u32: decl(&mut module, "ppc_rt_write_u32", &[ptr_ty, types::I32, types::I32], &[])?,
            write_f32: decl(&mut module, "ppc_rt_write_f32", &[ptr_ty, types::I32, types::F64], &[])?,
            write_f64: decl(&mut module, "ppc_rt_write_f64", &[ptr_ty, types::I32, types::F64], &[])?,
            call_guest: decl(&mut module, "ppc_rt_call_guest", &[ptr_ty, types::I32], &[types::I32])?,
            unimplemented: decl(
                &mut module,
                "ppc_rt_unimplemented",
                &[ptr_ty, types::I32, types::I32],
                &[types::I32],
            )?,
            eval_branch: decl(
                &mut module,
                "ppc_rt_eval_branch",
                &[ptr_ty, types::I32, types::I32],
                &[types::I32],
            )?,
            update_cr0: decl(&mut module, "ppc_rt_update_cr0", &[ptr_ty, types::I32], &[])?,
            cmp_signed: decl(
                &mut module,
                "ppc_rt_cmp_signed",
                &[ptr_ty, types::I32, types::I32, types::I32],
                &[],
            )?,
            cmp_unsigned: decl(
                &mut module,
                "ppc_rt_cmp_unsigned",
                &[ptr_ty, types::I32, types::I32, types::I32],
                &[],
            )?,
            cmp_float: decl(
                &mut module,
                "ppc_rt_cmp_float",
                &[ptr_ty, types::I32, types::F64, types::F64],
                &[],
            )?,
            mtcrf: decl(&mut module, "ppc_rt_mtcrf", &[ptr_ty, types::I32, types::I32], &[])?,
            fctiw: decl(&mut module, "ppc_rt_fctiw", &[types::F64], &[types::F64])?,
            fctiwz: decl(&mut module, "ppc_rt_fctiwz", &[types::F64], &[types::F64])?,
            fmadd: decl(
                &mut module,
                "ppc_rt_fmadd",
                &[types::F64, types::F64, types::F64],
                &[types::F64],
            )?,
            fmadds: decl(
                &mut module,
                "ppc_rt_fmadds",
                &[types::F64, types::F64, types::F64],
                &[types::F64],
            )?,
        };

        let mut fn_by_addr = HashMap::with_capacity(image.functions.len());
        for (i, f) in image.functions.iter().enumerate() {
            fn_by_addr.insert(image.code_base + f.code_offset, i);
        }

        let ctx = module.make_context();
        Ok(Self {
            image,
            fn_by_addr,
            module,
            ctx,
            fb_ctx: FunctionBuilderContext::new(),
            ptr_ty,
            helpers,
            compiled_count: 0,
        })
    }

    pub fn compiled_count(&self) -> usize {
        self.compiled_count
    }

    fn resolve_function(&self, guest_addr: u32) -> FunctionInfo {
        if let Some(&idx) = self.fn_by_addr.get(&guest_addr) {
            return self.image.functions[idx].clone();
        }
        let off = guest_addr.saturating_sub(self.image.code_base);
        // Find enclosing or next function boundary so mid-function entries (e.g. _savegpr ladders) work cleanly.
        let pos = self
            .image
            .functions
            .partition_point(|f| f.code_offset <= off);
        if pos > 0 {
            let prev = &self.image.functions[pos - 1];
            if off < prev.code_end {
                return FunctionInfo {
                    name: format!("sub_{off:06x}"),
                    code_offset: off,
                    code_end: prev.code_end,
                    full_end: prev.full_end,
                    origin: prev.origin,
                };
            }
        }
        let next_end = self
            .image
            .functions
            .get(pos)
            .map(|f| f.code_offset)
            .unwrap_or(self.image.code.len() as u32);
        let clamped_end = next_end.min(self.image.code.len() as u32);
        FunctionInfo {
            name: format!("sub_{off:06x}"),
            code_offset: off,
            code_end: clamped_end,
            full_end: clamped_end,
            origin: FunctionOrigin::DirectCallTarget,
        }
    }

    fn declare_helpers_in_func(&mut self) -> HelperRefs {
        let f = &mut self.ctx.func;
        let m = &mut self.module;
        let h = &self.helpers;
        HelperRefs {
            read_u8: m.declare_func_in_func(h.read_u8, f),
            read_u16: m.declare_func_in_func(h.read_u16, f),
            read_i16: m.declare_func_in_func(h.read_i16, f),
            read_u32: m.declare_func_in_func(h.read_u32, f),
            read_f32: m.declare_func_in_func(h.read_f32, f),
            read_f64: m.declare_func_in_func(h.read_f64, f),
            write_u8: m.declare_func_in_func(h.write_u8, f),
            write_u16: m.declare_func_in_func(h.write_u16, f),
            write_u32: m.declare_func_in_func(h.write_u32, f),
            write_f32: m.declare_func_in_func(h.write_f32, f),
            write_f64: m.declare_func_in_func(h.write_f64, f),
            call_guest: m.declare_func_in_func(h.call_guest, f),
            unimplemented: m.declare_func_in_func(h.unimplemented, f),
            eval_branch: m.declare_func_in_func(h.eval_branch, f),
            update_cr0: m.declare_func_in_func(h.update_cr0, f),
            cmp_signed: m.declare_func_in_func(h.cmp_signed, f),
            cmp_unsigned: m.declare_func_in_func(h.cmp_unsigned, f),
            cmp_float: m.declare_func_in_func(h.cmp_float, f),
            mtcrf: m.declare_func_in_func(h.mtcrf, f),
            fctiw: m.declare_func_in_func(h.fctiw, f),
            fctiwz: m.declare_func_in_func(h.fctiwz, f),
            fmadd: m.declare_func_in_func(h.fmadd, f),
            fmadds: m.declare_func_in_func(h.fmadds, f),
        }
    }
}

impl JitCompiler for PpcJitCompiler {
    fn compile(&mut self, guest_addr: u32) -> Result<JitFn, RuntimeError> {
        let func_info = self.resolve_function(guest_addr);
        let jit_name = format!("ppc_jit_{guest_addr:08x}");

        let mut sig: Signature = self.module.make_signature();
        sig.params.push(AbiParam::new(self.ptr_ty)); // cpu: *mut CpuState
        sig.params.push(AbiParam::new(self.ptr_ty)); // rt: *mut Runtime
        sig.returns.push(AbiParam::new(types::I32)); // status: u32

        let func_id = self
            .module
            .declare_function(&jit_name, Linkage::Local, &sig)
            .map_err(|e| RuntimeError::Custom(format!("declare {jit_name}: {e}")))?;

        self.ctx.func.signature = sig;
        let helpers = self.declare_helpers_in_func();

        {
            let mut builder = FunctionBuilder::new(&mut self.ctx.func, &mut self.fb_ctx);
            let entry = builder.create_block();
            builder.append_block_params_for_function_params(entry);
            builder.switch_to_block(entry);
            let cpu_ptr = builder.block_params(entry)[0];
            let rt_ptr = builder.block_params(entry)[1];

            let mut em = FnEmitter {
                b: &mut builder,
                cpu_ptr,
                rt_ptr,
                h: &helpers,
                err_ret_block: None,
            };

            // Fast path for resolved cross-TOC import glue stubs!
            let mut handled_glue = false;
            if func_info.origin == FunctionOrigin::ImportGlue {
                if let Some(glue) = self.image.import_glues.get(&func_info.code_offset) {
                    if let Some(imp_idx) = glue.import_index {
                        let thunk = IMPORT_THUNK_BASE + (imp_idx as u32) * 4;
                        let r1 = em.load_gpr(1);
                        let r2 = em.load_gpr(2);
                        let slot = em.b.ins().iadd_imm(r1, 20);
                        em.b.ins().call(em.h.write_u32, &[em.rt_ptr, slot, r2]);
                        let target = em.b.ins().iconst(types::I32, thunk as i64);
                        em.emit_tail_call(target);
                        handled_glue = true;
                    }
                }
            }

            if !handled_glue {
                let start_off = func_info.code_offset as usize;
                let end_off = (func_info.code_end as usize).min(self.image.code.len());
                if start_off >= end_off {
                    let ok = em.b.ins().iconst(types::I32, JIT_OK as i64);
                    em.b.ins().return_(&[ok]);
                } else {
                    let fn_start_va = self.image.code_base + func_info.code_offset;
                    let fn_end_va = self.image.code_base + (end_off as u32);

                    // Pass 1: discover internal basic-block leaders (including switch jump tables).
                    let mut leaders: BTreeSet<u32> = BTreeSet::new();
                    leaders.insert(fn_start_va);
                    let jt_start = self
                        .image
                        .jump_table_targets
                        .partition_point(|&off| off < func_info.code_offset);
                    for &jt_off in &self.image.jump_table_targets[jt_start..] {
                        if jt_off >= end_off as u32 {
                            break;
                        }
                        leaders.insert(self.image.code_base + jt_off);
                    }

                    let mut off = start_off;
                    while off + 4 <= end_off {
                        let va = self.image.code_base + off as u32;
                        let next_va = va + 4;
                        let w = u32::from_be_bytes(
                            self.image.code[off..off + 4].try_into().unwrap(),
                        );
                        match decode(w) {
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
                                let target = if aa {
                                    bd as i32 as u32
                                } else {
                                    va.wrapping_add(bd as i32 as u32)
                                };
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
                    let mut block_map: BTreeMap<u32, Block> = BTreeMap::new();
                    for &va in &leader_vec {
                        block_map.insert(va, em.b.create_block());
                    }

                    // Jump from entry block to the first guest instruction block.
                    let first_blk = block_map[&fn_start_va];
                    em.b.ins().jump(first_blk, &[]);

                    for (bi, &blk_start) in leader_vec.iter().enumerate() {
                        let blk_end = leader_vec.get(bi + 1).copied().unwrap_or(fn_end_va);
                        let cur_blk = block_map[&blk_start];
                        em.b.switch_to_block(cur_blk);

                        let mut terminated = false;
                        let mut cur_va = blk_start;
                        while cur_va < blk_end {
                            let c_off = (cur_va - self.image.code_base) as usize;
                            let w = u32::from_be_bytes(
                                self.image.code[c_off..c_off + 4].try_into().unwrap(),
                            );
                            let insn = decode(w);
                            terminated = em.emit_insn(
                                cur_va,
                                w,
                                insn,
                                fn_start_va,
                                fn_end_va,
                                &block_map,
                            );
                            cur_va += 4;
                            if terminated {
                                break;
                            }
                        }

                        if !terminated {
                            if blk_end < fn_end_va {
                                let next_blk = block_map[&blk_end];
                                em.b.ins().jump(next_blk, &[]);
                            } else if func_info.origin != FunctionOrigin::TracebackTable
                                && (fn_end_va - self.image.code_base) < self.image.code.len() as u32
                            {
                                let target = em.b.ins().iconst(types::I32, fn_end_va as i64);
                                em.emit_tail_call(target);
                            } else {
                                let ok = em.b.ins().iconst(types::I32, JIT_OK as i64);
                                em.b.ins().return_(&[ok]);
                            }
                        }
                    }
                }
            }

            if let Some(err_blk) = em.err_ret_block {
                em.b.switch_to_block(err_blk);
                let err_val = em.b.ins().iconst(types::I32, JIT_ERR as i64);
                em.b.ins().return_(&[err_val]);
            }

            builder.seal_all_blocks();
            builder.finalize();
        }

        self.module
            .define_function(func_id, &mut self.ctx)
            .map_err(|e| RuntimeError::Custom(format!("JIT compile 0x{guest_addr:08x}: {e:?}")))?;
        self.module.clear_context(&mut self.ctx);
        self.module
            .finalize_definitions()
            .map_err(|e| RuntimeError::Custom(format!("JIT finalize 0x{guest_addr:08x}: {e:?}")))?;

        let code_ptr = self.module.get_finalized_function(func_id);
        self.compiled_count += 1;
        let jit_fn: JitFn = unsafe { std::mem::transmute(code_ptr) };
        Ok(jit_fn)
    }
}

struct FnEmitter<'a, 'b> {
    b: &'a mut FunctionBuilder<'b>,
    cpu_ptr: Value,
    rt_ptr: Value,
    h: &'a HelperRefs,
    err_ret_block: Option<Block>,
}

impl<'a, 'b> FnEmitter<'a, 'b> {
    #[inline]
    fn err_block(&mut self) -> Block {
        if let Some(blk) = self.err_ret_block {
            blk
        } else {
            let blk = self.b.create_block();
            self.err_ret_block = Some(blk);
            blk
        }
    }

    #[inline]
    fn load_gpr(&mut self, reg: u8) -> Value {
        let off = CPU_OFF_R + (reg as i32) * 4;
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, off)
    }

    #[inline]
    fn store_gpr(&mut self, reg: u8, val: Value) {
        let off = CPU_OFF_R + (reg as i32) * 4;
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, off);
    }

    #[inline]
    fn load_fpr(&mut self, reg: u8) -> Value {
        let off = CPU_OFF_F + (reg as i32) * 8;
        self.b
            .ins()
            .load(types::F64, MemFlags::trusted(), self.cpu_ptr, off)
    }

    #[inline]
    fn store_fpr(&mut self, reg: u8, val: Value) {
        let off = CPU_OFF_F + (reg as i32) * 8;
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, off);
    }

    #[inline]
    fn load_cr(&mut self) -> Value {
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, CPU_OFF_CR)
    }

    #[inline]
    fn store_cr(&mut self, val: Value) {
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, CPU_OFF_CR);
    }

    #[inline]
    fn load_lr(&mut self) -> Value {
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, CPU_OFF_LR)
    }

    #[inline]
    fn store_lr(&mut self, val: Value) {
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, CPU_OFF_LR);
    }

    #[inline]
    fn load_ctr(&mut self) -> Value {
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, CPU_OFF_CTR)
    }

    #[inline]
    fn store_ctr(&mut self, val: Value) {
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, CPU_OFF_CTR);
    }

    #[inline]
    fn load_xer(&mut self) -> Value {
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, CPU_OFF_XER)
    }

    #[inline]
    fn store_xer(&mut self, val: Value) {
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, CPU_OFF_XER);
    }

    #[inline]
    fn load_fpscr(&mut self) -> Value {
        self.b
            .ins()
            .load(types::I32, MemFlags::trusted(), self.cpu_ptr, CPU_OFF_FPSCR)
    }

    #[inline]
    fn store_fpscr(&mut self, val: Value) {
        self.b
            .ins()
            .store(MemFlags::trusted(), val, self.cpu_ptr, CPU_OFF_FPSCR);
    }

    #[inline]
    fn xer_ca_u64(&mut self) -> Value {
        let xer = self.load_xer();
        let bit = self.b.ins().ushr_imm(xer, 29);
        let ca32 = self.b.ins().band_imm(bit, 1);
        self.b.ins().uextend(types::I64, ca32)
    }

    #[inline]
    fn set_xer_ca(&mut self, carry_i8: Value) {
        let xer = self.load_xer();
        let cleared = self.b.ins().band_imm(xer, (!XER_CA) as i64);
        let set = self.b.ins().bor_imm(cleared, XER_CA as i64);
        let new_xer = self.b.ins().select(carry_i8, set, cleared);
        self.store_xer(new_xer);
    }

    #[inline]
    fn set_xer_ca_const(&mut self, val: bool) {
        let xer = self.load_xer();
        let new_xer = if val {
            self.b.ins().bor_imm(xer, XER_CA as i64)
        } else {
            self.b.ins().band_imm(xer, (!XER_CA) as i64)
        };
        self.store_xer(new_xer);
    }

    #[inline]
    fn cr_bit(&mut self, bi: u8) -> Value {
        let cr = self.load_cr();
        let shift = 31 - ((bi as i64) & 31);
        let shifted = self.b.ins().ushr_imm(cr, shift);
        self.b.ins().band_imm(shifted, 1)
    }

    #[inline]
    fn set_cr_bit(&mut self, bt: u8, bit_i32: Value) {
        let cr = self.load_cr();
        let shift = 31 - ((bt as u32) & 31);
        let mask = 1u32 << shift;
        let cleared = self.b.ins().band_imm(cr, (!mask) as i64);
        let b1 = self.b.ins().band_imm(bit_i32, 1);
        let placed = self.b.ins().ishl_imm(b1, shift as i64);
        let new_cr = self.b.ins().bor(cleared, placed);
        self.store_cr(new_cr);
    }

    #[inline]
    fn update_cr0(&mut self, val: Value) {
        self.b.ins().call(self.h.update_cr0, &[self.cpu_ptr, val]);
    }

    #[inline]
    fn eval_branch(&mut self, bo: u8, bi: u8) -> Value {
        let bo_v = self.b.ins().iconst(types::I32, bo as i64);
        let bi_v = self.b.ins().iconst(types::I32, bi as i64);
        let call = self
            .b
            .ins()
            .call(self.h.eval_branch, &[self.cpu_ptr, bo_v, bi_v]);
        self.b.inst_results(call)[0]
    }

    #[inline]
    fn ea_imm(&mut self, ra: u8, d: i16) -> Value {
        let disp = d as i32 as u32 as i64;
        if ra == 0 {
            self.b.ins().iconst(types::I32, disp)
        } else if d == 0 {
            self.load_gpr(ra)
        } else {
            let base = self.load_gpr(ra);
            self.b.ins().iadd_imm(base, disp)
        }
    }

    #[inline]
    fn ea_idx(&mut self, ra: u8, rb: u8) -> Value {
        if ra == 0 {
            self.load_gpr(rb)
        } else {
            let a = self.load_gpr(ra);
            let b = self.load_gpr(rb);
            self.b.ins().iadd(a, b)
        }
    }

    fn emit_call_and_check(&mut self, target: Value) {
        let call = self.b.ins().call(self.h.call_guest, &[self.rt_ptr, target]);
        let status = self.b.inst_results(call)[0];
        let err_blk = self.err_block();
        let cont = self.b.create_block();
        self.b.ins().brif(status, err_blk, &[], cont, &[]);
        self.b.switch_to_block(cont);
    }

    fn emit_tail_call(&mut self, target: Value) {
        let call = self.b.ins().call(self.h.call_guest, &[self.rt_ptr, target]);
        let status = self.b.inst_results(call)[0];
        self.b.ins().return_(&[status]);
    }

    fn emit_insn(
        &mut self,
        va: u32,
        raw: u32,
        insn: Insn,
        fn_start: u32,
        fn_end: u32,
        block_map: &BTreeMap<u32, Block>,
    ) -> bool {
        let next_va = va + 4;
        match insn {
            // --- Branches ---
            Insn::B { li, aa, lk } => {
                let target = if aa { li as u32 } else { va.wrapping_add(li as u32) };
                if lk {
                    let lr_v = self.b.ins().iconst(types::I32, next_va as i64);
                    self.store_lr(lr_v);
                    let t_v = self.b.ins().iconst(types::I32, target as i64);
                    self.emit_call_and_check(t_v);
                    false
                } else if target >= fn_start && target < fn_end {
                    if let Some(&blk) = block_map.get(&target) {
                        self.b.ins().jump(blk, &[]);
                        true
                    } else {
                        let t_v = self.b.ins().iconst(types::I32, target as i64);
                        self.emit_tail_call(t_v);
                        true
                    }
                } else {
                    let t_v = self.b.ins().iconst(types::I32, target as i64);
                    self.emit_tail_call(t_v);
                    true
                }
            }
            Insn::Bc { bo, bi, bd, aa, lk } => {
                let target = if aa {
                    bd as i32 as u32
                } else {
                    va.wrapping_add(bd as i32 as u32)
                };
                let cond = self.eval_branch(bo, bi);
                let taken_blk = self.b.create_block();
                let fall_blk = self.b.create_block();
                self.b.ins().brif(cond, taken_blk, &[], fall_blk, &[]);

                self.b.switch_to_block(taken_blk);
                if lk {
                    let lr_v = self.b.ins().iconst(types::I32, next_va as i64);
                    self.store_lr(lr_v);
                    let t_v = self.b.ins().iconst(types::I32, target as i64);
                    self.emit_call_and_check(t_v);
                    self.b.ins().jump(fall_blk, &[]);
                } else if target >= fn_start && target < fn_end {
                    if let Some(&blk) = block_map.get(&target) {
                        self.b.ins().jump(blk, &[]);
                    } else {
                        let t_v = self.b.ins().iconst(types::I32, target as i64);
                        self.emit_tail_call(t_v);
                    }
                } else {
                    let t_v = self.b.ins().iconst(types::I32, target as i64);
                    self.emit_tail_call(t_v);
                }

                self.b.switch_to_block(fall_blk);
                false
            }
            Insn::Bclr { bo, bi, lk } => {
                if !lk && (bo & 0x14) == 0x14 {
                    let ok = self.b.ins().iconst(types::I32, JIT_OK as i64);
                    self.b.ins().return_(&[ok]);
                    true
                } else if !lk {
                    let cond = self.eval_branch(bo, bi);
                    let ret_blk = self.b.create_block();
                    let fall_blk = self.b.create_block();
                    self.b.ins().brif(cond, ret_blk, &[], fall_blk, &[]);
                    self.b.switch_to_block(ret_blk);
                    let ok = self.b.ins().iconst(types::I32, JIT_OK as i64);
                    self.b.ins().return_(&[ok]);
                    self.b.switch_to_block(fall_blk);
                    false
                } else {
                    let cond = self.eval_branch(bo, bi);
                    let taken_blk = self.b.create_block();
                    let fall_blk = self.b.create_block();
                    self.b.ins().brif(cond, taken_blk, &[], fall_blk, &[]);
                    self.b.switch_to_block(taken_blk);
                    let t = self.load_lr();
                    let lr_v = self.b.ins().iconst(types::I32, next_va as i64);
                    self.store_lr(lr_v);
                    self.emit_call_and_check(t);
                    self.b.ins().jump(fall_blk, &[]);
                    self.b.switch_to_block(fall_blk);
                    false
                }
            }
            Insn::Bcctr { bo, bi, lk } => {
                let uncond = (bo & 0x10) != 0;
                if lk {
                    if uncond {
                        let lr_v = self.b.ins().iconst(types::I32, next_va as i64);
                        self.store_lr(lr_v);
                        let t = self.load_ctr();
                        self.emit_call_and_check(t);
                    } else {
                        let cond = self.eval_branch(bo, bi);
                        let taken_blk = self.b.create_block();
                        let fall_blk = self.b.create_block();
                        self.b.ins().brif(cond, taken_blk, &[], fall_blk, &[]);
                        self.b.switch_to_block(taken_blk);
                        let lr_v = self.b.ins().iconst(types::I32, next_va as i64);
                        self.store_lr(lr_v);
                        let t = self.load_ctr();
                        self.emit_call_and_check(t);
                        self.b.ins().jump(fall_blk, &[]);
                        self.b.switch_to_block(fall_blk);
                    }
                    false
                } else if uncond {
                    let t = self.load_ctr();
                    if block_map.len() > 1 {
                        let mut sw = Switch::new();
                        for (&target_va, &blk) in block_map {
                            sw.set_entry(target_va as u128, blk);
                        }
                        let default_blk = self.b.create_block();
                        sw.emit(self.b, t, default_blk);
                        self.b.switch_to_block(default_blk);
                        self.emit_tail_call(t);
                    } else {
                        self.emit_tail_call(t);
                    }
                    true
                } else {
                    let cond = self.eval_branch(bo, bi);
                    let taken_blk = self.b.create_block();
                    let fall_blk = self.b.create_block();
                    self.b.ins().brif(cond, taken_blk, &[], fall_blk, &[]);
                    self.b.switch_to_block(taken_blk);
                    let t = self.load_ctr();
                    self.emit_tail_call(t);
                    self.b.switch_to_block(fall_blk);
                    false
                }
            }

            // --- CR logical ops ---
            Insn::CrAnd { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let v = self.b.ins().band(a, b);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrAndc { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let nb = self.b.ins().bxor_imm(b, 1);
                let v = self.b.ins().band(a, nb);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrEqv { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let x = self.b.ins().bxor(a, b);
                let v = self.b.ins().bxor_imm(x, 1);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrNand { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let x = self.b.ins().band(a, b);
                let v = self.b.ins().bxor_imm(x, 1);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrNor { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let x = self.b.ins().bor(a, b);
                let v = self.b.ins().bxor_imm(x, 1);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrOr { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let v = self.b.ins().bor(a, b);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrOrc { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let nb = self.b.ins().bxor_imm(b, 1);
                let v = self.b.ins().bor(a, nb);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::CrXor { bt, ba, bb } => {
                let a = self.cr_bit(ba);
                let b = self.cr_bit(bb);
                let v = self.b.ins().bxor(a, b);
                self.set_cr_bit(bt, v);
                false
            }
            Insn::Mcrf { bf, bfa } => {
                let cr = self.load_cr();
                let src_sh = (7 - ((bfa as u32) & 7)) * 4;
                let dst_sh = (7 - ((bf as u32) & 7)) * 4;
                let shifted = self.b.ins().ushr_imm(cr, src_sh as i64);
                let nib = self.b.ins().band_imm(shifted, 0xF);
                let cleared = self.b.ins().band_imm(cr, (!(0xFu32 << dst_sh)) as i64);
                let placed = self.b.ins().ishl_imm(nib, dst_sh as i64);
                let new_cr = self.b.ins().bor(cleared, placed);
                self.store_cr(new_cr);
                false
            }
            Insn::Mfcr { rd } => {
                let cr = self.load_cr();
                self.store_gpr(rd, cr);
                false
            }
            Insn::Mtcrf { crm, rs } => {
                let crm_v = self.b.ins().iconst(types::I32, crm as i64);
                let val = self.load_gpr(rs);
                self.b
                    .ins()
                    .call(self.h.mtcrf, &[self.cpu_ptr, crm_v, val]);
                false
            }
            Insn::Mfspr { rd, spr } => {
                let v = match spr {
                    1 => self.load_xer(),
                    8 => self.load_lr(),
                    9 => self.load_ctr(),
                    _ => self.b.ins().iconst(types::I32, 0),
                };
                self.store_gpr(rd, v);
                false
            }
            Insn::Mtspr { spr, rs } => {
                let v = self.load_gpr(rs);
                match spr {
                    1 => self.store_xer(v),
                    8 => self.store_lr(v),
                    9 => self.store_ctr(v),
                    _ => {}
                }
                false
            }

            // --- Integer Immediate ALU ---
            Insn::Addi { rd, ra, simm } => {
                let imm = simm as i32 as u32 as i64;
                let res = if ra == 0 {
                    self.b.ins().iconst(types::I32, imm)
                } else {
                    let a = self.load_gpr(ra);
                    self.b.ins().iadd_imm(a, imm)
                };
                self.store_gpr(rd, res);
                false
            }
            Insn::Addis { rd, ra, simm } => {
                let imm = ((simm as u16 as u32) << 16) as i64;
                let res = if ra == 0 {
                    self.b.ins().iconst(types::I32, imm)
                } else {
                    let a = self.load_gpr(ra);
                    self.b.ins().iadd_imm(a, imm)
                };
                self.store_gpr(rd, res);
                false
            }
            Insn::Addic { rd, ra, simm, rc } => {
                let a = self.load_gpr(ra);
                let a64 = self.b.ins().uextend(types::I64, a);
                let imm64 = self.b.ins().iconst(types::I64, (simm as i32 as u32) as i64);
                let sum = self.b.ins().iadd(a64, imm64);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subfic { rd, ra, simm } => {
                let a = self.load_gpr(ra);
                let na = self.b.ins().bnot(a);
                let na64 = self.b.ins().uextend(types::I64, na);
                let imm64 = self
                    .b
                    .ins()
                    .iconst(types::I64, ((simm as i32 as u32) as u64 + 1) as i64);
                let sum = self.b.ins().iadd(na64, imm64);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                false
            }
            Insn::Mulli { rd, ra, simm } => {
                let a = self.load_gpr(ra);
                let res = self.b.ins().imul_imm(a, simm as i64);
                self.store_gpr(rd, res);
                false
            }
            Insn::AndiDot { ra, rs, uimm } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().band_imm(s, uimm as i64);
                self.store_gpr(ra, res);
                self.update_cr0(res);
                false
            }
            Insn::AndisDot { ra, rs, uimm } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().band_imm(s, ((uimm as u32) << 16) as i64);
                self.store_gpr(ra, res);
                self.update_cr0(res);
                false
            }
            Insn::Ori { ra, rs, uimm } => {
                if !(ra == 0 && rs == 0 && uimm == 0) {
                    let s = self.load_gpr(rs);
                    let res = self.b.ins().bor_imm(s, uimm as i64);
                    self.store_gpr(ra, res);
                }
                false
            }
            Insn::Oris { ra, rs, uimm } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().bor_imm(s, ((uimm as u32) << 16) as i64);
                self.store_gpr(ra, res);
                false
            }
            Insn::Xori { ra, rs, uimm } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().bxor_imm(s, uimm as i64);
                self.store_gpr(ra, res);
                false
            }
            Insn::Xoris { ra, rs, uimm } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().bxor_imm(s, ((uimm as u32) << 16) as i64);
                self.store_gpr(ra, res);
                false
            }

            // --- Integer Compares ---
            Insn::Cmpi { crf, ra, simm } => {
                let crf_v = self.b.ins().iconst(types::I32, crf as i64);
                let a = self.load_gpr(ra);
                let b = self.b.ins().iconst(types::I32, simm as i32 as i64);
                self.b
                    .ins()
                    .call(self.h.cmp_signed, &[self.cpu_ptr, crf_v, a, b]);
                false
            }
            Insn::Cmpli { crf, ra, uimm } => {
                let crf_v = self.b.ins().iconst(types::I32, crf as i64);
                let a = self.load_gpr(ra);
                let b = self.b.ins().iconst(types::I32, uimm as i64);
                self.b
                    .ins()
                    .call(self.h.cmp_unsigned, &[self.cpu_ptr, crf_v, a, b]);
                false
            }
            Insn::Cmp { crf, ra, rb } => {
                let crf_v = self.b.ins().iconst(types::I32, crf as i64);
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                self.b
                    .ins()
                    .call(self.h.cmp_signed, &[self.cpu_ptr, crf_v, a, b]);
                false
            }
            Insn::Cmpl { crf, ra, rb } => {
                let crf_v = self.b.ins().iconst(types::I32, crf as i64);
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                self.b
                    .ins()
                    .call(self.h.cmp_unsigned, &[self.cpu_ptr, crf_v, a, b]);
                false
            }

            // --- Integer Register ALU ---
            Insn::Add { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let res = self.b.ins().iadd(a, b);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Addc { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let a64 = self.b.ins().uextend(types::I64, a);
                let b64 = self.b.ins().uextend(types::I64, b);
                let sum = self.b.ins().iadd(a64, b64);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Adde { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let a64 = self.b.ins().uextend(types::I64, a);
                let b64 = self.b.ins().uextend(types::I64, b);
                let ca_in = self.xer_ca_u64();
                let s1 = self.b.ins().iadd(a64, b64);
                let sum = self.b.ins().iadd(s1, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Addme { rd, ra, rc } => {
                let a = self.load_gpr(ra);
                let a64 = self.b.ins().uextend(types::I64, a);
                let ca_in = self.xer_ca_u64();
                let ff = self.b.ins().iconst(types::I64, 0xFFFF_FFFFu64 as i64);
                let s1 = self.b.ins().iadd(a64, ff);
                let sum = self.b.ins().iadd(s1, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Addze { rd, ra, rc } => {
                let a = self.load_gpr(ra);
                let a64 = self.b.ins().uextend(types::I64, a);
                let ca_in = self.xer_ca_u64();
                let sum = self.b.ins().iadd(a64, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subf { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let res = self.b.ins().isub(b, a);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subfc { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let na = self.b.ins().bnot(a);
                let na64 = self.b.ins().uextend(types::I64, na);
                let b = self.load_gpr(rb);
                let b64 = self.b.ins().uextend(types::I64, b);
                let s1 = self.b.ins().iadd(na64, b64);
                let sum = self.b.ins().iadd_imm(s1, 1);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subfe { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let na = self.b.ins().bnot(a);
                let na64 = self.b.ins().uextend(types::I64, na);
                let b = self.load_gpr(rb);
                let b64 = self.b.ins().uextend(types::I64, b);
                let ca_in = self.xer_ca_u64();
                let s1 = self.b.ins().iadd(na64, b64);
                let sum = self.b.ins().iadd(s1, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subfme { rd, ra, rc } => {
                let a = self.load_gpr(ra);
                let na = self.b.ins().bnot(a);
                let na64 = self.b.ins().uextend(types::I64, na);
                let ca_in = self.xer_ca_u64();
                let ff = self.b.ins().iconst(types::I64, 0xFFFF_FFFFu64 as i64);
                let s1 = self.b.ins().iadd(na64, ff);
                let sum = self.b.ins().iadd(s1, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Subfze { rd, ra, rc } => {
                let a = self.load_gpr(ra);
                let na = self.b.ins().bnot(a);
                let na64 = self.b.ins().uextend(types::I64, na);
                let ca_in = self.xer_ca_u64();
                let sum = self.b.ins().iadd(na64, ca_in);
                let res = self.b.ins().ireduce(types::I32, sum);
                let hi = self.b.ins().ushr_imm(sum, 32);
                let ca = self.b.ins().icmp_imm(IntCC::NotEqual, hi, 0);
                self.store_gpr(rd, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Neg { rd, ra, rc } => {
                let a = self.load_gpr(ra);
                let res = self.b.ins().ineg(a);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Mullw { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let res = self.b.ins().imul(a, b);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Mulhw { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let a64 = self.b.ins().sextend(types::I64, a);
                let b64 = self.b.ins().sextend(types::I64, b);
                let p = self.b.ins().imul(a64, b64);
                let hi = self.b.ins().ushr_imm(p, 32);
                let res = self.b.ins().ireduce(types::I32, hi);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Mulhwu { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let a64 = self.b.ins().uextend(types::I64, a);
                let b64 = self.b.ins().uextend(types::I64, b);
                let p = self.b.ins().imul(a64, b64);
                let hi = self.b.ins().ushr_imm(p, 32);
                let res = self.b.ins().ireduce(types::I32, hi);
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Divw { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let b_zero = self.b.ins().icmp_imm(IntCC::Equal, b, 0);
                let a_min = self.b.ins().icmp_imm(IntCC::Equal, a, i32::MIN as i64);
                let b_neg1 = self.b.ins().icmp_imm(IntCC::Equal, b, -1);
                let ovf = self.b.ins().band(a_min, b_neg1);
                let bad = self.b.ins().bor(b_zero, ovf);

                let bad_blk = self.b.create_block();
                let ok_blk = self.b.create_block();
                let merge_blk = self.b.create_block();
                self.b.append_block_param(merge_blk, types::I32);

                self.b.ins().brif(bad, bad_blk, &[], ok_blk, &[]);
                self.b.switch_to_block(bad_blk);
                let z = self.b.ins().iconst(types::I32, 0);
                self.b.ins().jump(merge_blk, &[z]);
                self.b.switch_to_block(ok_blk);
                let q = self.b.ins().sdiv(a, b);
                self.b.ins().jump(merge_blk, &[q]);
                self.b.switch_to_block(merge_blk);
                let res = self.b.block_params(merge_blk)[0];
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Divwu { rd, ra, rb, rc } => {
                let a = self.load_gpr(ra);
                let b = self.load_gpr(rb);
                let b_zero = self.b.ins().icmp_imm(IntCC::Equal, b, 0);

                let bad_blk = self.b.create_block();
                let ok_blk = self.b.create_block();
                let merge_blk = self.b.create_block();
                self.b.append_block_param(merge_blk, types::I32);

                self.b.ins().brif(b_zero, bad_blk, &[], ok_blk, &[]);
                self.b.switch_to_block(bad_blk);
                let z = self.b.ins().iconst(types::I32, 0);
                self.b.ins().jump(merge_blk, &[z]);
                self.b.switch_to_block(ok_blk);
                let q = self.b.ins().udiv(a, b);
                self.b.ins().jump(merge_blk, &[q]);
                self.b.switch_to_block(merge_blk);
                let res = self.b.block_params(merge_blk)[0];
                self.store_gpr(rd, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }

            // --- Bitwise / Shifts / Rotates ---
            Insn::And { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let res = self.b.ins().band(s, b);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Andc { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let res = self.b.ins().band_not(s, b);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Or { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let res = self.b.ins().bor(s, b);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Orc { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let res = self.b.ins().bor_not(s, b);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Xor { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let res = self.b.ins().bxor(s, b);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Nand { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let a = self.b.ins().band(s, b);
                let res = self.b.ins().bnot(a);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Nor { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let o = self.b.ins().bor(s, b);
                let res = self.b.ins().bnot(o);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Eqv { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let x = self.b.ins().bxor(s, b);
                let res = self.b.ins().bnot(x);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Extsb { ra, rs, rc } => {
                let s = self.load_gpr(rs);
                let b8 = self.b.ins().ireduce(types::I8, s);
                let res = self.b.ins().sextend(types::I32, b8);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Extsh { ra, rs, rc } => {
                let s = self.load_gpr(rs);
                let b16 = self.b.ins().ireduce(types::I16, s);
                let res = self.b.ins().sextend(types::I32, b16);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Cntlzw { ra, rs, rc } => {
                let s = self.load_gpr(rs);
                let res = self.b.ins().clz(s);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Slw { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let sh = self.b.ins().band_imm(b, 0x3F);
                let lt32 = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                let shifted = self.b.ins().ishl(s, sh);
                let zero = self.b.ins().iconst(types::I32, 0);
                let res = self.b.ins().select(lt32, shifted, zero);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Srw { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let sh = self.b.ins().band_imm(b, 0x3F);
                let lt32 = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                let shifted = self.b.ins().ushr(s, sh);
                let zero = self.b.ins().iconst(types::I32, 0);
                let res = self.b.ins().select(lt32, shifted, zero);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Sraw { ra, rs, rb, rc } => {
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let sh = self.b.ins().band_imm(b, 0x3F);
                let is_zero = self.b.ins().icmp_imm(IntCC::Equal, sh, 0);
                let lt32 = self.b.ins().icmp_imm(IntCC::UnsignedLessThan, sh, 32);
                let s_neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, s, 0);

                let sh_small = self.b.ins().sshr(s, sh);
                let sh_31 = self.b.ins().sshr_imm(s, 31);
                let res_nz = self.b.ins().select(lt32, sh_small, sh_31);
                let res = self.b.ins().select(is_zero, s, res_nz);

                // Carry: if sh == 0 -> false; else if sh < 32 -> s < 0 && (s & ((1<<sh)-1)) != 0; else -> s < 0
                let one = self.b.ins().iconst(types::I32, 1);
                let pow2 = self.b.ins().ishl(one, sh);
                let mask = self.b.ins().iadd_imm(pow2, -1);
                let lost = self.b.ins().band(s, mask);
                let lost_nz = self.b.ins().icmp_imm(IntCC::NotEqual, lost, 0);
                let ca_small = self.b.ins().band(s_neg, lost_nz);
                let ca_nz = self.b.ins().select(lt32, ca_small, s_neg);
                let f0 = self.b.ins().iconst(types::I8, 0);
                let ca = self.b.ins().select(is_zero, f0, ca_nz);

                self.store_gpr(ra, res);
                self.set_xer_ca(ca);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Srawi { ra, rs, sh, rc } => {
                let s = self.load_gpr(rs);
                let res = if sh == 0 {
                    self.set_xer_ca_const(false);
                    s
                } else {
                    let mask = (1u32 << sh) - 1;
                    let r = self.b.ins().sshr_imm(s, sh as i64);
                    let s_neg = self.b.ins().icmp_imm(IntCC::SignedLessThan, s, 0);
                    let lost = self.b.ins().band_imm(s, mask as i64);
                    let lost_nz = self.b.ins().icmp_imm(IntCC::NotEqual, lost, 0);
                    let ca = self.b.ins().band(s_neg, lost_nz);
                    self.set_xer_ca(ca);
                    r
                };
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Rlwinm { ra, rs, sh, mb, me, rc } => {
                let mask = ppc_mask(mb as u32, me as u32);
                let s = self.load_gpr(rs);
                let rot = if sh == 0 {
                    s
                } else {
                    self.b.ins().rotl_imm(s, sh as i64)
                };
                let res = self.b.ins().band_imm(rot, mask as i64);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Rlwimi { ra, rs, sh, mb, me, rc } => {
                let mask = ppc_mask(mb as u32, me as u32);
                let s = self.load_gpr(rs);
                let a = self.load_gpr(ra);
                let rot = if sh == 0 {
                    s
                } else {
                    self.b.ins().rotl_imm(s, sh as i64)
                };
                let hi = self.b.ins().band_imm(rot, mask as i64);
                let lo = self.b.ins().band_imm(a, (!mask) as i64);
                let res = self.b.ins().bor(hi, lo);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }
            Insn::Rlwnm { ra, rs, rb, mb, me, rc } => {
                let mask = ppc_mask(mb as u32, me as u32);
                let s = self.load_gpr(rs);
                let b = self.load_gpr(rb);
                let sh = self.b.ins().band_imm(b, 31);
                let rot = self.b.ins().rotl(s, sh);
                let res = self.b.ins().band_imm(rot, mask as i64);
                self.store_gpr(ra, res);
                if rc {
                    self.update_cr0(res);
                }
                false
            }

            // --- Integer Loads & Stores ---
            Insn::Lbz { rd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_u8, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lhz { rd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_u16, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lha { rd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_i16, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lwz { rd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_u32, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stb { rs, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u8, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Sth { rs, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u16, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stw { rs, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u32, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lbzx { rd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_u8, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lhzx { rd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_u16, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lhax { rd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_i16, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lwzx { rd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_u32, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_gpr(rd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stbx { rs, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u8, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Sthx { rs, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u16, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stwx { rs, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let v = self.load_gpr(rs);
                self.b.ins().call(self.h.write_u32, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lmw { rd, ra, d } => {
                let mut ea = self.ea_imm(ra, d);
                for reg in rd..32 {
                    let call = self.b.ins().call(self.h.read_u32, &[self.rt_ptr, ea]);
                    let v = self.b.inst_results(call)[0];
                    self.store_gpr(reg, v);
                    if reg + 1 < 32 {
                        ea = self.b.ins().iadd_imm(ea, 4);
                    }
                }
                false
            }
            Insn::Stmw { rs, ra, d } => {
                let mut ea = self.ea_imm(ra, d);
                for reg in rs..32 {
                    let v = self.load_gpr(reg);
                    self.b.ins().call(self.h.write_u32, &[self.rt_ptr, ea, v]);
                    if reg + 1 < 32 {
                        ea = self.b.ins().iadd_imm(ea, 4);
                    }
                }
                false
            }

            // --- FP Loads & Stores ---
            Insn::Lfs { fd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_f32, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_fpr(fd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lfd { fd, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let call = self.b.ins().call(self.h.read_f64, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_fpr(fd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stfs { fs, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let v = self.load_fpr(fs);
                self.b.ins().call(self.h.write_f32, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stfd { fs, ra, d, update } => {
                let ea = self.ea_imm(ra, d);
                let v = self.load_fpr(fs);
                self.b.ins().call(self.h.write_f64, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lfsx { fd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_f32, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_fpr(fd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Lfdx { fd, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let call = self.b.ins().call(self.h.read_f64, &[self.rt_ptr, ea]);
                let v = self.b.inst_results(call)[0];
                self.store_fpr(fd, v);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stfsx { fs, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let v = self.load_fpr(fs);
                self.b.ins().call(self.h.write_f32, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }
            Insn::Stfdx { fs, ra, rb, update } => {
                let ea = self.ea_idx(ra, rb);
                let v = self.load_fpr(fs);
                self.b.ins().call(self.h.write_f64, &[self.rt_ptr, ea, v]);
                if update {
                    self.store_gpr(ra, ea);
                }
                false
            }

            // --- FP Arithmetic ---
            Insn::Fadd { fd, fa, fb, single } => {
                let a = self.load_fpr(fa);
                let b = self.load_fpr(fb);
                let mut res = self.b.ins().fadd(a, b);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fsub { fd, fa, fb, single } => {
                let a = self.load_fpr(fa);
                let b = self.load_fpr(fb);
                let mut res = self.b.ins().fsub(a, b);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fmul { fd, fa, fc, single } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let mut res = self.b.ins().fmul(a, c);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fdiv { fd, fa, fb, single } => {
                let a = self.load_fpr(fa);
                let b = self.load_fpr(fb);
                let mut res = self.b.ins().fdiv(a, b);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fmadd { fd, fa, fc, fb, single } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let b = self.load_fpr(fb);
                let fref = if single { self.h.fmadds } else { self.h.fmadd };
                let call = self.b.ins().call(fref, &[a, c, b]);
                let res = self.b.inst_results(call)[0];
                self.store_fpr(fd, res);
                false
            }
            Insn::Fmsub { fd, fa, fc, fb, single } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let b = self.load_fpr(fb);
                let nb = self.b.ins().fneg(b);
                let fref = if single { self.h.fmadds } else { self.h.fmadd };
                let call = self.b.ins().call(fref, &[a, c, nb]);
                let res = self.b.inst_results(call)[0];
                self.store_fpr(fd, res);
                false
            }
            Insn::Fnmadd { fd, fa, fc, fb, single } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let b = self.load_fpr(fb);
                let call = self.b.ins().call(self.h.fmadd, &[a, c, b]);
                let mut res = self.b.inst_results(call)[0];
                res = self.b.ins().fneg(res);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fnmsub { fd, fa, fc, fb, single } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let b = self.load_fpr(fb);
                let nb = self.b.ins().fneg(b);
                let call = self.b.ins().call(self.h.fmadd, &[a, c, nb]);
                let mut res = self.b.inst_results(call)[0];
                res = self.b.ins().fneg(res);
                if single {
                    let s = self.b.ins().fdemote(types::F32, res);
                    res = self.b.ins().fpromote(types::F64, s);
                }
                self.store_fpr(fd, res);
                false
            }
            Insn::Fsel { fd, fa, fc, fb } => {
                let a = self.load_fpr(fa);
                let c = self.load_fpr(fc);
                let b = self.load_fpr(fb);
                let zero = self.b.ins().f64const(0.0);
                let ge = self.b.ins().fcmp(FloatCC::GreaterThanOrEqual, a, zero);
                let res = self.b.ins().select(ge, c, b);
                self.store_fpr(fd, res);
                false
            }
            Insn::Fmr { fd, fb } => {
                let b = self.load_fpr(fb);
                self.store_fpr(fd, b);
                false
            }
            Insn::Fneg { fd, fb } => {
                let b = self.load_fpr(fb);
                let res = self.b.ins().fneg(b);
                self.store_fpr(fd, res);
                false
            }
            Insn::Fabs { fd, fb } => {
                let b = self.load_fpr(fb);
                let res = self.b.ins().fabs(b);
                self.store_fpr(fd, res);
                false
            }
            Insn::Fnabs { fd, fb } => {
                let b = self.load_fpr(fb);
                let ab = self.b.ins().fabs(b);
                let res = self.b.ins().fneg(ab);
                self.store_fpr(fd, res);
                false
            }
            Insn::Frsp { fd, fb } => {
                let b = self.load_fpr(fb);
                let s = self.b.ins().fdemote(types::F32, b);
                let res = self.b.ins().fpromote(types::F64, s);
                self.store_fpr(fd, res);
                false
            }
            Insn::Fctiw { fd, fb } => {
                let b = self.load_fpr(fb);
                let call = self.b.ins().call(self.h.fctiw, &[b]);
                let res = self.b.inst_results(call)[0];
                self.store_fpr(fd, res);
                false
            }
            Insn::Fctiwz { fd, fb } => {
                let b = self.load_fpr(fb);
                let call = self.b.ins().call(self.h.fctiwz, &[b]);
                let res = self.b.inst_results(call)[0];
                self.store_fpr(fd, res);
                false
            }
            Insn::Fcmpu { crf, fa, fb } | Insn::Fcmpo { crf, fa, fb } => {
                let crf_v = self.b.ins().iconst(types::I32, crf as i64);
                let a = self.load_fpr(fa);
                let b = self.load_fpr(fb);
                self.b
                    .ins()
                    .call(self.h.cmp_float, &[self.cpu_ptr, crf_v, a, b]);
                false
            }
            Insn::Mffs { fd } => {
                let fpscr = self.load_fpscr();
                let u64v = self.b.ins().uextend(types::I64, fpscr);
                let f = self.b.ins().bitcast(types::F64, MemFlags::new(), u64v);
                self.store_fpr(fd, f);
                false
            }
            Insn::Mtfsf { .. } => false,
            Insn::Mtfsb0 { crbd } => {
                let fpscr = self.load_fpscr();
                let mask = !(1u32 << (31 - (crbd & 31)));
                let new_v = self.b.ins().band_imm(fpscr, mask as i64);
                self.store_fpscr(new_v);
                false
            }
            Insn::Mtfsb1 { crbd } => {
                let fpscr = self.load_fpscr();
                let mask = 1u32 << (31 - (crbd & 31));
                let new_v = self.b.ins().bor_imm(fpscr, mask as i64);
                self.store_fpscr(new_v);
                false
            }
            Insn::Unknown(_) => {
                let pc_v = self.b.ins().iconst(types::I32, va as i64);
                let word_v = self.b.ins().iconst(types::I32, raw as i64);
                let call = self
                    .b
                    .ins()
                    .call(self.h.unimplemented, &[self.rt_ptr, pc_v, word_v]);
                let status = self.b.inst_results(call)[0];
                self.b.ins().return_(&[status]);
                true
            }
        }
    }
}
