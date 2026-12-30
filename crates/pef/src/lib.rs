pub mod container;
pub mod loader;
pub mod pidata;
pub mod rsrc;
pub mod symbols;

use std::collections::{BTreeMap, HashMap};
use std::fmt;

pub use container::{PefContainerHeader, PefSectionHeader, SectionKind, ShareKind};
pub use loader::{
    ExportedSymbol, ImportedLibrary, ImportedSymbol, LoaderHeader, LoaderSection, RelocHeader,
    SymbolClass,
};
pub use rsrc::{ResourceEntry, ResourceFork};
pub use symbols::{FunctionInfo, ImportGlueStub};

/// Default guest virtual memory layout for an instantiated PEF image.
pub const DEFAULT_CODE_BASE: u32 = 0x0010_0000;
pub const DEFAULT_DATA_BASE: u32 = 0x0040_0000;
/// Synthetic Transition Vectors (TVectors) for imported symbols live here.
/// Each import gets an 8-byte TVector: [code_addr: u32, toc_addr: u32],
/// where `code_addr = IMPORT_THUNK_BASE + import_index * 4`.
pub const IMPORT_TVECT_BASE: u32 = 0x0F00_0000;
pub const IMPORT_THUNK_BASE: u32 = 0x0F10_0000;

#[derive(Debug)]
pub enum PefError {
    Truncated(&'static str),
    InvalidMagic([u8; 8]),
    UnsupportedArch([u8; 4]),
    MissingSection(SectionKind),
    PiDataError(String),
    RelocError(String),
    RsrcError(String),
}

impl fmt::Display for PefError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            PefError::Truncated(ctx) => write!(f, "unexpected EOF while reading {ctx}"),
            PefError::InvalidMagic(m) => write!(f, "invalid PEF magic: {m:?}"),
            PefError::UnsupportedArch(a) => write!(f, "unsupported PEF architecture: {a:?}"),
            PefError::MissingSection(k) => write!(f, "missing required PEF section: {k:?}"),
            PefError::PiDataError(s) => write!(f, "PIData unpack error: {s}"),
            PefError::RelocError(s) => write!(f, "PEF relocation error: {s}"),
            PefError::RsrcError(s) => write!(f, "Resource fork parse error: {s}"),
        }
    }
}

impl std::error::Error for PefError {}

pub type Result<T> = std::result::Result<T, PefError>;

#[derive(Debug)]
pub struct PefFile {
    pub header: PefContainerHeader,
    pub sections: Vec<PefSectionHeader>,
    pub loader: LoaderSection,
    raw: Vec<u8>,
}

/// An instantiated, relocated PEF image ready for lifting or execution.
#[derive(Debug)]
pub struct LoadedPefImage {
    pub code_base: u32,
    pub code: Vec<u8>,
    pub data_base: u32,
    pub data: Vec<u8>,
    /// Synthetic TVector memory at `IMPORT_TVECT_BASE` (8 bytes per imported symbol).
    pub import_tvects: Vec<u8>,
    /// Guest address of the Main TVector, its entry code address, and its TOC (`r2`).
    pub main_tvector_addr: Option<u32>,
    pub main_code_addr: Option<u32>,
    pub main_toc_addr: Option<u32>,
    pub imported_libraries: Vec<ImportedLibrary>,
    pub imported_symbols: Vec<ImportedSymbol>,
    pub exported_symbols: Vec<ExportedSymbol>,
    /// Total relocation operations applied (individual pointer updates).
    pub relocations_applied: usize,
    /// Code offsets relocated as TVectors (candidate function entry points).
    pub relocated_code_targets: Vec<u32>,
    /// Code offsets relocated as raw CODE pointers (switch jump table entries).
    pub jump_table_targets: Vec<u32>,
    /// Named & discovered functions sorted by code offset.
    pub functions: Vec<FunctionInfo>,
    /// Cross-TOC import glue stubs keyed by code offset.
    pub import_glues: BTreeMap<u32, ImportGlueStub>,
    /// Quick lookup from synthetic import thunk address (`IMPORT_THUNK_BASE + idx * 4`) to import index.
    pub thunk_to_import: HashMap<u32, usize>,
}

impl PefFile {
    pub fn parse(bytes: Vec<u8>) -> Result<Self> {
        let header = PefContainerHeader::parse(&bytes)?;
        let sections = PefSectionHeader::parse_all(&bytes, &header)?;
        let loader_sec = sections
            .iter()
            .find(|s| s.section_kind == SectionKind::Loader)
            .ok_or(PefError::MissingSection(SectionKind::Loader))?;
        let loff = loader_sec.container_offset as usize;
        let lsize = loader_sec.packed_size as usize;
        if loff + lsize > bytes.len() {
            return Err(PefError::Truncated("loader section"));
        }
        let loader = LoaderSection::parse(&bytes[loff..loff + lsize])?;
        Ok(Self {
            header,
            sections,
            loader,
            raw: bytes,
        })
    }

    pub fn section_raw_bytes(&self, index: usize) -> Result<&[u8]> {
        let sec = self
            .sections
            .get(index)
            .ok_or(PefError::Truncated("section index"))?;
        let off = sec.container_offset as usize;
        let len = sec.packed_size as usize;
        if off + len > self.raw.len() {
            return Err(PefError::Truncated("section payload"));
        }
        Ok(&self.raw[off..off + len])
    }

