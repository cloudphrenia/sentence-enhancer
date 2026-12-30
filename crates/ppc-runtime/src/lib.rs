pub mod cpu;
pub mod decode;
pub mod jit_abi;
pub mod memory;

use std::collections::HashMap;
use std::fmt;
use std::sync::Arc;

use pef::{ImportedSymbol, LoadedPefImage, IMPORT_THUNK_BASE};

pub use cpu::{
    ppc_mask, CpuState, CPU_OFF_CR, CPU_OFF_CTR, CPU_OFF_F, CPU_OFF_FPSCR, CPU_OFF_LR, CPU_OFF_PC,
    CPU_OFF_R, CPU_OFF_XER, XER_CA, XER_OV, XER_SO,
};
pub use memory::{GuestMemory, MemoryError, HEAP_BASE, INITIAL_SP, MASTER_PTR_BASE, STACK_BASE};

/// Signature of every statically recompiled PowerPC function.
pub type LiftedFn = fn(&mut Runtime) -> Result<(), RuntimeError>;

/// Signature of every Cranelift JIT-compiled PowerPC function.
/// Returns `0` (`JIT_OK`) on success or `1` (`JIT_ERR`) with error stored in `Runtime::last_error`.
pub type JitFn = unsafe extern "C" fn(*mut CpuState, *mut Runtime) -> u32;

/// On-demand native JIT compiler backend (implemented by `ppc-jit` using Cranelift).
pub trait JitCompiler {
    fn compile(&mut self, guest_addr: u32) -> Result<JitFn, RuntimeError>;
}

#[derive(Debug)]
pub enum RuntimeError {
    UnmappedTarget(u32),
    UnimplementedImport { library: String, symbol: String },
    UnimplementedInstruction { pc: u32, word: u32 },
    Memory(MemoryError),
    ExitToShell,
    Custom(String),
}

impl fmt::Display for RuntimeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            RuntimeError::UnmappedTarget(addr) => {
                write!(f, "call to unmapped guest code address 0x{addr:08x}")
            }
            RuntimeError::UnimplementedImport { library, symbol } => {
                write!(f, "unimplemented import: {library}::{symbol}")
            }
            RuntimeError::UnimplementedInstruction { pc, word } => {
                write!(f, "unimplemented PPC instruction 0x{word:08x} at 0x{pc:08x}")
            }
            RuntimeError::Memory(e) => write!(f, "{e}"),
            RuntimeError::ExitToShell => write!(f, "guest called ExitToShell"),
            RuntimeError::Custom(s) => write!(f, "{s}"),
        }
    }
}

impl std::error::Error for RuntimeError {}

impl From<MemoryError> for RuntimeError {
    fn from(e: MemoryError) -> Self {
        RuntimeError::Memory(e)
    }
}

/// Host shim interface implementing CarbonLib, BinkCarbonLibrary, and Miles Carbon Library calls.
pub trait ImportHandler {
    fn call_import(
        &mut self,
        import_index: usize,
        library: &str,
        symbol: &str,
        cpu: &mut CpuState,
        mem: &mut GuestMemory,
    ) -> Result<(), RuntimeError>;
}

/// Default logging/stub import handler (useful for early boot tracing).
#[derive(Default)]
pub struct StubImportHandler {
    pub log_calls: bool,
}

impl ImportHandler for StubImportHandler {
    fn call_import(
        &mut self,
        import_index: usize,
        library: &str,
        symbol: &str,
        cpu: &mut CpuState,
        _mem: &mut GuestMemory,
    ) -> Result<(), RuntimeError> {
        if self.log_calls {
            eprintln!(
                "[IMPORT #{import_index}] {library}::{symbol}(r3=0x{:x}, r4=0x{:x}, r5=0x{:x}, r6=0x{:x})",
                cpu.r[3], cpu.r[4], cpu.r[5], cpu.r[6]
            );
        }
        Err(RuntimeError::UnimplementedImport {
            library: library.to_string(),
            symbol: symbol.to_string(),
        })
    }
}

/// Complete execution runtime for a statically recompiled PEF executable.
pub struct Runtime {
    pub cpu: CpuState,
    pub mem: GuestMemory,
    pub imported_symbols: Vec<ImportedSymbol>,
    import_names: Vec<(Arc<str>, Arc<str>)>,
    code_base: u32,
    code_end: u32,
    dispatch_table: Vec<Option<LiftedFn>>,
    dispatch_fallback: HashMap<u32, LiftedFn>,
    jit_table: Vec<Option<JitFn>>,
    jit_compiler: Option<Box<dyn JitCompiler>>,
    last_error: Option<RuntimeError>,
    symbol_names: HashMap<u32, String>,
    pub call_stack: Vec<u32>,
    pub trace_calls: bool,
    handler: Box<dyn ImportHandler>,
}

impl Runtime {
    pub fn new(image: &LoadedPefImage, handler: Box<dyn ImportHandler>) -> Self {
        let mut cpu = CpuState::default();
        cpu.r[1] = INITIAL_SP;
        if let Some(toc) = image.main_toc_addr {
            cpu.r[2] = toc;
        }
        if let Some(entry) = image.main_code_addr {
            cpu.pc = entry;
        }
        let mut symbol_names = HashMap::with_capacity(image.functions.len());
        for f in &image.functions {
            symbol_names.insert(image.code_base + f.code_offset, f.name.clone());
        }
        let import_names = image
            .imported_symbols
            .iter()
            .map(|s| {
                (
                    Arc::<str>::from(s.library_name.as_str()),
                    Arc::<str>::from(s.name.as_str()),
                )
            })
            .collect();
        let table_slots = (image.code.len() + 3) / 4;
        Self {
            cpu,
            mem: GuestMemory::from_pef(image),
            imported_symbols: image.imported_symbols.clone(),
            import_names,
            code_base: image.code_base,
            code_end: image.code_base + image.code.len() as u32,
            dispatch_table: vec![None; table_slots],
            dispatch_fallback: HashMap::new(),
            jit_table: vec![None; table_slots],
            jit_compiler: None,
            last_error: None,
            symbol_names,
            call_stack: Vec::with_capacity(128),
            trace_calls: false,
            handler,
        }
    }

