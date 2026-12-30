use crate::{PefError, Result};

fn read_arg(buf: &[u8], pos: &mut usize) -> Result<usize> {
    let mut val: usize = 0;
    loop {
        if *pos >= buf.len() {
            return Err(PefError::PiDataError("unexpected EOF reading varint arg".into()));
        }
        let b = buf[*pos];
        *pos += 1;
        val = (val << 7) | ((b & 0x7F) as usize);
        if (b & 0x80) == 0 {
            return Ok(val);
        }
    }
}

/// Unpack a PEF Pattern-Initialized Data (PIData) section according to
/// Apple Mac OS Runtime Architectures Chapter 8.
pub fn unpack(packed: &[u8], expected_unpacked_size: usize, total_size: usize) -> Result<Vec<u8>> {
    let mut out = Vec::with_capacity(total_size.max(expected_unpacked_size));
    let mut pos = 0usize;

    while pos < packed.len() {
        let header = packed[pos];
        pos += 1;
        let opcode = (header >> 5) & 0x07;
        let mut count = (header & 0x1F) as usize;
        if count == 0 {
            count = read_arg(packed, &mut pos)?;
        }

        match opcode {
            // 0: Zero
            0 => {
                out.resize(out.len() + count, 0);
            }
            // 1: BlockCopy
            1 => {
                if pos + count > packed.len() {
                    return Err(PefError::PiDataError(format!(
                        "BlockCopy overrun at {pos} (count={count})"
                    )));
                }
                out.extend_from_slice(&packed[pos..pos + count]);
                pos += count;
            }
            // 2: RepeatedBlock
            2 => {
                let repeat_count = read_arg(packed, &mut pos)?;
                if pos + count > packed.len() {
                    return Err(PefError::PiDataError(format!(
                        "RepeatedBlock overrun at {pos}"
                    )));
                }
                let block = &packed[pos..pos + count];
                pos += count;
                for _ in 0..=repeat_count {
                    out.extend_from_slice(block);
                }
            }
            // 3: InterleaveRepeatBlockWithBlockCopy
            3 => {
                let custom_size = read_arg(packed, &mut pos)?;
                let repeat_count = read_arg(packed, &mut pos)?;
                if pos + count > packed.len() {
                    return Err(PefError::PiDataError(format!(
                        "InterleaveBlockCopy common overrun at {pos}"
                    )));
                }
                let common = &packed[pos..pos + count];
                pos += count;
                for _ in 0..repeat_count {
                    out.extend_from_slice(common);
                    if pos + custom_size > packed.len() {
                        return Err(PefError::PiDataError(format!(
                            "InterleaveBlockCopy custom overrun at {pos}"
                        )));
                    }
                    out.extend_from_slice(&packed[pos..pos + custom_size]);
                    pos += custom_size;
                }
                out.extend_from_slice(common);
            }
            // 4: InterleaveRepeatBlockWithZero
            4 => {
                let custom_size = read_arg(packed, &mut pos)?;
                let repeat_count = read_arg(packed, &mut pos)?;
                for _ in 0..repeat_count {
                    out.resize(out.len() + count, 0);
                    if pos + custom_size > packed.len() {
                        return Err(PefError::PiDataError(format!(
                            "InterleaveZero custom overrun at {pos}"
                        )));
                    }
                    out.extend_from_slice(&packed[pos..pos + custom_size]);
                    pos += custom_size;
                }
                out.resize(out.len() + count, 0);
            }
            other => {
                return Err(PefError::PiDataError(format!(
                    "unknown PIData opcode {other} at offset {}",
                    pos - 1
                )));
            }
        }
    }

    if out.len() != expected_unpacked_size {
        return Err(PefError::PiDataError(format!(
            "unpacked size mismatch: got {}, expected {}",
            out.len(),
            expected_unpacked_size
        )));
    }
    if total_size > out.len() {
        out.resize(total_size, 0);
    }
    Ok(out)
}
