use crate::{PefError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SymbolClass {
    Code,
    Data,
    TVector,
    Toc,
    Glue,
    Unknown(u8),
}

impl From<u8> for SymbolClass {
    fn from(v: u8) -> Self {
        match v & 0x0F {
            0 => SymbolClass::Code,
            1 => SymbolClass::Data,
            2 => SymbolClass::TVector,
            3 => SymbolClass::Toc,
            4 => SymbolClass::Glue,
            other => SymbolClass::Unknown(other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct LoaderHeader {
    pub main_section: i32,
    pub main_offset: u32,
    pub init_section: i32,
    pub init_offset: u32,
    pub term_section: i32,
    pub term_offset: u32,
    pub imported_library_count: u32,
    pub total_imported_symbol_count: u32,
    pub reloc_section_count: u32,
    pub reloc_instr_offset: u32,
    pub loader_strings_offset: u32,
    pub export_hash_offset: u32,
    pub export_hash_table_power: u32,
    pub exported_symbol_count: u32,
}

#[derive(Debug, Clone)]
pub struct ImportedLibrary {
    pub name: String,
    pub old_imp_version: u32,
    pub current_version: u32,
    pub imported_symbol_count: u32,
    pub first_imported_symbol: u32,
    pub options: u8,
}

impl ImportedLibrary {
    pub fn is_weak(&self) -> bool {
        (self.options & 0x40) != 0
    }
    pub fn init_before(&self) -> bool {
        (self.options & 0x80) != 0
    }
}

#[derive(Debug, Clone)]
pub struct ImportedSymbol {
    pub index: usize,
    pub library_index: usize,
    pub library_name: String,
    pub name: String,
    pub class: SymbolClass,
    pub weak: bool,
}

#[derive(Debug, Clone)]
pub struct ExportedSymbol {
    pub name: String,
    pub class: SymbolClass,
    pub value: u32,
    pub section_index: i16,
}

#[derive(Debug, Clone)]
pub struct RelocHeader {
    pub section_index: u16,
    pub reloc_count: u32,
    pub first_reloc_offset: u32,
}

#[derive(Debug, Clone)]
pub struct LoaderSection {
    pub header: LoaderHeader,
    pub imported_libraries: Vec<ImportedLibrary>,
    pub imported_symbols: Vec<ImportedSymbol>,
    pub reloc_headers: Vec<RelocHeader>,
    pub exported_symbols: Vec<ExportedSymbol>,
    pub reloc_instructions: Vec<u16>,
}

fn read_cstr(buf: &[u8], off: usize) -> String {
    if off >= buf.len() {
        return String::new();
    }
    let end = buf[off..]
        .iter()
        .position(|&b| b == 0)
        .map(|p| off + p)
        .unwrap_or(buf.len());
    String::from_utf8_lossy(&buf[off..end]).into_owned()
}

impl LoaderSection {
    pub fn parse(buf: &[u8]) -> Result<Self> {
        if buf.len() < 56 {
            return Err(PefError::Truncated("PEF loader info header"));
        }
        let header = LoaderHeader {
            main_section: i32::from_be_bytes(buf[0..4].try_into().unwrap()),
            main_offset: u32::from_be_bytes(buf[4..8].try_into().unwrap()),
            init_section: i32::from_be_bytes(buf[8..12].try_into().unwrap()),
            init_offset: u32::from_be_bytes(buf[12..16].try_into().unwrap()),
            term_section: i32::from_be_bytes(buf[16..20].try_into().unwrap()),
            term_offset: u32::from_be_bytes(buf[20..24].try_into().unwrap()),
            imported_library_count: u32::from_be_bytes(buf[24..28].try_into().unwrap()),
            total_imported_symbol_count: u32::from_be_bytes(buf[28..32].try_into().unwrap()),
            reloc_section_count: u32::from_be_bytes(buf[32..36].try_into().unwrap()),
            reloc_instr_offset: u32::from_be_bytes(buf[36..40].try_into().unwrap()),
            loader_strings_offset: u32::from_be_bytes(buf[40..44].try_into().unwrap()),
            export_hash_offset: u32::from_be_bytes(buf[44..48].try_into().unwrap()),
            export_hash_table_power: u32::from_be_bytes(buf[48..52].try_into().unwrap()),
            exported_symbol_count: u32::from_be_bytes(buf[52..56].try_into().unwrap()),
        };

        let strings_base = header.loader_strings_offset as usize;
        let mut pos = 56usize;

        let mut imported_libraries = Vec::with_capacity(header.imported_library_count as usize);
        for _ in 0..header.imported_library_count {
            if pos + 24 > buf.len() {
                return Err(PefError::Truncated("PEF imported library table"));
            }
            let name_off = u32::from_be_bytes(buf[pos..pos + 4].try_into().unwrap()) as usize;
            let old_imp_version = u32::from_be_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            let current_version = u32::from_be_bytes(buf[pos + 8..pos + 12].try_into().unwrap());
            let imported_symbol_count =
                u32::from_be_bytes(buf[pos + 12..pos + 16].try_into().unwrap());
            let first_imported_symbol =
                u32::from_be_bytes(buf[pos + 16..pos + 20].try_into().unwrap());
            let options = buf[pos + 20];
            pos += 24;
            imported_libraries.push(ImportedLibrary {
                name: read_cstr(buf, strings_base + name_off),
                old_imp_version,
                current_version,
                imported_symbol_count,
                first_imported_symbol,
                options,
            });
        }

        let mut imported_symbols = Vec::with_capacity(header.total_imported_symbol_count as usize);
        for sym_idx in 0..header.total_imported_symbol_count as usize {
            if pos + 4 > buf.len() {
                return Err(PefError::Truncated("PEF imported symbol table"));
            }
            let raw = u32::from_be_bytes(buf[pos..pos + 4].try_into().unwrap());
            pos += 4;
            let cls_byte = ((raw >> 24) & 0xFF) as u8;
            let name_off = (raw & 0x00FF_FFFF) as usize;
            let (lib_idx, lib_name) = imported_libraries
                .iter()
                .enumerate()
                .find(|(_, lib)| {
                    sym_idx >= lib.first_imported_symbol as usize
                        && sym_idx < (lib.first_imported_symbol + lib.imported_symbol_count) as usize
                })
                .map(|(i, lib)| (i, lib.name.clone()))
                .unwrap_or((usize::MAX, "<unknown>".to_string()));
            imported_symbols.push(ImportedSymbol {
                index: sym_idx,
                library_index: lib_idx,
                library_name: lib_name,
                name: read_cstr(buf, strings_base + name_off),
                class: SymbolClass::from(cls_byte),
                weak: (cls_byte & 0x80) != 0,
            });
        }

        let mut reloc_headers = Vec::with_capacity(header.reloc_section_count as usize);
        for _ in 0..header.reloc_section_count {
            if pos + 12 > buf.len() {
                return Err(PefError::Truncated("PEF relocation header"));
            }
            let section_index = u16::from_be_bytes(buf[pos..pos + 2].try_into().unwrap());
            let reloc_count = u32::from_be_bytes(buf[pos + 4..pos + 8].try_into().unwrap());
            let first_reloc_offset = u32::from_be_bytes(buf[pos + 8..pos + 12].try_into().unwrap());
            pos += 12;
            reloc_headers.push(RelocHeader {
                section_index,
                reloc_count,
                first_reloc_offset,
            });
        }

        // Parse relocation instruction stream (from reloc_instr_offset to loader_strings_offset).
        let reloc_start = header.reloc_instr_offset as usize;
        let reloc_end = header.loader_strings_offset as usize;
        if reloc_end > buf.len() || reloc_start > reloc_end {
            return Err(PefError::Truncated("PEF relocation stream"));
        }
        let mut reloc_instructions = Vec::with_capacity((reloc_end - reloc_start) / 2);
        let mut rpos = reloc_start;
        while rpos + 2 <= reloc_end {
            reloc_instructions.push(u16::from_be_bytes(buf[rpos..rpos + 2].try_into().unwrap()));
            rpos += 2;
        }

        // Parse exported symbols.
        let mut exported_symbols = Vec::with_capacity(header.exported_symbol_count as usize);
        if header.exported_symbol_count > 0 {
            let hash_slots = 1usize << header.export_hash_table_power;
            let key_table_off = header.export_hash_offset as usize + hash_slots * 4;
            let sym_table_off = key_table_off + (header.exported_symbol_count as usize) * 4;
            for i in 0..header.exported_symbol_count as usize {
                let soff = sym_table_off + i * 10;
                if soff + 10 > buf.len() {
                    return Err(PefError::Truncated("PEF exported symbol table"));
                }
                let cls_and_name = u32::from_be_bytes(buf[soff..soff + 4].try_into().unwrap());
                let value = u32::from_be_bytes(buf[soff + 4..soff + 8].try_into().unwrap());
                let section_index = i16::from_be_bytes(buf[soff + 8..soff + 10].try_into().unwrap());
                let cls_byte = ((cls_and_name >> 24) & 0xFF) as u8;
                let name_off = (cls_and_name & 0x00FF_FFFF) as usize;
                exported_symbols.push(ExportedSymbol {
                    name: read_cstr(buf, strings_base + name_off),
                    class: SymbolClass::from(cls_byte),
                    value,
                    section_index,
                });
            }
        }

        Ok(Self {
            header,
            imported_libraries,
            imported_symbols,
            reloc_headers,
            exported_symbols,
            reloc_instructions,
        })
    }
}

pub struct RelocStats {
    pub applied: usize,
    /// Code offsets relocated by DESC/DSC2 (real function TVectors).
    pub tvector_code_targets: Vec<u32>,
    /// Code offsets relocated by CODE (typically switch jump table entries).
    pub jump_table_code_targets: Vec<u32>,
}

fn add_u32_at(buf: &mut [u8], off: usize, delta: u32) -> Result<u32> {
    if off + 4 > buf.len() {
        return Err(PefError::RelocError(format!(
            "relocation write out of bounds: offset 0x{off:x}, len 0x{:x}",
            buf.len()
        )));
    }
    let old = u32::from_be_bytes(buf[off..off + 4].try_into().unwrap());
    let new_val = old.wrapping_add(delta);
    buf[off..off + 4].copy_from_slice(&new_val.to_be_bytes());
    Ok(new_val)
}

/// Execute Apple's PEF Relocation VM over a single relocation header.
pub fn apply_relocations(
    loader: &LoaderSection,
    rh: &RelocHeader,
    target: &mut [u8],
    section_bases: &[u32],
    code_base: u32,
    code_len: u32,
    import_addrs: &[u32],
) -> Result<RelocStats> {
    let start_idx = (rh.first_reloc_offset / 2) as usize;
    let end_idx = start_idx + rh.reloc_count as usize;
    if end_idx > loader.reloc_instructions.len() {
        return Err(PefError::RelocError(format!(
            "relocation slice {start_idx}..{end_idx} exceeds stream len {}",
            loader.reloc_instructions.len()
        )));
    }
    let instrs = &loader.reloc_instructions[start_idx..end_idx];

    let mut reloc_addr: usize = 0;
    let mut import_index: usize = 0;
    let mut section_c: u32 = *section_bases.first().unwrap_or(&0);
    let mut section_d: u32 = *section_bases.get(1).unwrap_or(&0);
    let mut repeat_remaining: Option<u32> = None;

    let mut applied: usize = 0;
    let mut tvector_code_targets = Vec::new();
    let mut jump_table_code_targets = Vec::new();
    let mut ip: usize = 0;

    while ip < instrs.len() {
        let w = instrs[ip];
        ip += 1;

        let hi2 = w >> 14;
        if hi2 == 0b00 {
            // RelocBySectDWithSkip (DDAT): delta (8 bits, in words), count (6 bits)
            let skip_words = ((w >> 6) & 0xFF) as usize;
            let count = (w & 0x3F) as usize;
            reloc_addr += skip_words * 4;
            for _ in 0..count {
                add_u32_at(target, reloc_addr, section_d)?;
                reloc_addr += 4;
                applied += 1;
            }
            continue;
        }

        let hi4 = w >> 12;
        match hi4 {
            0b0100 => {
                let subop = (w >> 9) & 0x07;
                let count = ((w & 0x1FF) as usize) + 1;
                match subop {
                    // CODE (switch jump tables & direct code pointers)
                    0 => {
                        for _ in 0..count {
                            let val = add_u32_at(target, reloc_addr, section_c)?;
                            if val >= code_base && val < code_base + code_len {
                                jump_table_code_targets.push(val - code_base);
                            }
                            reloc_addr += 4;
                            applied += 1;
                        }
                    }
                    // DATA
                    1 => {
                        for _ in 0..count {
                            add_u32_at(target, reloc_addr, section_d)?;
                            reloc_addr += 4;
                            applied += 1;
                        }
                    }
                    // DESC (12-byte TVector: code, toc, env)
                    2 => {
                        for _ in 0..count {
                            let val = add_u32_at(target, reloc_addr, section_c)?;
                            if val >= code_base && val < code_base + code_len {
                                tvector_code_targets.push(val - code_base);
                            }
                            reloc_addr += 4;
                            add_u32_at(target, reloc_addr, section_d)?;
                            reloc_addr += 8;
                            applied += 2;
                        }
                    }
                    // DSC2 (8-byte TVector: code, toc)
                    3 => {
                        for _ in 0..count {
                            let val = add_u32_at(target, reloc_addr, section_c)?;
                            if val >= code_base && val < code_base + code_len {
                                tvector_code_targets.push(val - code_base);
                            }
                            reloc_addr += 4;
                            add_u32_at(target, reloc_addr, section_d)?;
                            reloc_addr += 4;
                            applied += 2;
                        }
                    }
                    // VTBL (8-byte vtable entry: data ptr + 4-byte skip)
                    4 => {
                        for _ in 0..count {
                            add_u32_at(target, reloc_addr, section_d)?;
                            reloc_addr += 8;
                            applied += 1;
                        }
                    }
                    // SYMR (import run)
                    5 => {
                        for _ in 0..count {
                            let imp_addr = *import_addrs.get(import_index).ok_or_else(|| {
                                PefError::RelocError(format!(
                                    "SYMR import_index {import_index} out of bounds"
                                ))
                            })?;
                            add_u32_at(target, reloc_addr, imp_addr)?;
                            reloc_addr += 4;
                            import_index += 1;
                            applied += 1;
                        }
                    }
                    other => {
                        return Err(PefError::RelocError(format!(
                            "unknown 0100 subop {other} (word 0x{w:04x}) at ip {}",
                            ip - 1
                        )));
                    }
                }
            }
            0b0110 => {
                let subop = (w >> 9) & 0x07;
                let idx = (w & 0x1FF) as usize;
                match subop {
                    // SYMB
                    0 => {
                        let imp_addr = *import_addrs.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("SYMB index {idx} out of bounds"))
                        })?;
                        add_u32_at(target, reloc_addr, imp_addr)?;
                        reloc_addr += 4;
                        import_index = idx + 1;
                        applied += 1;
                    }
                    // CDIS
                    1 => {
                        section_c = *section_bases.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("CDIS section {idx} out of bounds"))
                        })?;
                    }
                    // DTIS
                    2 => {
                        section_d = *section_bases.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("DTIS section {idx} out of bounds"))
                        })?;
                    }
                    // SECN
                    3 => {
                        let base = *section_bases.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("SECN section {idx} out of bounds"))
                        })?;
                        add_u32_at(target, reloc_addr, base)?;
                        reloc_addr += 4;
                        applied += 1;
                    }
                    other => {
                        return Err(PefError::RelocError(format!(
                            "unknown 0110 subop {other} (word 0x{w:04x}) at ip {}",
                            ip - 1
                        )));
                    }
                }
            }
            // RelocIncrPosition (DELT): byte offset = (w & 0xFFF) + 1
            0b1000 => {
                reloc_addr += ((w & 0x0FFF) as usize) + 1;
            }
            // RelocSmRepeat (RPT)
            0b1001 => {
                let block_count = (((w >> 8) & 0x0F) as usize) + 1;
                let repeat_count = ((w & 0xFF) as u32) + 1;
                match repeat_remaining {
                    None => {
                        repeat_remaining = Some(repeat_count - 1);
                        if ip < 1 + block_count {
                            return Err(PefError::RelocError("RPT underflow".into()));
                        }
                        ip -= 1 + block_count;
                    }
                    Some(0) => {
                        repeat_remaining = None;
                    }
                    Some(rem) => {
                        repeat_remaining = Some(rem - 1);
                        ip -= 1 + block_count;
                    }
                }
            }
            // Large 2-word instructions: LABS (101000), LSYM (101001)
            0b1010 => {
                if ip >= instrs.len() {
                    return Err(PefError::RelocError("truncated 2-word reloc op".into()));
                }
                let next_w = instrs[ip] as u32;
                ip += 1;
                let subop = (w >> 10) & 0x03;
                let val26 = (((w & 0x03FF) as u32) << 16) | next_w;
                match subop {
                    // LABS (RelocSetPosition)
                    0 => {
                        reloc_addr = val26 as usize;
                    }
                    // LSYM (RelocLgByImport)
                    1 => {
                        let idx = val26 as usize;
                        let imp_addr = *import_addrs.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("LSYM index {idx} out of bounds"))
                        })?;
                        add_u32_at(target, reloc_addr, imp_addr)?;
                        reloc_addr += 4;
                        import_index = idx + 1;
                        applied += 1;
                    }
                    other => {
                        return Err(PefError::RelocError(format!(
                            "unknown 1010 subop {other} (word 0x{w:04x})"
                        )));
                    }
                }
            }
            // Large 2-word instructions: LRPT (101100), LSEC (101101)
            0b1011 => {
                if ip >= instrs.len() {
                    return Err(PefError::RelocError("truncated 2-word 1011 reloc op".into()));
                }
                let next_w = instrs[ip] as u32;
                ip += 1;
                let subop = (w >> 10) & 0x03;
                let field4 = (w >> 6) & 0x0F;
                let val22 = (((w & 0x3F) as u32) << 16) | next_w;
                match subop {
                    // LRPT
                    0 => {
                        let block_count = (field4 as usize) + 1;
                        if val22 == 0 {
                            continue;
                        }
                        match repeat_remaining {
                            None => {
                                repeat_remaining = Some(val22 - 1);
                                if ip < 2 + block_count {
                                    return Err(PefError::RelocError("LRPT underflow".into()));
                                }
                                ip -= 2 + block_count;
                            }
                            Some(0) => {
                                repeat_remaining = None;
                            }
                            Some(rem) => {
                                repeat_remaining = Some(rem - 1);
                                ip -= 2 + block_count;
                            }
                        }
                    }
                    // LSEC
                    1 => {
                        let idx = val22 as usize;
                        let base = *section_bases.get(idx).ok_or_else(|| {
                            PefError::RelocError(format!("LSEC section {idx} out of bounds"))
                        })?;
                        match field4 {
                            0 => {
                                add_u32_at(target, reloc_addr, base)?;
                                reloc_addr += 4;
                                applied += 1;
                            }
                            1 => section_c = base,
                            2 => section_d = base,
                            other => {
                                return Err(PefError::RelocError(format!(
                                    "unknown LSEC subop {other}"
                                )));
                            }
                        }
                    }
                    other => {
                        return Err(PefError::RelocError(format!(
                            "unknown 1011 subop {other} (word 0x{w:04x})"
                        )));
                    }
                }
            }
            _ => {
                return Err(PefError::RelocError(format!(
                    "unknown relocation opcode 0x{w:04x} at ip {}",
                    ip - 1
                )));
            }
        }
    }

    Ok(RelocStats {
        applied,
        tvector_code_targets,
        jump_table_code_targets,
    })
}
