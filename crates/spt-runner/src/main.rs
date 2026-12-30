use std::env;
use std::fs;
use std::path::PathBuf;
use std::sync::Arc;

use carbon_shim::{CarbonShim, ScriptedAction};
use pef::{PefFile, ResourceFork};
use ppc_jit::PpcJitCompiler;
use ppc_runtime::{Runtime, RuntimeError};

const DEFAULT_SPT: &str = "SpongeBob Typing/HD/SpongeBob SquarePants Typing/mac/SPT";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let mut spt_path = PathBuf::from(DEFAULT_SPT);
    let mut stub_unimplemented = false;
    let mut trace_calls = false;
    let mut quiet = false;
    let mut max_calls: Option<usize> = None;
    let mut dump_ppm: Option<PathBuf> = None;
    let mut headless_step_ms: u64 = 0;
    let mut log_qd = false;
    let mut scripted_actions: Vec<(usize, ScriptedAction)> = Vec::new();

    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--stub" => stub_unimplemented = true,
            "--trace-calls" => trace_calls = true,
            "--quiet" => quiet = true,
            "--max-calls" => {
                i += 1;
                max_calls = args.get(i).and_then(|s| s.parse().ok());
            }
            "--dump-ppm" => {
                i += 1;
                dump_ppm = args.get(i).map(PathBuf::from);
            }
            "--step-ms" => {
                i += 1;
                headless_step_ms = args.get(i).and_then(|s| s.parse().ok()).unwrap_or(16);
            }
            "--log-qd" => log_qd = true,
            "--jit" => {}
            "--click" => {
                i += 1;
                if let Some(spec) = args.get(i) {
                    let parts: Vec<i32> = spec.split(':').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() == 3 {
                        scripted_actions.push((parts[0] as usize, ScriptedAction::Click(parts[1] as i16, parts[2] as i16)));
                    }
                }
            }
            "--move" => {
                i += 1;
                if let Some(spec) = args.get(i) {
                    let parts: Vec<i32> = spec.split(':').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() == 3 {
                        scripted_actions.push((parts[0] as usize, ScriptedAction::Move(parts[1] as i16, parts[2] as i16)));
                    }
                }
            }
            "--key" => {
                i += 1;
                if let Some(spec) = args.get(i) {
                    let parts: Vec<i32> = spec.split(':').filter_map(|p| p.parse().ok()).collect();
                    if parts.len() == 3 {
                        scripted_actions.push((parts[0] as usize, ScriptedAction::Key(parts[1] as u8, parts[2] as u8)));
                    }
                }
            }
            other => spt_path = PathBuf::from(other),
        }
        i += 1;
    }

    let raw = fs::read(&spt_path)?;
    let img = Arc::new(PefFile::parse(raw)?.instantiate()?);

    let rsrc = fs::read(spt_path.join("..namedfork/rsrc"))
        .ok()
        .and_then(|b| ResourceFork::parse(&b).ok())
        .unwrap_or_default();

    let disc_root = PathBuf::from("SpongeBob Typing");
    let user_data_root = PathBuf::from(".spt-userdata");
    let mut shim = CarbonShim::new(rsrc, disc_root, user_data_root);
    shim.log_all_calls = !quiet;
    shim.log_qd = log_qd;
    shim.stub_unimplemented = stub_unimplemented;
    shim.max_calls = max_calls;
    shim.dump_ppm_path = dump_ppm;
    shim.headless_frame_us = headless_step_ms * 1000;
    scripted_actions.sort_by_key(|(at, _)| *at);
    shim.scripted_actions = scripted_actions;

    let mut rt = Runtime::new(&img, Box::new(shim));
    rt.trace_calls = trace_calls;
    let jit = PpcJitCompiler::new(img.clone())?;
    rt.set_jit_compiler(Box::new(jit));
    carbon_shim::register_fast_hooks(&mut rt);

    let main_addr = img
        .main_code_addr
        .ok_or("PEF image has no Main entry point")?;
    let toc_addr = img.main_toc_addr.unwrap_or(0);
    eprintln!(
        "Booting SPT Main @ 0x{main_addr:08x} (TOC=0x{toc_addr:08x}, SP=0x{:08x})...",
        rt.cpu.r[1]
    );

    match rt.call_guest(main_addr) {
        Ok(()) => eprintln!("Main returned cleanly (r3=0x{:08x}).", rt.cpu.r[3]),
        Err(RuntimeError::ExitToShell) => eprintln!("Guest exited via ExitToShell."),
        Err(e) => {
            eprintln!("\n=== EXECUTION STOPPED ===");
            eprintln!("Error: {e}");
            eprintln!(
                "Registers: r1(SP)=0x{:08x} r2(TOC)=0x{:08x} r3=0x{:08x} r4=0x{:08x} r5=0x{:08x} lr=0x{:08x} ctr=0x{:08x}",
                rt.cpu.r[1], rt.cpu.r[2], rt.cpu.r[3], rt.cpu.r[4], rt.cpu.r[5], rt.cpu.lr, rt.cpu.ctr
            );
            eprintln!("Backtrace:\n{}", rt.format_backtrace());
        }
    }

    Ok(())
}
