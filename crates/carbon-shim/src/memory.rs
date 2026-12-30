use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::CarbonShim;

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "NewPtr" | "NewPtrClear" => {
            let size = cpu.r[3] as usize;
            let zero = symbol == "NewPtrClear";
            match mem.alloc_ptr(size, zero) {
                Ok(ptr) => {
                    shim.mem_error = 0;
                    cpu.r[3] = ptr;
                }
                Err(_) => {
                    shim.mem_error = -108; // memFullErr
                    cpu.r[3] = 0;
                }
            }
            Ok(())
        }
        "DisposePtr" => {
            let ptr = cpu.r[3];
            if ptr != 0 {
                mem.free_ptr(ptr);
            }
            shim.mem_error = 0;
            Ok(())
        }
        "NewHandle" => {
            let size = cpu.r[3] as usize;
            match mem.alloc_handle(size, true) {
                Ok(h) => {
                    shim.mem_error = 0;
                    cpu.r[3] = h;
                }
                Err(_) => {
                    shim.mem_error = -108;
                    cpu.r[3] = 0;
                }
            }
            Ok(())
        }
        "DisposeHandle" => {
            let h = cpu.r[3];
            if h != 0 {
                mem.free_handle(h);
            }
            shim.mem_error = 0;
            Ok(())
        }
        "GetHandleSize" => {
            let h = cpu.r[3];
            if let Some(sz) = mem.handle_size(h) {
                shim.mem_error = 0;
                cpu.r[3] = sz as u32;
            } else {
                shim.mem_error = -109; // nilHandleErr
                cpu.r[3] = 0;
            }
            Ok(())
        }
        "SetHandleSize" => {
            let h = cpu.r[3];
            let new_size = cpu.r[4] as usize;
            let old_ptr = if h != 0 { mem.read_u32(h) } else { 0 };
            let old_size = mem.handle_size(h).unwrap_or(0);
            match mem.alloc_ptr(new_size, true) {
                Ok(new_ptr) => {
                    let copy_len = old_size.min(new_size);
                    if old_ptr != 0 && copy_len > 0 {
                        if let Ok(bytes) = mem.read_slice(old_ptr, copy_len).map(|s| s.to_vec()) {
                            let _ = mem.write_slice(new_ptr, &bytes);
                        }
                    }
                    mem.update_handle_ptr(h, new_ptr);
                    shim.mem_error = 0;
                }
                Err(_) => {
                    shim.mem_error = -108;
                }
            }
            Ok(())
        }
        "PtrToHand" => {
            // OSErr PtrToHand(const void *srcPtr, Handle *dstHndl, long size)
            let src = cpu.r[3];
            let dst_h_ptr = cpu.r[4];
            let size = cpu.r[5] as usize;
            match mem.alloc_handle(size, false) {
                Ok(h) => {
                    let dst_ptr = mem.read_u32(h);
                    if size > 0 {
                        if let Ok(bytes) = mem.read_slice(src, size).map(|s| s.to_vec()) {
                            let _ = mem.write_slice(dst_ptr, &bytes);
                        }
                    }
                    mem.write_u32(dst_h_ptr, h);
                    shim.mem_error = 0;
                    cpu.r[3] = 0;
                }
                Err(_) => {
                    shim.mem_error = -108;
                    cpu.r[3] = (-108i32) as u32;
                }
            }
            Ok(())
        }
        "HLock" | "HUnlock" | "MoreMasters" | "MoreMasterPointers" => {
            shim.mem_error = 0;
            Ok(())
        }
        "BlockMoveData" => {
            // void BlockMoveData(const void *srcPtr, void *destPtr, Size byteCount)
            let src = cpu.r[3];
            let dst = cpu.r[4];
            let count = cpu.r[5] as usize;
            if count > 0 {
                match mem.read_slice(src, count).map(|s| s.to_vec()) {
                    Ok(data) => {
                        if let Err(e) = mem.write_slice(dst, &data) {
                            return Some(Err(e.into()));
                        }
                    }
                    Err(e) => return Some(Err(e.into())),
                }
            }
            Ok(())
        }
        "MemError" => {
            cpu.r[3] = shim.mem_error as i32 as u32;
            Ok(())
        }
        "FreeMem" | "MaxBlock" => {
            cpu.r[3] = 32 * 1024 * 1024;
            Ok(())
        }
        "MaxMem" | "TempMaxMem" => {
            let grow_ptr = cpu.r[3];
            if grow_ptr != 0 {
                mem.write_u32(grow_ptr, 0);
            }
            cpu.r[3] = 32 * 1024 * 1024;
            Ok(())
        }
        "Munger" => {
            // long Munger(Handle h, long offset, const void *ptr1, long len1, const void *ptr2, long len2)
            let h = cpu.r[3];
            let offset = (cpu.r[4] as i32).max(0) as usize;
            let ptr1 = cpu.r[5];
            let len1 = cpu.r[6] as i32;
            let ptr2 = cpu.r[7];
            let len2 = cpu.r[8] as i32;

            let old_size = mem.handle_size(h).unwrap_or(0);
            let old_ptr = if h != 0 { mem.read_u32(h) } else { 0 };
            let mut buf = if old_ptr != 0 && old_size > 0 {
                mem.read_slice(old_ptr, old_size).map(|s| s.to_vec()).unwrap_or_default()
            } else {
                Vec::new()
            };

            let repl = if ptr2 != 0 && len2 > 0 {
                mem.read_slice(ptr2, len2 as usize).map(|s| s.to_vec()).unwrap_or_default()
            } else {
                Vec::new()
            };

            let result_off: i32 = if ptr1 == 0 {
                // Direct replace/insert at `offset` of `len1` bytes (or to end if len1 < 0)
                let start = offset.min(buf.len());
                let del_len = if len1 < 0 {
                    buf.len() - start
                } else {
                    (len1 as usize).min(buf.len() - start)
                };
                if ptr2 != 0 {
                    buf.splice(start..start + del_len, repl.iter().copied());
                }
                (start + repl.len()) as i32
            } else if len1 > 0 {
                let needle = mem.read_slice(ptr1, len1 as usize).map(|s| s.to_vec()).unwrap_or_default();
                let start = offset.min(buf.len());
                if let Some(pos) = buf[start..].windows(needle.len()).position(|w| w == needle.as_slice()) {
                    let abs = start + pos;
                    if ptr2 != 0 {
                        buf.splice(abs..abs + needle.len(), repl.iter().copied());
                        (abs + repl.len()) as i32
                    } else {
                        abs as i32
                    }
                } else {
                    -1
                }
            } else {
                offset as i32
            };

            // Write updated buffer back to handle
            if let Ok(new_ptr) = mem.alloc_ptr(buf.len(), false) {
                if !buf.is_empty() {
                    let _ = mem.write_slice(new_ptr, &buf);
                }
                mem.write_u32(h, new_ptr);
                // Keep handle_allocs/ptr_size consistent by updating via set_handle_ptr if needed
                mem.update_handle_ptr(h, new_ptr);
            }
            shim.mem_error = 0;
            cpu.r[3] = result_off as u32;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
