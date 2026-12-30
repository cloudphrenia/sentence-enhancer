use std::collections::BTreeMap;
use std::env;
use std::fs;
use std::path::PathBuf;

use pef::symbols::FunctionOrigin;
use pef::{PefFile, ResourceFork};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let path = env::args().nth(1).map(PathBuf::from).unwrap_or_else(|| {
        PathBuf::from("SpongeBob Typing/HD/SpongeBob SquarePants Typing/mac/SPT")
    });

    let raw = fs::read(&path)?;
    let pef = PefFile::parse(raw)?;
    let img = pef.instantiate()?;

    println!("=== PEF IMAGE: {} ===", path.display());
    println!(
        "Code:   base=0x{:08x} size={:>9} bytes ({} instructions)",
        img.code_base,
        img.code.len(),
        img.code.len() / 4
    );
    println!(
        "Data:   base=0x{:08x} size={:>9} bytes (unpacked PIData + BSS)",
        img.data_base,
        img.data.len()
    );
    println!(
        "Main:   tvec={:#x?} code={:#x?} toc={:#x?}",
        img.main_tvector_addr, img.main_code_addr, img.main_toc_addr
    );
    println!("Relocations applied:       {}", img.relocations_applied);
    println!("Relocated code targets:    {}", img.relocated_code_targets.len());
    println!(
        "Imported libraries/syms:   {} libs, {} symbols",
        img.imported_libraries.len(),
        img.imported_symbols.len()
    );

    let resolved_glues = img
        .import_glues
        .values()
        .filter(|g| g.import_index.is_some())
        .count();
    println!(
        "Import glue stubs found:   {} ({} resolved to exact symbol)",
        img.import_glues.len(),
        resolved_glues
    );

    let mut by_origin: BTreeMap<&'static str, usize> = BTreeMap::new();
    for f in &img.functions {
        let key = match f.origin {
            FunctionOrigin::TracebackTable => "TracebackTable (named)",
            FunctionOrigin::EntryPoint => "EntryPoint",
            FunctionOrigin::RelocatedTVector => "RelocatedTVector",
            FunctionOrigin::DirectCallTarget => "DirectCallTarget",
            FunctionOrigin::ImportGlue => "ImportGlue",
        };
        *by_origin.entry(key).or_default() += 1;
    }
    println!("Total functions mapped:    {}", img.functions.len());
    for (k, v) in by_origin {
        println!("  {k:28}: {v}");
    }

    println!("\nSample resolved import glues (first 10):");
    for g in img.import_glues.values().take(10) {
        println!(
            "  0x{:06x} (r2{:+6}) -> {} :: {}",
            g.code_offset,
            g.toc_disp,
            g.library_name.as_deref().unwrap_or("?"),
            g.symbol_name.as_deref().unwrap_or("?")
        );
    }

    // Also try reading macOS resource fork if present
    let rsrc_path = path.join("..namedfork/rsrc");
    if let Ok(rbytes) = fs::read(&rsrc_path) {
        let rfork = ResourceFork::parse(&rbytes)?;
        println!(
            "\nResource fork: {} bytes, {} resources parsed",
            rbytes.len(),
            rfork.entries.len()
        );
    }

    Ok(())
}
