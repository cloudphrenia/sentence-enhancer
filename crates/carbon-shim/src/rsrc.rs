use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::CarbonShim;

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "CurResFile" => {
            cpu.r[3] = shim.cur_res_file as i32 as u32;
            Ok(())
        }
        "UseResFile" => {
            shim.cur_res_file = cpu.r[3] as i16;
            shim.res_error = 0;
            Ok(())
        }
        "ResError" => {
            cpu.r[3] = shim.res_error as i32 as u32;
            Ok(())
        }
        "SetResLoad" => {
            shim.res_load = (cpu.r[3] & 0xFF) != 0;
            Ok(())
        }
        "Get1Resource" => {
            let rtype = cpu.r[3].to_be_bytes();
            let id = cpu.r[4] as i16;
            if let Some(&h) = shim.loaded_resources.get(&(rtype, id)) {
                shim.res_error = 0;
                cpu.r[3] = h;
            } else if let Some(entry) = shim.app_rsrc.get(&rtype, id) {
                match mem.alloc_handle(entry.data.len(), false) {
                    Ok(h) => {
                        let ptr = mem.read_u32(h);
                        if !entry.data.is_empty() {
                            let _ = mem.write_slice(ptr, &entry.data);
                        }
                        shim.loaded_resources.insert((rtype, id), h);
                        shim.res_error = 0;
                        cpu.r[3] = h;
                    }
                    Err(_) => {
                        shim.res_error = -108;
                        cpu.r[3] = 0;
                    }
                }
            } else {
                shim.res_error = -192; // resNotFound
                cpu.r[3] = 0;
            }
            Ok(())
        }
        "ReleaseResource" => {
            shim.res_error = 0;
            Ok(())
        }
        "GetResourceSizeOnDisk" => {
            let h = cpu.r[3];
            if let Some(sz) = mem.handle_size(h) {
                shim.res_error = 0;
                cpu.r[3] = sz as u32;
            } else {
                shim.res_error = -192;
                cpu.r[3] = (-1i32) as u32;
            }
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
