use std::collections::BTreeMap;

use crate::{PefError, Result};

#[derive(Debug, Clone)]
pub struct ResourceEntry {
    pub rtype: [u8; 4],
    pub id: i16,
    pub name: Option<String>,
    pub attrs: u8,
    pub data: Vec<u8>,
}

impl ResourceEntry {
    pub fn type_str(&self) -> String {
        String::from_utf8_lossy(&self.rtype).into_owned()
    }
}

#[derive(Debug, Default)]
pub struct ResourceFork {
    pub entries: Vec<ResourceEntry>,
    by_type_id: BTreeMap<([u8; 4], i16), usize>,
}

impl ResourceFork {
    pub fn parse(buf: &[u8]) -> Result<Self> {
        if buf.len() < 16 {
            return Err(PefError::RsrcError("resource fork shorter than header".into()));
        }
        let data_off = u32::from_be_bytes(buf[0..4].try_into().unwrap()) as usize;
        let map_off = u32::from_be_bytes(buf[4..8].try_into().unwrap()) as usize;
        let data_len = u32::from_be_bytes(buf[8..12].try_into().unwrap()) as usize;
        let map_len = u32::from_be_bytes(buf[12..16].try_into().unwrap()) as usize;

        if data_off + data_len > buf.len() || map_off + map_len > buf.len() || map_len < 30 {
            return Err(PefError::RsrcError("resource fork header offsets out of bounds".into()));
        }

        let type_list_rel = u16::from_be_bytes(buf[map_off + 24..map_off + 26].try_into().unwrap()) as usize;
        let name_list_rel = u16::from_be_bytes(buf[map_off + 26..map_off + 28].try_into().unwrap()) as usize;
        let tl_base = map_off + type_list_rel;
        let nl_base = map_off + name_list_rel;

        if tl_base + 2 > buf.len() {
            return Err(PefError::RsrcError("resource type list out of bounds".into()));
        }
        let num_types_m1 = u16::from_be_bytes(buf[tl_base..tl_base + 2].try_into().unwrap());
        let num_types = if num_types_m1 == 0xFFFF {
            0
        } else {
            num_types_m1 as usize + 1
        };

        let mut entries = Vec::new();
        let mut by_type_id = BTreeMap::new();

        for t in 0..num_types {
            let toff = tl_base + 2 + t * 8;
            if toff + 8 > buf.len() {
                return Err(PefError::RsrcError("truncated type list entry".into()));
            }
            let rtype: [u8; 4] = buf[toff..toff + 4].try_into().unwrap();
            let count = u16::from_be_bytes(buf[toff + 4..toff + 6].try_into().unwrap()) as usize + 1;
            let ref_off = u16::from_be_bytes(buf[toff + 6..toff + 8].try_into().unwrap()) as usize;

            for r in 0..count {
                let roff = tl_base + ref_off + r * 12;
                if roff + 12 > buf.len() {
                    return Err(PefError::RsrcError("truncated resource reference entry".into()));
                }
                let id = i16::from_be_bytes(buf[roff..roff + 2].try_into().unwrap());
                let name_off = i16::from_be_bytes(buf[roff + 2..roff + 4].try_into().unwrap());
                let attrs_and_off = u32::from_be_bytes(buf[roff + 4..roff + 8].try_into().unwrap());
                let attrs = ((attrs_and_off >> 24) & 0xFF) as u8;
                let res_data_rel = (attrs_and_off & 0x00FF_FFFF) as usize;

                let name = if name_off >= 0 {
                    let npos = nl_base + name_off as usize;
                    if npos < buf.len() {
                        let nlen = buf[npos] as usize;
                        if npos + 1 + nlen <= buf.len() {
                            Some(String::from_utf8_lossy(&buf[npos + 1..npos + 1 + nlen]).into_owned())
                        } else {
                            None
                        }
                    } else {
                        None
                    }
                } else {
                    None
                };

                let dpos = data_off + res_data_rel;
                if dpos + 4 > buf.len() {
                    return Err(PefError::RsrcError("resource data offset out of bounds".into()));
                }
                let rlen = u32::from_be_bytes(buf[dpos..dpos + 4].try_into().unwrap()) as usize;
                if dpos + 4 + rlen > buf.len() {
                    return Err(PefError::RsrcError("resource data length out of bounds".into()));
                }
                let data = buf[dpos + 4..dpos + 4 + rlen].to_vec();
                let idx = entries.len();
                entries.push(ResourceEntry {
                    rtype,
                    id,
                    name,
                    attrs,
                    data,
                });
                by_type_id.insert((rtype, id), idx);
            }
        }

        Ok(Self {
            entries,
            by_type_id,
        })
    }

    pub fn get(&self, rtype: &[u8; 4], id: i16) -> Option<&ResourceEntry> {
        self.by_type_id
            .get(&(*rtype, id))
            .map(|&idx| &self.entries[idx])
    }
}