    pub fn set_jit_compiler(&mut self, compiler: Box<dyn JitCompiler>) {
        self.jit_compiler = Some(compiler);
    }

    pub fn set_last_error(&mut self, err: RuntimeError) {
        self.last_error = Some(err);
    }

    fn take_last_error(&mut self) -> RuntimeError {
        self.last_error
            .take()
            .unwrap_or_else(|| RuntimeError::Custom("unknown JIT runtime error".into()))
    }

    pub fn symbol_at(&self, addr: u32) -> &str {
        self.symbol_names
            .get(&addr)
            .map(String::as_str)
            .unwrap_or("<unknown>")
    }

    pub fn format_backtrace(&self) -> String {
        let mut s = String::new();
        for (i, &addr) in self.call_stack.iter().rev().take(32).enumerate() {
            s.push_str(&format!(
                "  #{i:02} 0x{addr:08x} {}\n",
                self.symbol_at(addr)
            ));
        }
        s
    }

    pub fn register_function(&mut self, guest_addr: u32, func: LiftedFn) {
        let rel = guest_addr.wrapping_sub(self.code_base);
        if (rel & 3) == 0 {
            let slot = (rel >> 2) as usize;
            if slot < self.dispatch_table.len() {
                self.dispatch_table[slot] = Some(func);
                return;
            }
        }
        self.dispatch_fallback.insert(guest_addr, func);
    }

    #[cold]
    #[inline(never)]
    fn log_call(&self, target: u32) {
        eprintln!(
            "{}[CALL] 0x{target:08x} {}",
            " ".repeat(self.call_stack.len().min(32)),
            self.symbol_at(target)
        );
    }

    #[cold]
    #[inline(never)]
    fn call_guest_slow(&mut self, target: u32) -> Result<(), RuntimeError> {
        if target >= IMPORT_THUNK_BASE {
            let rel = target - IMPORT_THUNK_BASE;
            if (rel & 3) == 0 {
                let idx = (rel >> 2) as usize;
                if let Some((lib, name)) = self.import_names.get(idx).cloned() {
                    return self
                        .handler
                        .call_import(idx, &lib, &name, &mut self.cpu, &mut self.mem);
                }
            }
        }

        if let Some(&func) = self.dispatch_fallback.get(&target) {
            if self.trace_calls {
                self.log_call(target);
            }
            self.cpu.pc = target;
            self.call_stack.push(target);
            let res = func(self);
            if res.is_ok() {
                self.call_stack.pop();
            }
            return res;
        }

        // Lazy on-demand Cranelift JIT compilation for any guest code address not statically registered.
        if target >= self.code_base && target < self.code_end && ((target - self.code_base) & 3) == 0
        {
            if let Some(mut compiler) = self.jit_compiler.take() {
                let compiled = compiler.compile(target);
                self.jit_compiler = Some(compiler);
                let jit_fn = compiled?;
                let slot = ((target - self.code_base) >> 2) as usize;
                if slot < self.jit_table.len() {
                    self.jit_table[slot] = Some(jit_fn);
                }
                return self.invoke_jit(target, jit_fn);
            }
        }
        Err(RuntimeError::UnmappedTarget(target))
    }

    #[inline(always)]
    fn invoke_jit(&mut self, target: u32, func: JitFn) -> Result<(), RuntimeError> {
        if self.trace_calls {
            self.log_call(target);
        }
        self.cpu.pc = target;
        self.call_stack.push(target);
        let cpu_ptr: *mut CpuState = &mut self.cpu;
        let rt_ptr: *mut Runtime = self;
        let status = unsafe { func(cpu_ptr, rt_ptr) };
        if status == jit_abi::JIT_OK {
            self.call_stack.pop();
            Ok(())
        } else {
            Err(self.take_last_error())
        }
    }

    /// Dispatch a direct or indirect call (`bl`, `bctrl`, `bctr` tail-call, or import thunk).
    #[inline(always)]
    pub fn call_guest(&mut self, target: u32) -> Result<(), RuntimeError> {
        let rel = target.wrapping_sub(self.code_base);
        if (rel & 3) == 0 {
            let slot = (rel >> 2) as usize;
            if let Some(&Some(func)) = self.dispatch_table.get(slot) {
                if self.trace_calls {
                    self.log_call(target);
                }
                self.cpu.pc = target;
                self.call_stack.push(target);
                let res = func(self);
                if res.is_ok() {
                    self.call_stack.pop();
                }
                return res;
            }
            if let Some(&Some(jit_fn)) = self.jit_table.get(slot) {
                return self.invoke_jit(target, jit_fn);
            }
        }
        self.call_guest_slow(target)
    }

    /// Call a PowerPC CFM Transition Vector (TVector) at `tvector_addr` (`[code_addr, toc_addr]`).
    pub fn call_tvector(&mut self, tvector_addr: u32) -> Result<(), RuntimeError> {
        let code_addr = self.mem.read_u32(tvector_addr);
        let new_toc = self.mem.read_u32(tvector_addr.wrapping_add(4));
        let saved_toc = self.cpu.r[2];
        self.cpu.r[2] = new_toc;
        let res = self.call_guest(code_addr);
        self.cpu.r[2] = saved_toc;
        res
    }
}
