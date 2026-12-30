mod codegen;
mod decode;

use std::collections::BTreeMap;
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::path::{Path, PathBuf};

use pef::PefFile;

use crate::codegen::{lift_function, rust_fn_ident};
use crate::decode::{decode, Insn};

const DEFAULT_SPT: &str = "SpongeBob Typing/HD/SpongeBob SquarePants Typing/mac/SPT";

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = env::args().collect();
    let cmd = args.get(1).map(String::as_str).unwrap_or("stats");

    match cmd {
        "stats" => {
            let path = args.get(2).map(String::as_str).unwrap_or(DEFAULT_SPT);
            cmd_stats(Path::new(path))?;
        }
        "lift-one" => {
            let query = args.get(2).ok_or("usage: ppc-lifter lift-one <hex_off_or_substr> [SPT]")?;
            let path = args.get(3).map(String::as_str).unwrap_or(DEFAULT_SPT);
            cmd_lift_one(Path::new(path), query)?;
        }
        "generate" => {
            let out_dir = args.get(2).map(PathBuf::from).unwrap_or_else(|| PathBuf::from("generated/spt-recomp"));
            let shards: usize = args.get(3).and_then(|s| s.parse().ok()).unwrap_or(8);
            let path = args.get(4).map(String::as_str).unwrap_or(DEFAULT_SPT);
            cmd_generate(Path::new(path), &out_dir, shards)?;
        }
        _ => {
            eprintln!("Usage:");
            eprintln!("  ppc-lifter stats [SPT]");
            eprintln!("  ppc-lifter lift-one <hex_offset_or_name_substr> [SPT]");
            eprintln!("  ppc-lifter generate [out_dir] [shards] [SPT]");
        }
    }
    Ok(())
}

fn cmd_stats(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read(path)?;
    let img = PefFile::parse(raw)?.instantiate()?;

    let mut total_insns: usize = 0;
    let mut unknown_insns: usize = 0;
    let mut unknown_by_op: BTreeMap<(u32, u32), usize> = BTreeMap::new();

    for func in &img.functions {
        let mut off = func.code_offset as usize;
        let end = (func.code_end as usize).min(img.code.len());
        while off + 4 <= end {
            let w = u32::from_be_bytes(img.code[off..off + 4].try_into().unwrap());
            if w != 0 {
                total_insns += 1;
                if let Insn::Unknown(u) = decode(w) {
                    unknown_insns += 1;
                    let op = (u >> 26) & 0x3F;
                    let xo = if op == 31 || op == 19 || op == 63 {
                        (u >> 1) & 0x3FF
                    } else if op == 59 {
                        (u >> 1) & 0x1F
                    } else {
                        0
                    };
                    *unknown_by_op.entry((op, xo)).or_default() += 1;
                }
            }
            off += 4;
        }
    }

    let decoded = total_insns.saturating_sub(unknown_insns);
    let pct = if total_insns > 0 {
        100.0 * (decoded as f64) / (total_insns as f64)
    } else {
        0.0
    };
    println!("Functions scanned: {}", img.functions.len());
    println!("Instructions decoded: {decoded} / {total_insns} ({pct:.3}%)");
    println!("Unknown words (incl. inline jump tables / padding): {unknown_insns}");
    for ((op, xo), cnt) in unknown_by_op.iter().take(20) {
        println!("  op={op:2} xo={xo:4} : {cnt}");
    }
    Ok(())
}

fn cmd_lift_one(path: &Path, query: &str) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read(path)?;
    let img = PefFile::parse(raw)?.instantiate()?;

    let func = if let Some(hex) = query.strip_prefix("0x").or_else(|| query.strip_prefix("0X")) {
        let off = u32::from_str_radix(hex, 16)?;
        img.functions
            .iter()
            .find(|f| f.code_offset == off || (img.code_base + f.code_offset) == off)
    } else {
        img.functions.iter().find(|f| f.name.contains(query))
    }
    .ok_or_else(|| format!("no function matching `{query}`"))?;

    print!("{}", lift_function(&img, func));
    Ok(())
}