    /// Instantiate sections into guest address space, unpack PIData, apply all PEF relocations,
    /// and discover MacsBug symbols, unnamed functions, and cross-TOC import glue stubs.
    pub fn instantiate(&self) -> Result<LoadedPefImage> {
        self.instantiate_at(DEFAULT_CODE_BASE, DEFAULT_DATA_BASE)
    }

    pub fn instantiate_at(&self, code_base: u32, data_base: u32) -> Result<LoadedPefImage> {
        let code_idx = self
            .sections
            .iter()
            .position(|s| s.section_kind == SectionKind::Code)
            .ok_or(PefError::MissingSection(SectionKind::Code))?;
        let data_idx = self
            .sections
            .iter()
            .position(|s| {
                matches!(
                    s.section_kind,
                    SectionKind::PatternInitData | SectionKind::UnpackedData
                )
            })
            .ok_or(PefError::MissingSection(SectionKind::PatternInitData))?;

        let code_sec = &self.sections[code_idx];
        let mut code = self.section_raw_bytes(code_idx)?.to_vec();
        if code.len() < code_sec.total_size as usize {
            code.resize(code_sec.total_size as usize, 0);
        }

        let data_sec = &self.sections[data_idx];
        let mut data = match data_sec.section_kind {
            SectionKind::PatternInitData => {
                let raw = self.section_raw_bytes(data_idx)?;
                pidata::unpack(raw, data_sec.unpacked_size as usize, data_sec.total_size as usize)?
            }
            SectionKind::UnpackedData => {
                let mut v = self.section_raw_bytes(data_idx)?.to_vec();
                if v.len() < data_sec.total_size as usize {
                    v.resize(data_sec.total_size as usize, 0);
                }
                v
            }
            _ => unreachable!(),
        };

        // Build synthetic TVectors for all imported symbols.
        let num_imports = self.loader.imported_symbols.len();
        let mut import_tvects = vec![0u8; num_imports * 8];
        let mut import_addrs = Vec::with_capacity(num_imports);
        let mut thunk_to_import = HashMap::with_capacity(num_imports);
        for i in 0..num_imports {
            let tvect_addr = IMPORT_TVECT_BASE + (i as u32) * 8;
            let thunk_addr = IMPORT_THUNK_BASE + (i as u32) * 4;
            import_tvects[i * 8..i * 8 + 4].copy_from_slice(&thunk_addr.to_be_bytes());
            // Put import index in the synthetic TOC slot for quick diagnostics.
            import_tvects[i * 8 + 4..i * 8 + 8].copy_from_slice(&(i as u32).to_be_bytes());
            import_addrs.push(tvect_addr);
            thunk_to_import.insert(thunk_addr, i);
        }

        // Section virtual base addresses by section index.
        let mut section_bases = vec![0u32; self.sections.len()];
        section_bases[code_idx] = code_base;
        section_bases[data_idx] = data_base;

        // Apply PEF relocations.
        let code_len = code.len() as u32;
        let mut relocations_applied = 0usize;
        let mut relocated_code_targets = Vec::new();
        let mut jump_table_targets = Vec::new();
        for rh in &self.loader.reloc_headers {
            let target_idx = rh.section_index as usize;
            let target_buf: &mut [u8] = if target_idx == data_idx {
                &mut data
            } else if target_idx == code_idx {
                &mut code
            } else {
                return Err(PefError::RelocError(format!(
                    "unsupported relocation target section {target_idx}"
                )));
            };
            let stats = loader::apply_relocations(
                &self.loader,
                rh,
                target_buf,
                &section_bases,
                code_base,
                code_len,
                &import_addrs,
            )?;
            relocations_applied += stats.applied;
            relocated_code_targets.extend(stats.tvector_code_targets);
            jump_table_targets.extend(stats.jump_table_code_targets);
        }
        relocated_code_targets.sort_unstable();
        relocated_code_targets.dedup();
        jump_table_targets.sort_unstable();
        jump_table_targets.dedup();

        // Read Main TVector (code_addr, toc_addr) from relocated data section.
        let (main_tvector_addr, main_code_addr, main_toc_addr) =
            if self.loader.header.main_section == data_idx as i32 {
                let off = self.loader.header.main_offset as usize;
                if off + 8 <= data.len() {
                    let c = u32::from_be_bytes(data[off..off + 4].try_into().unwrap());
                    let toc = u32::from_be_bytes(data[off + 4..off + 8].try_into().unwrap());
                    (Some(data_base + off as u32), Some(c), Some(toc))
                } else {
                    (None, None, None)
                }
            } else {
                (None, None, None)
            };

        // Scan cross-TOC import glue stubs and map them to imported symbols via TOC + relocated data.
        let import_glues = symbols::scan_import_glues(
            &code,
            &data,
            data_base,
            main_toc_addr,
            &self.loader.imported_symbols,
            &self.loader.imported_libraries,
        );

        // Scan PowerPC traceback tables (MacsBug symbols) and discover remaining functions.
        let functions = symbols::discover_functions(
            &code,
            code_base,
            main_code_addr,
            &relocated_code_targets,
            &import_glues,
        );

        Ok(LoadedPefImage {
            code_base,
            code,
            data_base,
            data,
            import_tvects,
            main_tvector_addr,
            main_code_addr,
            main_toc_addr,
            imported_libraries: self.loader.imported_libraries.clone(),
            imported_symbols: self.loader.imported_symbols.clone(),
            exported_symbols: self.loader.exported_symbols.clone(),
            relocations_applied,
            relocated_code_targets,
            jump_table_targets,
            functions,
            import_glues,
            thunk_to_import,
        })
    }
}
