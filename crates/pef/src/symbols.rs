use std::collections::{BTreeMap, BTreeSet};

use crate::loader::{ImportedLibrary, ImportedSymbol};
use crate::IMPORT_TVECT_BASE;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FunctionOrigin {
    TracebackTable,
    EntryPoint,
    RelocatedTVector,
    DirectCallTarget,
    ImportGlue,
}

#[derive(Debug, Clone)]
pub struct FunctionInfo {
    /// Byte offset from start of Code section.
    pub code_offset: u32,
    /// End of executable instructions (byte offset, exclusive).
    pub code_end: u32,
    /// End of traceback table padding (byte offset, exclusive).
    pub full_end: u32,
    /// MacsBug / traceback symbol name (or synthetic `sub_XXXXXX` name).
    pub name: String,
    pub origin: FunctionOrigin,
}

#[derive(Debug, Clone)]
pub struct ImportGlueStub {
    /// Code section byte offset of the 24-byte glue stub.
    pub code_offset: u32,
    /// Signed TOC displacement from `lwz r12, disp(r2)`.
    pub toc_disp: i16,
    /// Resolved import symbol index into `LoaderSection::imported_symbols`.
    pub import_index: Option<usize>,
    pub library_name: Option<String>,
    pub symbol_name: Option<String>,
}

/// Scan the Code section for Metrowerks CodeWarrior cross-TOC import glue stubs:
/// ```ppc
/// lwz   r12, disp(r2)   ; 0x8182xxxx
/// stw   r2, 20(r1)      ; 0x90410014
/// lwz   r0, 0(r12)      ; 0x800c0000
/// lwz   r2, 4(r12)      ; 0x804c0004
/// mtctr r0              ; 0x7c0903a6
/// bctr                  ; 0x4e800420
/// ```
pub fn scan_import_glues(
    code: &[u8],
    data: &[u8],
    data_base: u32,
    main_toc_addr: Option<u32>,
    imported_symbols: &[ImportedSymbol],
    _imported_libraries: &[ImportedLibrary],
) -> BTreeMap<u32, ImportGlueStub> {
    let mut glues = BTreeMap::new();
    let mut off = 0usize;
    while off + 24 <= code.len() {
        let w0 = u32::from_be_bytes(code[off..off + 4].try_into().unwrap());
        let w1 = u32::from_be_bytes(code[off + 4..off + 8].try_into().unwrap());
        let w2 = u32::from_be_bytes(code[off + 8..off + 12].try_into().unwrap());
        let w3 = u32::from_be_bytes(code[off + 12..off + 16].try_into().unwrap());
        let w4 = u32::from_be_bytes(code[off + 16..off + 20].try_into().unwrap());
        let w5 = u32::from_be_bytes(code[off + 20..off + 24].try_into().unwrap());

        if (w0 & 0xFFFF_0000) == 0x8182_0000
            && w1 == 0x9041_0014
            && w2 == 0x800C_0000
            && w3 == 0x804C_0004
            && w4 == 0x7C09_03A6
            && w5 == 0x4E80_0420
        {
            let toc_disp = (w0 & 0xFFFF) as i16;
            let mut import_index = None;
            let mut library_name = None;
            let mut symbol_name = None;

            if let Some(toc_addr) = main_toc_addr {
                let slot_addr = toc_addr.wrapping_add(toc_disp as i32 as u32);
                if slot_addr >= data_base {
                    let doff = (slot_addr - data_base) as usize;
                    if doff + 4 <= data.len() {
                        let tvect_ptr = u32::from_be_bytes(data[doff..doff + 4].try_into().unwrap());
                        if tvect_ptr >= IMPORT_TVECT_BASE {
                            let rel = tvect_ptr - IMPORT_TVECT_BASE;
                            if rel % 8 == 0 {
                                let idx = (rel / 8) as usize;
                                if let Some(sym) = imported_symbols.get(idx) {
                                    import_index = Some(idx);
                                    library_name = Some(sym.library_name.clone());
                                    symbol_name = Some(sym.name.clone());
                                }
                            }
                        }
                    }
                }
            }

            glues.insert(
                off as u32,
                ImportGlueStub {
                    code_offset: off as u32,
                    toc_disp,
                    import_index,
                    library_name,
                    symbol_name,
                },
            );
            off += 24;
            continue;
        }
        off += 4;
    }
    glues
}