fn cmd_generate(path: &Path, out_dir: &Path, shards: usize) -> Result<(), Box<dyn std::error::Error>> {
    let raw = fs::read(path)?;
    let img = PefFile::parse(raw)?.instantiate()?;
    let shards = shards.max(1);

    // Clean any old single-crate layout
    if out_dir.exists() {
        fs::remove_dir_all(out_dir)?;
    }

    // Balance functions across `shards` independent Cargo sub-crates by code byte size
    // so Cargo compiles all shards in parallel across CPU cores.
    let mut bucket_bytes = vec![0usize; shards];
    let mut buckets: Vec<Vec<usize>> = vec![Vec::new(); shards];
    let mut order: Vec<usize> = (0..img.functions.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(img.functions[i].code_end.saturating_sub(img.functions[i].code_offset)));
    for idx in order {
        let best = bucket_bytes
            .iter()
            .enumerate()
            .min_by_key(|&(_, &b)| b)
            .unwrap()
            .0;
        let sz = img.functions[idx]
            .code_end
            .saturating_sub(img.functions[idx].code_offset) as usize;
        bucket_bytes[best] += sz.max(16);
        buckets[best].push(idx);
    }

    let mut agg_deps = String::new();
    let mut agg_lib = String::new();
    writeln!(&mut agg_lib, "// Auto-generated aggregator crate for SPT.\n")?;
    writeln!(&mut agg_lib, "pub fn register_all(rt: &mut ppc_runtime::Runtime) {{")?;

    for (s, mut indices) in buckets.into_iter().enumerate() {
        indices.sort_unstable();
        let crate_name = format!("spt-recomp-{s}");
        let mod_name = format!("spt_recomp_{s}");
        let crate_dir = out_dir.join(&crate_name);
        let src_dir = crate_dir.join("src");
        fs::create_dir_all(&src_dir)?;

        let mut shard_src = String::with_capacity(indices.len() * 1024);
        writeln!(&mut shard_src, "#![allow(non_snake_case)]")?;
        writeln!(
            &mut shard_src,
            "// Auto-generated shard {s} ({} functions)\n",
            indices.len()
        )?;
        let mut reg_src = String::with_capacity(indices.len() * 96);
        writeln!(
            &mut reg_src,
            "pub fn register_shard(rt: &mut ppc_runtime::Runtime) {{"
        )?;

        for idx in indices {
            let f = &img.functions[idx];
            shard_src.push_str(&lift_function(&img, f));
            shard_src.push('\n');
            let va = img.code_base + f.code_offset;
            let ident = rust_fn_ident(f);
            writeln!(&mut reg_src, "    rt.register_function(0x{va:08x}, {ident});")?;
        }
        writeln!(&mut reg_src, "}}")?;
        shard_src.push_str(&reg_src);

        fs::write(src_dir.join("lib.rs"), shard_src)?;
        let sub_toml = format!(
            r#"[package]
name = "{crate_name}"
version = "0.1.0"
edition = "2024"

[dependencies]
ppc-runtime = {{ path = "../../../crates/ppc-runtime" }}
"#
        );
        fs::write(crate_dir.join("Cargo.toml"), sub_toml)?;

        writeln!(&mut agg_deps, "{crate_name} = {{ path = \"{crate_name}\" }}")?;
        writeln!(&mut agg_lib, "    {mod_name}::register_shard(rt);")?;
    }

    writeln!(&mut agg_lib, "}}")?;
    fs::create_dir_all(out_dir.join("src"))?;
    fs::write(out_dir.join("src/lib.rs"), agg_lib)?;
    let agg_toml = format!(
        r#"[package]
name = "spt-recomp"
version = "0.1.0"
edition = "2024"

[dependencies]
ppc-runtime = {{ path = "../../crates/ppc-runtime" }}
{agg_deps}"#
    );
    fs::write(out_dir.join("Cargo.toml"), agg_toml)?;

    println!(
        "Generated {} functions balanced across {} parallel sub-crates in {}",
        img.functions.len(),
        shards,
        out_dir.display()
    );
    Ok(())
}
