use crate::{PefError, Result};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SectionKind {
    Code,
    UnpackedData,
    PatternInitData,
    Constant,
    Loader,
    Debug,
    ExecutableData,
    Exception,
    Traceback,
    Unknown(u8),
}

impl From<u8> for SectionKind {
    fn from(v: u8) -> Self {
        match v {
            0 => SectionKind::Code,
            1 => SectionKind::UnpackedData,
            2 => SectionKind::PatternInitData,
            3 => SectionKind::Constant,
            4 => SectionKind::Loader,
            5 => SectionKind::Debug,
            6 => SectionKind::ExecutableData,
            7 => SectionKind::Exception,
            8 => SectionKind::Traceback,
            other => SectionKind::Unknown(other),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ShareKind {
    Process,
    Global,
    Protected,
    Unknown(u8),
}

impl From<u8> for ShareKind {
    fn from(v: u8) -> Self {
        match v {
            1 => ShareKind::Process,
            4 => ShareKind::Global,
            5 => ShareKind::Protected,
            other => ShareKind::Unknown(other),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PefContainerHeader {
    pub tag1: [u8; 4],
    pub tag2: [u8; 4],
    pub architecture: [u8; 4],
    pub format_version: u32,
    pub date_time_stamp: u32,
    pub old_def_version: u32,
    pub old_imp_version: u32,
    pub current_version: u32,
    pub section_count: u16,
    pub inst_section_count: u16,
    pub reserved_a: u32,
}

#[derive(Debug, Clone)]
pub struct PefSectionHeader {
    pub index: usize,
    pub name: Option<String>,
    pub name_offset: i32,
    pub default_address: u32,
    pub total_size: u32,
    pub unpacked_size: u32,
    pub packed_size: u32,
    pub container_offset: u32,
    pub section_kind: SectionKind,
    pub share_kind: ShareKind,
    pub alignment_power: u8,
}

impl PefContainerHeader {
    pub const SIZE: usize = 40;

    pub fn parse(buf: &[u8]) -> Result<Self> {
        if buf.len() < Self::SIZE {
            return Err(PefError::Truncated("PEF container header"));
        }
        let magic: [u8; 8] = buf[0..8].try_into().unwrap();
        if &magic != b"Joy!peff" {
            return Err(PefError::InvalidMagic(magic));
        }
        let arch: [u8; 4] = buf[8..12].try_into().unwrap();
        if &arch != b"pwpc" {
            return Err(PefError::UnsupportedArch(arch));
        }
        Ok(Self {
            tag1: buf[0..4].try_into().unwrap(),
            tag2: buf[4..8].try_into().unwrap(),
            architecture: arch,
            format_version: u32::from_be_bytes(buf[12..16].try_into().unwrap()),
            date_time_stamp: u32::from_be_bytes(buf[16..20].try_into().unwrap()),
            old_def_version: u32::from_be_bytes(buf[20..24].try_into().unwrap()),
            old_imp_version: u32::from_be_bytes(buf[24..28].try_into().unwrap()),
            current_version: u32::from_be_bytes(buf[28..32].try_into().unwrap()),
            section_count: u16::from_be_bytes(buf[32..34].try_into().unwrap()),
            inst_section_count: u16::from_be_bytes(buf[34..36].try_into().unwrap()),
            reserved_a: u32::from_be_bytes(buf[36..40].try_into().unwrap()),
        })
    }
}

impl PefSectionHeader {
    pub const SIZE: usize = 28;

    pub fn parse_all(buf: &[u8], hdr: &PefContainerHeader) -> Result<Vec<Self>> {
        let count = hdr.section_count as usize;
        let table_end = PefContainerHeader::SIZE + count * Self::SIZE;
        if buf.len() < table_end {
            return Err(PefError::Truncated("PEF section headers"));
        }
        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let off = PefContainerHeader::SIZE + i * Self::SIZE;
            let name_offset = i32::from_be_bytes(buf[off..off + 4].try_into().unwrap());
            let name = if name_offset >= 0 {
                let start = table_end + name_offset as usize;
                if start < buf.len() {
                    let end = buf[start..]
                        .iter()
                        .position(|&b| b == 0)
                        .map(|p| start + p)
                        .unwrap_or(buf.len());
                    Some(String::from_utf8_lossy(&buf[start..end]).into_owned())
                } else {
                    None
                }
            } else {
                None
            };
            out.push(Self {
                index: i,
                name,
                name_offset,
                default_address: u32::from_be_bytes(buf[off + 4..off + 8].try_into().unwrap()),
                total_size: u32::from_be_bytes(buf[off + 8..off + 12].try_into().unwrap()),
                unpacked_size: u32::from_be_bytes(buf[off + 12..off + 16].try_into().unwrap()),
                packed_size: u32::from_be_bytes(buf[off + 16..off + 20].try_into().unwrap()),
                container_offset: u32::from_be_bytes(buf[off + 20..off + 24].try_into().unwrap()),
                section_kind: SectionKind::from(buf[off + 24]),
                share_kind: ShareKind::from(buf[off + 25]),
                alignment_power: buf[off + 26],
            });
        }
        Ok(out)
    }
}