/// Scan PowerPC Traceback Tables (MacsBug symbols) across the Code section,
/// then fill in unnamed function entries from direct `bl` call targets,
/// relocated TVectors, Main entry, and import glue stubs.
pub fn discover_functions(
    code: &[u8],
    code_base: u32,
    main_code_addr: Option<u32>,
    relocated_code_targets: &[u32],
    import_glues: &BTreeMap<u32, ImportGlueStub>,
) -> Vec<FunctionInfo> {
    let mut tb_funcs: Vec<FunctionInfo> = Vec::new();
    let n = code.len();
    let mut i = 0usize;
    let mut last_end = 0usize;

    while i + 12 <= n {
        let word = u32::from_be_bytes(code[i..i + 4].try_into().unwrap());
        if word == 0 {
            let ver = code[i + 4];
            let lang = code[i + 5];
            let b2 = code[i + 6];
            let b3 = code[i + 7];
            let fixedp = code[i + 10];
            let b7 = code[i + 11];
            let floatp = (b7 >> 1) & 0x7F;
            let has_tboff = (b2 & 0x20) != 0;
            let has_ctl = (b2 & 0x08) != 0;
            let int_hndl = (b3 & 0x80) != 0;
            let name_present = (b3 & 0x40) != 0;

            if ver == 0 && lang <= 15 && has_tboff && name_present {
                let mut p = i + 12;
                if fixedp != 0 || floatp != 0 {
                    p += 4;
                }
                let mut valid = p + 4 <= n;
                let mut tb_off = 0usize;
                if valid {
                    tb_off = u32::from_be_bytes(code[p..p + 4].try_into().unwrap()) as usize;
                    p += 4;
                    if tb_off == 0 || tb_off > i || (tb_off % 4) != 0 || (i - tb_off) < last_end {
                        valid = false;
                    }
                }
                if valid && int_hndl {
                    p += 4;
                }
                if valid && has_ctl {
                    if p + 4 > n {
                        valid = false;
                    } else {
                        let cnt = u32::from_be_bytes(code[p..p + 4].try_into().unwrap()) as usize;
                        if cnt > 64 || p + 4 + cnt * 4 > n {
                            valid = false;
                        } else {
                            p += 4 + cnt * 4;
                        }
                    }
                }
                if valid && p + 2 <= n {
                    let nlen = u16::from_be_bytes(code[p..p + 2].try_into().unwrap()) as usize;
                    p += 2;
                    if nlen > 0 && nlen < 512 && p + nlen <= n {
                        let raw = &code[p..p + nlen];
                        if raw.iter().all(|&c| (32..127).contains(&c)) {
                            let name = String::from_utf8_lossy(raw).into_owned();
                            let full_end = (p + nlen + 3) & !3;
                            tb_funcs.push(FunctionInfo {
                                code_offset: (i - tb_off) as u32,
                                code_end: i as u32,
                                full_end: full_end as u32,
                                name,
                                origin: FunctionOrigin::TracebackTable,
                            });
                            last_end = full_end;
                            i = full_end;
                            continue;
                        }
                    }
                }
            }
        }
        i += 4;
    }

    // Build a map of known starts -> FunctionInfo.
    let mut by_start: BTreeMap<u32, FunctionInfo> = BTreeMap::new();
    for f in &tb_funcs {
        by_start.insert(f.code_offset, f.clone());
    }

    // Add import glue stubs as functions so direct `bl` calls to them are recognized cleanly.
    for (&off, glue) in import_glues {
        let name = match (&glue.library_name, &glue.symbol_name) {
            (Some(lib), Some(sym)) => format!("__imp_{lib}__{sym}"),
            _ => format!("__imp_glue_{off:06x}"),
        };
        by_start.entry(off).or_insert(FunctionInfo {
            code_offset: off,
            code_end: off + 24,
            full_end: off + 24,
            name,
            origin: FunctionOrigin::ImportGlue,
        });
    }

    // Track intervals already strictly inside a traceback function or import glue.
    let inside_known = |addr: u32| -> bool {
        if let Some((&st, f)) = by_start.range(..=addr).next_back() {
            addr >= st && addr < f.full_end
        } else {
            false
        }
    };

    // Collect candidate starts outside traceback tables:
    // 1. Main entry point
    // 2. Relocated code pointers (TVectors / vtables / function pointers)
    // 3. Direct `bl` call targets across the entire Code section
    let mut extra_starts: BTreeMap<u32, FunctionOrigin> = BTreeMap::new();

    if let Some(main_addr) = main_code_addr {
        if main_addr >= code_base && (main_addr - code_base) < code.len() as u32 {
            let off = main_addr - code_base;
            if !inside_known(off) {
                extra_starts.insert(off, FunctionOrigin::EntryPoint);
            }
        }
    }

    for &off in relocated_code_targets {
        if (off as usize) < code.len() && (off % 4) == 0 && !inside_known(off) {
            extra_starts
                .entry(off)
                .or_insert(FunctionOrigin::RelocatedTVector);
        }
    }

    // Scan all non-traceback instructions for `bl` (opcode 18, LK=1, AA=0).
    let mut tb_mask = vec![false; code.len() / 4];
    for f in &tb_funcs {
        let s = (f.code_end as usize) / 4;
        let e = (f.full_end as usize).min(code.len()) / 4;
        for m in &mut tb_mask[s..e] {
            *m = true;
        }
    }
    let mut bl_targets = BTreeSet::new();
    for idx in 0..code.len() / 4 {
        if tb_mask[idx] {
            continue;
        }
        let off = idx * 4;
        let w = u32::from_be_bytes(code[off..off + 4].try_into().unwrap());
        let op = (w >> 26) & 0x3F;
        if op == 18 && (w & 1) == 1 && (w & 2) == 0 {
            // 26-bit signed displacement (bits 6..29 << 2)
            let mut disp = (w & 0x03FF_FFFC) as i32;
            if (disp & 0x0200_0000) != 0 {
                disp |= !0x03FF_FFFF;
            }
            let target = (off as i64) + (disp as i64);
            if target >= 0 && (target as usize) < code.len() {
                bl_targets.insert(target as u32);
            }
        }
    }
    for off in bl_targets {
        if !inside_known(off) {
            extra_starts
                .entry(off)
                .or_insert(FunctionOrigin::DirectCallTarget);
        }
    }

    // Merge all starts sorted, and assign end boundaries for extra (unnamed) functions up to the next start.
    let all_starts: Vec<u32> = by_start
        .keys()
        .copied()
        .chain(extra_starts.keys().copied())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();

    let mut result = Vec::with_capacity(all_starts.len());
    for (idx, &start) in all_starts.iter().enumerate() {
        if let Some(known) = by_start.get(&start) {
            result.push(known.clone());
        } else {
            let origin = extra_starts[&start];
            let next_start = all_starts
                .get(idx + 1)
                .copied()
                .unwrap_or(code.len() as u32);
            let name = match origin {
                FunctionOrigin::EntryPoint => format!("__start_{start:06x}"),
                _ => format!("sub_{start:06x}"),
            };
            result.push(FunctionInfo {
                code_offset: start,
                code_end: next_start,
                full_end: next_start,
                name,
                origin,
            });
        }
    }

    result
}
