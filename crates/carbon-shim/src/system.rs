use std::time::{SystemTime, UNIX_EPOCH};

use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::CarbonShim;

/// Seconds between Mac OS epoch (1904-01-01) and Unix epoch (1970-01-01).
const MAC_EPOCH_OFFSET: u64 = 2_082_844_800;

fn fourcc_str(v: u32) -> String {
    let b = v.to_be_bytes();
    String::from_utf8_lossy(&b).into_owned()
}

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "Gestalt" => {
            let selector = cpu.r[3];
            let response_ptr = cpu.r[4];
            let sel_bytes = selector.to_be_bytes();
            let (err, resp): (i16, u32) = match &sel_bytes {
                b"sysv" => (0, 0x1028), // Mac OS X 10.2.8
                b"cbon" => (0, 0x0160), // CarbonLib 1.6
                b"sysa" => (0, 2),      // gestaltPowerPC
                b"ppcf" => (0, 0x0000), // No AltiVec required (G3)
                b"qdrw" => (0, 0x0290), // 32-bit Color QuickDraw
                b"qd  " => (0, 0x0290),
                b"menu" => (0, 0x0003), // Menu Manager present + Carbon
                b"wind" => (0, 0x0003),
                b"dply" => (0, 0x0007), // Display Manager 2.x
                b"fs  " => (0, 0x000F), // FSRef + HFS+ + 2TB+ support
                b"nav " => (0, 0x0200), // Navigation Services
                b"appr" => (0, 0x0003), // Appearance Manager
                b"evnt" => (0, 0x0001),
                b"snd " => (0, 0x003F),
                b"ram " | b"lram" => (0, 128 * 1024 * 1024),
                b"vm  " => (0, 0),
                b"fpu " => (0, 0),
                b"os  " => (0, 0x000F),
                _ => {
                    eprintln!("  [Gestalt] selector '{}' (0x{selector:08x}) -> gestaltUndefSelectorErr", fourcc_str(selector));
                    (-5551, 0) // gestaltUndefSelectorErr
                }
            };
            if err == 0 && response_ptr != 0 {
                mem.write_u32(response_ptr, resp);
            }
            cpu.r[3] = err as i32 as u32;
            Ok(())
        }
        "GetDateTime" => {
            // void GetDateTime(unsigned long *secs)
            let ptr = cpu.r[3];
            let unix_secs = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map(|d| d.as_secs())
                .unwrap_or(0);
            let mac_secs = (unix_secs.wrapping_add(MAC_EPOCH_OFFSET)) as u32;
            if ptr != 0 {
                mem.write_u32(ptr, mac_secs);
            }
            Ok(())
        }
        "ReadLocation" => {
            // void ReadLocation(MachineLocation *loc) — 12 bytes (latitude, longitude, gmtDelta/dls)
            let ptr = cpu.r[3];
            if ptr != 0 {
                let _ = mem.write_slice(ptr, &[0u8; 12]);
            }
            Ok(())
        }
        "ConvertUTCToLocalTime" => {
            // OSStatus ConvertUTCToLocalTime(const UTCDateTime *utc, LocalDateTime *local)
            let src = cpu.r[3];
            let dst = cpu.r[4];
            if src != 0 && dst != 0 {
                if let Ok(bytes) = mem.read_slice(src, 8).map(|s| s.to_vec()) {
                    let _ = mem.write_slice(dst, &bytes);
                }
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "FlushEvents" => {
            shim.host.flush_events();
            cpu.r[3] = 0;
            Ok(())
        }
        "UnloadScrap" | "InitCursor" | "SetEventMask" | "ShowCursor"
        | "HideCursor" | "SysBeep" | "InvalMenuBar" | "DrawMenuBar"
        | "SetMenuBar" | "AppendMenu" | "InsertMenu" | "DeleteMenu"
        | "DisposeMenu" | "EnableMenuItem" | "DisableMenuItem" | "HiliteMenu"
        | "SetMenuItemText" | "CFRelease" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "GetNewMBar" | "NewMenu" | "GetMenu" => {
            // Return a valid non-null opaque handle so menu setup succeeds cleanly
            match mem.alloc_handle(32, true) {
                Ok(h) => {
                    cpu.r[3] = h;
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        "GetMenuItemText" => {
            // void GetMenuItemText(MenuRef menu, short item, Str255 itemString)
            let dst = cpu.r[5];
            if dst != 0 {
                mem.write_u8(dst, 0);
            }
            Ok(())
        }
        "GetItemCmd" | "GetItemMark" => {
            let dst = cpu.r[5];
            if dst != 0 {
                mem.write_u16(dst, 0);
            }
            Ok(())
        }
        "MenuKey" | "MenuSelect" | "AEProcessAppleEvent" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "__CFStringMakeConstantString" => {
            let s = mem.read_cstr(cpu.r[3], 128);
            eprintln!("  [CF] CFSTR({s:?})");
            // Return the C-string pointer as an opaque CFStringRef
            Ok(())
        }
        "CFURLCreateFromFSRef" | "CFURLCreateCopyAppendingPathComponent" | "CFBundleCreate" => {
            // Return NULL so optional OS X CoreGraphics framework lookups fall back gracefully to Carbon
            cpu.r[3] = 0;
            Ok(())
        }
        "CFBundleLoadExecutable" | "CFBundleGetFunctionPointerForName" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "NewAEEventHandlerUPP" | "NewControlActionUPP" | "NewNavEventUPP"
        | "NewDMDisplayModeListIteratorUPP" => {
            // On PowerPC Carbon, a UPP simply wraps the TVector pointer passed in r3.
            // Returning r3 preserves the exact callback TVector!
            Ok(())
        }
        "AEInstallEventHandler" => {
            let ev_class = fourcc_str(cpu.r[3]);
            let ev_id = fourcc_str(cpu.r[4]);
            let handler_upp = cpu.r[5];
            eprintln!("  [AE] install handler '{ev_class}'/'{ev_id}' -> UPP 0x{handler_upp:08x}");
            cpu.r[3] = 0;
            Ok(())
        }
        "GetProcessInformation" => {
            // OSErr GetProcessInformation(const ProcessSerialNumber *PSN, ProcessInfoRec *info)
            // Classic ProcessInfoRec: processInfoLength(0), processName(4, StringPtr), processNumber(8, 8B),
            // processType(16, 'APPL'), processSignature(20, 'SPTT'), processMode(24), ... processAppSpec(48, FSSpec*)
            let info_ptr = cpu.r[4];
            if info_ptr != 0 {
                let name_ptr = mem.read_u32(info_ptr.wrapping_add(4));
                if name_ptr != 0 {
                    let pname = b"\x03SPT";
                    let _ = mem.write_slice(name_ptr, pname);
                }
                mem.write_u32(info_ptr.wrapping_add(16), u32::from_be_bytes(*b"APPL"));
                mem.write_u32(info_ptr.wrapping_add(20), u32::from_be_bytes(*b"SPTT"));
                let spec_ptr = mem.read_u32(info_ptr.wrapping_add(48));
                if spec_ptr != 0 {
                    // FSSpec: vRefNum(i16), parID(i32), name(Str63) -> real app folder `mac/SPT`
                    mem.write_u16(spec_ptr, shim.fs.cur_vref as u16);
                    mem.write_u32(spec_ptr.wrapping_add(2), shim.fs.cur_dir_id as u32);
                    let _ = mem.write_slice(spec_ptr.wrapping_add(6), b"\x03SPT");
                }
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "ParamText" => {
            let p0 = if cpu.r[3] != 0 { mem.read_pstr(cpu.r[3]) } else { String::new() };
            let p1 = if cpu.r[4] != 0 { mem.read_pstr(cpu.r[4]) } else { String::new() };
            let p2 = if cpu.r[5] != 0 { mem.read_pstr(cpu.r[5]) } else { String::new() };
            let p3 = if cpu.r[6] != 0 { mem.read_pstr(cpu.r[6]) } else { String::new() };
            eprintln!("  [ALERT ParamText] ^0={p0:?} ^1={p1:?} ^2={p2:?} ^3={p3:?}");
            Ok(())
        }
        "NoteAlert" => {
            let alert_id = cpu.r[3] as i16;
            eprintln!("  [ALERT NoteAlert] id={alert_id} -> returning 1 (OK)");
            cpu.r[3] = 1;
            Ok(())
        }
        "WaitNextEvent" | "GetNextEvent" => {
            // Boolean WaitNextEvent(EventMask eventMask, EventRecord *theEvent, UInt32 sleep, RgnHandle mouseRgn)
            shim.host
                .guest_wne
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            if shim.host.quit_requested.load(std::sync::atomic::Ordering::Relaxed) {
                return Some(Err(RuntimeError::ExitToShell));
            }
            shim.virtual_us = shim.virtual_us.wrapping_add(shim.headless_frame_us);
            let ev_ptr = cpu.r[4];
            let ticks = ((shim.elapsed_us() as f64) * 60.0 / 1_000_000.0) as u32;
            let (ox, oy) = shim
                .qd
                .ports
                .get(&shim.qd.front_window)
                .map(|p| p.global_origin)
                .unwrap_or((0, 0));

            if let Some(ev) = shim.host.pop_event() {
                shim.qd.force_present_next = true;
                if ev_ptr != 0 {
                    match ev {
                        crate::host::HostEvent::MouseDown { x, y, modifiers } => {
                            mem.write_u16(ev_ptr, 1); // mouseDown
                            mem.write_u32(ev_ptr + 2, 0);
                            mem.write_u32(ev_ptr + 6, ticks);
                            mem.write_u16(ev_ptr + 10, y.wrapping_add(oy) as u16);
                            mem.write_u16(ev_ptr + 12, x.wrapping_add(ox) as u16);
                            mem.write_u16(ev_ptr + 14, modifiers & !0x0080);
                        }
                        crate::host::HostEvent::MouseUp { x, y, modifiers } => {
                            mem.write_u16(ev_ptr, 2); // mouseUp
                            mem.write_u32(ev_ptr + 2, 0);
                            mem.write_u32(ev_ptr + 6, ticks);
                            mem.write_u16(ev_ptr + 10, y.wrapping_add(oy) as u16);
                            mem.write_u16(ev_ptr + 12, x.wrapping_add(ox) as u16);
                            mem.write_u16(ev_ptr + 14, modifiers | 0x0080);
                        }
                        crate::host::HostEvent::KeyDown {
                            mac_char,
                            mac_keycode,
                            modifiers,
                            auto_key,
                        } => {
                            let (mx, my) = shim.host.mouse_pos();
                            mem.write_u16(ev_ptr, if auto_key { 5 } else { 3 }); // autoKey / keyDown
                            let msg = ((mac_keycode as u32) << 8) | (mac_char as u32);
                            mem.write_u32(ev_ptr + 2, msg);
                            mem.write_u32(ev_ptr + 6, ticks);
                            mem.write_u16(ev_ptr + 10, my.wrapping_add(oy) as u16);
                            mem.write_u16(ev_ptr + 12, mx.wrapping_add(ox) as u16);
                            mem.write_u16(ev_ptr + 14, modifiers);
                        }
                        crate::host::HostEvent::KeyUp {
                            mac_char,
                            mac_keycode,
                            modifiers,
                        } => {
                            let (mx, my) = shim.host.mouse_pos();
                            mem.write_u16(ev_ptr, 4); // keyUp
                            let msg = ((mac_keycode as u32) << 8) | (mac_char as u32);
                            mem.write_u32(ev_ptr + 2, msg);
                            mem.write_u32(ev_ptr + 6, ticks);
                            mem.write_u16(ev_ptr + 10, my.wrapping_add(oy) as u16);
                            mem.write_u16(ev_ptr + 12, mx.wrapping_add(ox) as u16);
                            mem.write_u16(ev_ptr + 14, modifiers);
                        }
                    }
                }
                cpu.r[3] = 1; // true (event returned)
            } else {
                if ev_ptr != 0 {
                    let (mx, my) = shim.host.mouse_pos();
                    mem.write_u16(ev_ptr, 0); // nullEvent
                    mem.write_u32(ev_ptr + 2, 0);
                    mem.write_u32(ev_ptr + 6, ticks);
                    mem.write_u16(ev_ptr + 10, my.wrapping_add(oy) as u16);
                    mem.write_u16(ev_ptr + 12, mx.wrapping_add(ox) as u16);
                    mem.write_u16(ev_ptr + 14, shim.host.mac_modifiers());
                }
                if shim.interactive {
                    // Flush any rate-limited dirty frame once the 16ms frame budget elapses.
                    if shim.qd.screen_dirty
                        && shim.qd.last_present.elapsed() >= std::time::Duration::from_millis(16)
                    {
                        shim.qd.flush_dirty_to_host(mem, &shim.host);
                    }
                    // During file loading / menu transitions, don't sleep at all so transitions stay snappy.
                    // Otherwise pace cleanly at ~120 Hz while waking up *immediately* (<0.1ms) on any mouse move or key/click.
                    if shim.activity_count == shim.last_wne_activity {
                        shim.host
                            .wait_for_input_or_timeout(std::time::Duration::from_millis(8));
                    }
                    shim.last_wne_activity = shim.activity_count;
                }
                cpu.r[3] = 0; // false (nullEvent)
            }
            Ok(())
        }
        "GetMouse" => {
            // void GetMouse(Point *mouseLoc) — returns local coordinates in current GrafPort
            let pt = cpu.r[3];
            if pt != 0 {
                let (mx, my) = shim.host.mouse_pos();
                mem.write_u16(pt, my as u16);
                mem.write_u16(pt + 2, mx as u16);
            }
            Ok(())
        }
        "Button" | "StillDown" | "WaitMouseUp" => {
            let down = shim.host.mouse_down.load(std::sync::atomic::Ordering::Relaxed);
            cpu.r[3] = if down { 1 } else { 0 };
            Ok(())
        }
        "GetCurrentKeyModifiers" => {
            cpu.r[3] = shim.host.mac_modifiers() as u32;
            Ok(())
        }
        "GetDblTime" => {
            cpu.r[3] = 30;
            Ok(())
        }
        "GetCursor" | "GetCCursor" => {
            match mem.alloc_handle(68, true) {
                Ok(h) => {
                    cpu.r[3] = h;
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        "SetCursor" | "SetCCursor" | "SetThemeCursor" | "DisposeCCursor" => Ok(()),
        "GetQDGlobalsScreenBits" => {
            // BitMap *GetQDGlobalsScreenBits(BitMap *screenBits)
            // BitMap: baseAddr(4), rowBytes(2), bounds(Rect: top, left, bottom, right = 8)
            let bm_ptr = cpu.r[3];
            if bm_ptr != 0 {
                mem.write_u32(bm_ptr, 0);
                mem.write_u16(bm_ptr.wrapping_add(4), 800 * 4);
                mem.write_u16(bm_ptr.wrapping_add(6), 0); // top
                mem.write_u16(bm_ptr.wrapping_add(8), 0); // left
                mem.write_u16(bm_ptr.wrapping_add(10), 600); // bottom
                mem.write_u16(bm_ptr.wrapping_add(12), 800); // right
            }
            cpu.r[3] = bm_ptr;
            Ok(())
        }
        "ExitToShell" => Err(RuntimeError::ExitToShell),
        "Debugger" => {
            eprintln!("  [CarbonLib::Debugger] called!");
            Ok(())
        }
        "TickCount" => {
            let ticks = ((shim.elapsed_us() as f64) * 60.0 / 1_000_000.0) as u32;
            cpu.r[3] = ticks;
            Ok(())
        }
        "Microseconds" => {
            // void Microseconds(UnsignedWide *microTickCount)
            let ptr = cpu.r[3];
            let us = shim.elapsed_us();
            if ptr != 0 {
                mem.write_u64(ptr, us);
            }
            Ok(())
        }
        "Delay" => {
            // void Delay(unsigned long numTicks, unsigned long *finalTicks)
            let num_ticks = cpu.r[3] as u64;
            shim.virtual_us = shim.virtual_us.wrapping_add(num_ticks * 16_667);
            let final_ptr = cpu.r[4];
            let ticks = ((shim.elapsed_us() as f64) * 60.0 / 1_000_000.0) as u32;
            if final_ptr != 0 {
                mem.write_u32(final_ptr, ticks);
            }
            Ok(())
        }
        "CopyCStringToPascal" => {
            let src = cpu.r[3];
            let dst = cpu.r[4];
            let s = mem.read_cstr(src, 255);
            let bytes = s.as_bytes();
            let len = bytes.len().min(255);
            mem.write_u8(dst, len as u8);
            if len > 0 {
                if let Err(e) = mem.write_slice(dst.wrapping_add(1), &bytes[..len]) {
                    return Some(Err(e.into()));
                }
            }
            Ok(())
        }
        "CopyPascalStringToC" => {
            let src = cpu.r[3];
            let dst = cpu.r[4];
            let s = mem.read_pstr(src);
            let bytes = s.as_bytes();
            if !bytes.is_empty() {
                if let Err(e) = mem.write_slice(dst, bytes) {
                    return Some(Err(e.into()));
                }
            }
            mem.write_u8(dst.wrapping_add(bytes.len() as u32), 0);
            Ok(())
        }
        "ceil" => {
            cpu.f[1] = cpu.f[1].ceil();
            Ok(())
        }
        "floor" => {
            cpu.f[1] = cpu.f[1].floor();
            Ok(())
        }
        "pow" => {
            cpu.f[1] = cpu.f[1].powf(cpu.f[2]);
            Ok(())
        }
        "nan" => {
            cpu.f[1] = f64::NAN;
            Ok(())
        }
        "dec2num" => {
            // double dec2num(const decimal *d)
            // Classic PowerPC `decimal`: sgn(i8 +0), unused(i8 +1), exp(i16 +2), sig.length(u8 +4), sig.text(+5)
            let d = cpu.r[3];
            let sgn = mem.read_u8(d) != 0;
            let exp = mem.read_i16(d + 2) as i32;
            let len = mem.read_u8(d + 4) as usize;
            let text = mem
                .read_slice(d + 5, len.min(36))
                .map(|s| String::from_utf8_lossy(s).into_owned())
                .unwrap_or_default();
            let val: f64 = if text.starts_with('I') || text.starts_with('i') {
                f64::INFINITY
            } else if text.starts_with('N') || text.starts_with('n') {
                f64::NAN
            } else if text.is_empty() {
                0.0
            } else {
                let s = format!("{text}e{exp}");
                s.parse::<f64>().unwrap_or(0.0)
            };
            cpu.f[1] = if sgn { -val } else { val };
            Ok(())
        }
        "num2dec" => {
            // void num2dec(const decform *f, double x, decimal *d)
            // Classic PowerPC Mac OS ABI:
            //   r3 = const decform *f  (char style; short digits;)
            //   f1 = double x          (consumes parameter words r4 and r5!)
            //   r6 = decimal *d        (sgn: i8, unused: i8, exp: i16, sig: Str36)
            let f_ptr = cpu.r[3];
            let d_ptr = cpu.r[6];
            let x = cpu.f[1];
            if d_ptr != 0 {
                let (style, digits) = if f_ptr != 0 {
                    (mem.read_u8(f_ptr), mem.read_i16(f_ptr.wrapping_add(2)))
                } else {
                    (0, 15)
                };
                let sgn: u8 = if x.is_sign_negative() { 1 } else { 0 };
                mem.write_u8(d_ptr, sgn);
                mem.write_u8(d_ptr + 1, 0);
                if x.is_nan() {
                    mem.write_u16(d_ptr + 2, 0);
                    mem.write_u8(d_ptr + 4, 1);
                    mem.write_u8(d_ptr + 5, b'N');
                } else if x.is_infinite() {
                    mem.write_u16(d_ptr + 2, 0);
                    mem.write_u8(d_ptr + 4, 1);
                    mem.write_u8(d_ptr + 5, b'I');
                } else if x == 0.0 {
                    mem.write_u16(d_ptr + 2, 0);
                    mem.write_u8(d_ptr + 4, 1);
                    mem.write_u8(d_ptr + 5, b'0');
                } else if style == 1 {
                    // FIXEDDECIMAL: `digits` decimal places after the decimal point
                    let frac = digits.clamp(0, 17) as usize;
                    let formatted = format!("{:.*}", frac, x.abs());
                    let mant = formatted.replace('.', "");
                    let trimmed = mant.trim_start_matches('0');
                    let sig = if trimmed.is_empty() { "0" } else { trimmed };
                    let bytes = sig.as_bytes();
                    let len = bytes.len().min(36);
                    let exp = -(frac as i16);
                    mem.write_u16(d_ptr + 2, exp as u16);
                    mem.write_u8(d_ptr + 4, len as u8);
                    let _ = mem.write_slice(d_ptr + 5, &bytes[..len]);
                } else {
                    // FLOATDECIMAL: `digits` total significant digits (cap at 16 for IEEE f64)
                    let prec = (digits.clamp(1, 16) as usize).saturating_sub(1);
                    let s = format!("{:.*e}", prec, x.abs());
                    let mut parts = s.split('e');
                    let mant = parts.next().unwrap_or("0").replace('.', "");
                    let exp_base: i32 = parts.next().and_then(|e| e.parse().ok()).unwrap_or(0);
                    let exp = (exp_base - (mant.len() as i32 - 1)) as i16;
                    let bytes = mant.as_bytes();
                    let len = bytes.len().min(36);
                    mem.write_u16(d_ptr + 2, exp as u16);
                    mem.write_u8(d_ptr + 4, len as u8);
                    let _ = mem.write_slice(d_ptr + 5, &bytes[..len]);
                }
            }
            Ok(())
        }
        "GetCurrentProcess" => {
            // OSErr GetCurrentProcess(ProcessSerialNumber *PSN)
            let psn = cpu.r[3];
            if psn != 0 {
                mem.write_u32(psn, 0);
                mem.write_u32(psn.wrapping_add(4), 2);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
