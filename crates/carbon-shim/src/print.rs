use std::collections::HashMap;

use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::host::{PrintJob, PrintedPage};
use crate::qd::{fill_rect_in_port, MacRect, QuickDrawState};
use crate::CarbonShim;

/// Classic Carbon Printing Manager orientations (`PMOrientation`).
const PM_PORTRAIT: u16 = 1;
const PM_LANDSCAPE: u16 = 2;
const PM_REVERSE_LANDSCAPE: u16 = 4;

/// Magic tags used when flattening/unflattening `PMPageFormat` and `PMPrintSettings`.
const MAGIC_PAGE_FORMAT: u32 = 0x504D_5046; // 'PMPF'
const MAGIC_PRINT_SETTINGS: u32 = 0x504D_5053; // 'PMPS'

#[derive(Debug, Clone)]
struct PageFormatData {
    orientation: u16,
}

impl Default for PageFormatData {
    fn default() -> Self {
        Self {
            orientation: PM_PORTRAIT,
        }
    }
}

impl PageFormatData {
    fn is_landscape(&self) -> bool {
        self.orientation == PM_LANDSCAPE || self.orientation == PM_REVERSE_LANDSCAPE
    }

    /// Logical page size in QuickDraw points.
    ///
    /// Landscape returns 800x600 so SpongeBob Typing's 800x600 story/certificate graphics
    /// copy 1:1 with zero nearest-neighbor downscaling, and macOS CoreGraphics scales the
    /// crisp page onto US Letter / A4 automatically.
    /// Portrait returns 576x756 (standard 72 dpi US Letter printable area, 8.0" x 10.5").
    fn page_dimensions(&self) -> (i16, i16) {
        if self.is_landscape() {
            (800, 600)
        } else {
            (576, 756)
        }
    }
}

#[derive(Debug, Clone)]
struct PrintSettingsData {
    copies: u32,
    first_page: u32,
    last_page: u32,
}

impl Default for PrintSettingsData {
    fn default() -> Self {
        Self {
            copies: 1,
            first_page: 1,
            last_page: 9999,
        }
    }
}

#[derive(Debug, Clone)]
struct PrintContextData {
    orientation: u16,
    width: i16,
    height: i16,
    print_port: u32,
    saved_port: u32,
    in_page: bool,
    pages: Vec<PrintedPage>,
}

pub struct PrintState {
    next_id: u32,
    last_error: i32,
    page_formats: HashMap<u32, PageFormatData>,
    print_settings: HashMap<u32, PrintSettingsData>,
    contexts: HashMap<u32, PrintContextData>,
}

impl Default for PrintState {
    fn default() -> Self {
        Self {
            next_id: 1,
            last_error: 0,
            page_formats: HashMap::new(),
            print_settings: HashMap::new(),
            contexts: HashMap::new(),
        }
    }
}

impl PrintState {
    fn alloc_id(&mut self, tag: u32) -> u32 {
        let id = tag | (self.next_id & 0x0000_FFFF);
        self.next_id = self.next_id.wrapping_add(1).max(1);
        id
    }
}

fn write_f64_be(mem: &mut GuestMemory, addr: u32, val: f64) {
    let bytes = val.to_be_bytes();
    let _ = mem.write_slice(addr, &bytes);
}

fn read_f64_be(mem: &GuestMemory, addr: u32) -> f64 {
    if let Ok(slice) = mem.read_slice(addr, 8) {
        let mut arr = [0u8; 8];
        arr.copy_from_slice(slice);
        f64::from_be_bytes(arr)
    } else {
        0.0
    }
}

fn write_pm_rect(mem: &mut GuestMemory, addr: u32, top: f64, left: f64, bottom: f64, right: f64) {
    if addr == 0 {
        return;
    }
    write_f64_be(mem, addr, top);
    write_f64_be(mem, addr + 8, left);
    write_f64_be(mem, addr + 16, bottom);
    write_f64_be(mem, addr + 24, right);
}

fn capture_port_rgba(shim: &CarbonShim, mem: &GuestMemory, port_ptr: u32, landscape: bool) -> Option<PrintedPage> {
    let port = shim.qd.ports.get(&port_ptr)?;
    let w = port.bounds.width().max(1) as usize;
    let h = port.bounds.height().max(1) as usize;
    let rb = port.row_bytes as usize;
    let raw = mem.read_slice(port.fb_ptr, rb * h).ok()?;

    let mut rgba = vec![255u8; w * h * 4];
    match port.depth {
        32 => {
            for y in 0..h {
                let row = &raw[y * rb..y * rb + w * 4];
                let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    // Big-endian ARGB8888 -> RGBA8 (force alpha 255 on opaque white paper)
                    dst[x * 4] = row[x * 4 + 1];
                    dst[x * 4 + 1] = row[x * 4 + 2];
                    dst[x * 4 + 2] = row[x * 4 + 3];
                    dst[x * 4 + 3] = 255;
                }
            }
        }
        16 => {
            for y in 0..h {
                let row = &raw[y * rb..y * rb + w * 2];
                let dst = &mut rgba[y * w * 4..(y + 1) * w * 4];
                for x in 0..w {
                    let p = u16::from_be_bytes([row[x * 2], row[x * 2 + 1]]);
                    dst[x * 4] = (((p >> 10) & 0x1F) * 255 / 31) as u8;
                    dst[x * 4 + 1] = (((p >> 5) & 0x1F) * 255 / 31) as u8;
                    dst[x * 4 + 2] = ((p & 0x1F) * 255 / 31) as u8;
                    dst[x * 4 + 3] = 255;
                }
            }
        }
        _ => {}
    }

    Some(PrintedPage {
        width: w as u32,
        height: h as u32,
        landscape,
        rgba,
    })
}

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        // --- Session lifecycle ---
        "PMBegin" | "PMEnd" => {
            shim.print.last_error = 0;
            cpu.r[3] = 0;
            Ok(())
        }
        "PMCreateSession" => {
            let out = cpu.r[3];
            let sid = shim.print.alloc_id(0x5053_0000);
            if out != 0 {
                mem.write_u32(out, sid);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMRelease" => {
            let obj = cpu.r[3];
            shim.print.page_formats.remove(&obj);
            shim.print.print_settings.remove(&obj);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMError" => {
            cpu.r[3] = shim.print.last_error as u32;
            Ok(())
        }
        "PMSetError" => {
            shim.print.last_error = cpu.r[3] as i32;
            cpu.r[3] = 0;
            Ok(())
        }

        // --- PageFormat ---
        "PMNewPageFormat" => {
            let out_ptr = cpu.r[3];
            let pf_id = shim.print.alloc_id(0x5046_0000);
            shim.print.page_formats.insert(pf_id, PageFormatData::default());
            if out_ptr != 0 {
                mem.write_u32(out_ptr, pf_id);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMDefaultPageFormat" => {
            let pf_id = cpu.r[3];
            shim.print.page_formats.insert(pf_id, PageFormatData::default());
            cpu.r[3] = 0;
            Ok(())
        }
        "PMValidatePageFormat" => {
            let pf_id = cpu.r[3];
            let changed_out = cpu.r[4];
            shim.print.page_formats.entry(pf_id).or_default();
            if changed_out != 0 {
                mem.write_u8(changed_out, 0); // false = valid without changes
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMDisposePageFormat" => {
            shim.print.page_formats.remove(&cpu.r[3]);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMCopyPageFormat" => {
            let src = cpu.r[3];
            let dst = cpu.r[4];
            let data = shim.print.page_formats.get(&src).cloned().unwrap_or_default();
            shim.print.page_formats.insert(dst, data);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMFlattenPageFormat" => {
            // OSStatus PMFlattenPageFormat(PMPageFormat pageFormat, Handle *flatFormat)
            let pf_id = cpu.r[3];
            let out_handle_ptr = cpu.r[4];
            let orientation = shim
                .print
                .page_formats
                .get(&pf_id)
                .map(|pf| pf.orientation)
                .unwrap_or(PM_PORTRAIT);
            let h = match mem.alloc_handle(16, true) {
                Ok(h) => h,
                Err(e) => return Some(Err(e.into())),
            };
            let p = mem.read_u32(h);
            mem.write_u32(p, MAGIC_PAGE_FORMAT);
            mem.write_u16(p + 4, orientation);
            if out_handle_ptr != 0 {
                mem.write_u32(out_handle_ptr, h);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMUnflattenPageFormat" => {
            // OSStatus PMUnflattenPageFormat(Handle flatFormat, PMPageFormat *pageFormat)
            let flat_h = cpu.r[3];
            let out_pf_ptr = cpu.r[4];
            let mut orientation = PM_PORTRAIT;
            if flat_h != 0 {
                let p = mem.read_u32(flat_h);
                if p != 0 && mem.read_u32(p) == MAGIC_PAGE_FORMAT {
                    let o = mem.read_u16(p + 4);
                    if (PM_PORTRAIT..=PM_REVERSE_LANDSCAPE).contains(&o) {
                        orientation = o;
                    }
                }
            }
            let pf_id = shim.print.alloc_id(0x5046_0000);
            shim.print
                .page_formats
                .insert(pf_id, PageFormatData { orientation });
            if out_pf_ptr != 0 {
                mem.write_u32(out_pf_ptr, pf_id);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMSetOrientation" => {
            // OSStatus PMSetOrientation(PMPageFormat pageFormat, PMOrientation orientation, Boolean lock)
            let pf_id = cpu.r[3];
            let orientation = (cpu.r[4] & 0xFFFF) as u16;
            let pf = shim.print.page_formats.entry(pf_id).or_default();
            pf.orientation = if (PM_PORTRAIT..=PM_REVERSE_LANDSCAPE).contains(&orientation) {
                orientation
            } else {
                PM_PORTRAIT
            };
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetOrientation" => {
            let pf_id = cpu.r[3];
            let out_ptr = cpu.r[4];
            let o = shim
                .print
                .page_formats
                .get(&pf_id)
                .map(|pf| pf.orientation)
                .unwrap_or(PM_PORTRAIT);
            if out_ptr != 0 {
                mem.write_u16(out_ptr, o);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetAdjustedPageRect" | "PMGetUnadjustedPageRect" => {
            let pf_id = cpu.r[3];
            let rect_ptr = cpu.r[4];
            let (w, h) = shim
                .print
                .page_formats
                .get(&pf_id)
                .cloned()
                .unwrap_or_default()
                .page_dimensions();
            write_pm_rect(mem, rect_ptr, 0.0, 0.0, h as f64, w as f64);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetAdjustedPaperRect" | "PMGetUnadjustedPaperRect" => {
            let pf_id = cpu.r[3];
            let rect_ptr = cpu.r[4];
            let (w, h) = shim
                .print
                .page_formats
                .get(&pf_id)
                .cloned()
                .unwrap_or_default()
                .page_dimensions();
            // Paper rect includes a small 18pt margin around the page rect
            write_pm_rect(mem, rect_ptr, -18.0, -18.0, (h as f64) + 18.0, (w as f64) + 18.0);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMPageSetupDialog" => {
            // OSStatus PMPageSetupDialog(PMPageFormat pageFormat, Boolean *accepted)
            let accepted_ptr = cpu.r[4];
            if accepted_ptr != 0 {
                mem.write_u8(accepted_ptr, 1);
            }
            cpu.r[3] = 0;
            Ok(())
        }

        // --- PrintSettings ---
        "PMNewPrintSettings" => {
            let out_ptr = cpu.r[3];
            let ps_id = shim.print.alloc_id(0x5054_0000);
            shim.print.print_settings.insert(ps_id, PrintSettingsData::default());
            if out_ptr != 0 {
                mem.write_u32(out_ptr, ps_id);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMDefaultPrintSettings" => {
            let ps_id = cpu.r[3];
            shim.print.print_settings.insert(ps_id, PrintSettingsData::default());
            cpu.r[3] = 0;
            Ok(())
        }
        "PMValidatePrintSettings" => {
            let ps_id = cpu.r[3];
            let changed_out = cpu.r[4];
            shim.print.print_settings.entry(ps_id).or_default();
            if changed_out != 0 {
                mem.write_u8(changed_out, 0);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMDisposePrintSettings" => {
            shim.print.print_settings.remove(&cpu.r[3]);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMCopyPrintSettings" => {
            let src = cpu.r[3];
            let dst = cpu.r[4];
            let data = shim.print.print_settings.get(&src).cloned().unwrap_or_default();
            shim.print.print_settings.insert(dst, data);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMFlattenPrintSettings" => {
            // OSStatus PMFlattenPrintSettings(PMPrintSettings printSettings, Handle *flatSettings)
            let ps_id = cpu.r[3];
            let out_handle_ptr = cpu.r[4];
            let ps = shim
                .print
                .print_settings
                .get(&ps_id)
                .cloned()
                .unwrap_or_default();
            let h = match mem.alloc_handle(16, true) {
                Ok(h) => h,
                Err(e) => return Some(Err(e.into())),
            };
            let p = mem.read_u32(h);
            mem.write_u32(p, MAGIC_PRINT_SETTINGS);
            mem.write_u32(p + 4, ps.copies);
            mem.write_u32(p + 8, ps.first_page);
            mem.write_u32(p + 12, ps.last_page);
            if out_handle_ptr != 0 {
                mem.write_u32(out_handle_ptr, h);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMUnflattenPrintSettings" => {
            let flat_h = cpu.r[3];
            let out_ps_ptr = cpu.r[4];
            let mut ps = PrintSettingsData::default();
            if flat_h != 0 {
                let p = mem.read_u32(flat_h);
                if p != 0 && mem.read_u32(p) == MAGIC_PRINT_SETTINGS {
                    ps.copies = mem.read_u32(p + 4).max(1);
                    ps.first_page = mem.read_u32(p + 8).max(1);
                    ps.last_page = mem.read_u32(p + 12).max(ps.first_page);
                }
            }
            let ps_id = shim.print.alloc_id(0x5054_0000);
            shim.print.print_settings.insert(ps_id, ps);
            if out_ps_ptr != 0 {
                mem.write_u32(out_ps_ptr, ps_id);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetCopies" => {
            let ps_id = cpu.r[3];
            let out_ptr = cpu.r[4];
            let copies = shim
                .print
                .print_settings
                .get(&ps_id)
                .map(|ps| ps.copies)
                .unwrap_or(1);
            if out_ptr != 0 {
                mem.write_u32(out_ptr, copies);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMSetCopies" => {
            let ps_id = cpu.r[3];
            let copies = cpu.r[4].max(1);
            shim.print.print_settings.entry(ps_id).or_default().copies = copies;
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetFirstPage" => {
            let ps_id = cpu.r[3];
            let out_ptr = cpu.r[4];
            let first = shim
                .print
                .print_settings
                .get(&ps_id)
                .map(|ps| ps.first_page)
                .unwrap_or(1);
            if out_ptr != 0 {
                mem.write_u32(out_ptr, first);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetLastPage" => {
            let ps_id = cpu.r[3];
            let out_ptr = cpu.r[4];
            let last = shim
                .print
                .print_settings
                .get(&ps_id)
                .map(|ps| ps.last_page)
                .unwrap_or(9999);
            if out_ptr != 0 {
                mem.write_u32(out_ptr, last);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMSetPageRange" => {
            let ps_id = cpu.r[3];
            let ps = shim.print.print_settings.entry(ps_id).or_default();
            ps.first_page = cpu.r[4].max(1);
            ps.last_page = cpu.r[5].max(ps.first_page);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMPrintDialog" => {
            // OSStatus PMPrintDialog(PMPrintSettings printSettings, PMPageFormat pageFormat, Boolean *accepted)
            // Always accept so SPT proceeds to render the page(s), and then present the real native
            // macOS NSPrintOperation dialog with a live preview (where the user can Print, Save PDF, or Cancel).
            let accepted_ptr = cpu.r[5];
            if accepted_ptr != 0 {
                mem.write_u8(accepted_ptr, 1);
            }
            eprintln!("  [Print] PMPrintDialog -> accepted (will open native macOS Print dialog after rendering)");
            cpu.r[3] = 0;
            Ok(())
        }

        // --- Document & Page Rendering ---
        "PMBeginDocument" => {
            // OSStatus PMBeginDocument(PMPrintSettings printSettings, PMPageFormat pageFormat, PMPrintContext *printContext)
            let _ps_id = cpu.r[3];
            let pf_id = cpu.r[4];
            let ctx_out = cpu.r[5];
            let pf = shim
                .print
                .page_formats
                .get(&pf_id)
                .cloned()
                .unwrap_or_default();
            let (width, height) = pf.page_dimensions();
            let ctx_id = shim.print.alloc_id(0x5043_0000);
            shim.print.contexts.insert(
                ctx_id,
                PrintContextData {
                    orientation: pf.orientation,
                    width,
                    height,
                    print_port: 0,
                    saved_port: shim.qd.cur_port,
                    in_page: false,
                    pages: Vec::new(),
                },
            );
            if ctx_out != 0 {
                mem.write_u32(ctx_out, ctx_id);
            }
            eprintln!(
                "  [Print] PMBeginDocument(ctx=0x{ctx_id:08x}, {}x{}, landscape={})",
                width,
                height,
                pf.is_landscape()
            );
            cpu.r[3] = 0;
            Ok(())
        }
        "PMBeginPage" => {
            // OSStatus PMBeginPage(PMPrintContext printContext, const PMRect *pageFrame)
            let ctx_id = cpu.r[3];
            let frame_ptr = cpu.r[4];
            let Some(mut ctx) = shim.print.contexts.get(&ctx_id).cloned() else {
                cpu.r[3] = (-30870i32) as u32; // kPMInvalidParameter
                return Some(Ok(()));
            };

            // Honor an explicit pageFrame if provided and sensible; otherwise use PageFormat size.
            if frame_ptr != 0 {
                let top = read_f64_be(mem, frame_ptr);
                let left = read_f64_be(mem, frame_ptr + 8);
                let bottom = read_f64_be(mem, frame_ptr + 16);
                let right = read_f64_be(mem, frame_ptr + 24);
                let fw = (right - left).round() as i32;
                let fh = (bottom - top).round() as i32;
                if (64..=2400).contains(&fw) && (64..=2400).contains(&fh) {
                    if ctx.print_port != 0 && (ctx.width != fw as i16 || ctx.height != fh as i16) {
                        shim.qd.dispose_port(mem, ctx.print_port);
                        ctx.print_port = 0;
                    }
                    ctx.width = fw as i16;
                    ctx.height = fh as i16;
                }
            }

            let bounds = MacRect {
                top: 0,
                left: 0,
                bottom: ctx.height,
                right: ctx.width,
            };

            if ctx.print_port == 0 {
                let port_ptr = match shim.qd.create_port(
                    mem,
                    bounds,
                    32, // 32-bit ARGB8888 for crisp full-color & antialiased text output
                    None,
                    0,
                    false,
                    "PrintPage".to_string(),
                    false,
                    0,
                    0,
                ) {
                    Ok(p) => p,
                    Err(e) => return Some(Err(e)),
                };
                ctx.print_port = port_ptr;
            }

            ctx.saved_port = shim.qd.cur_port;
            ctx.in_page = true;
            let print_port = ctx.print_port;

            // Reset port state and clear paper to crisp white.
            if let Some(p) = shim.qd.ports.get_mut(&print_port) {
                p.fg_rgb = (0, 0, 0);
                p.bg_rgb = (0xFFFF, 0xFFFF, 0xFFFF);
                p.pen_h = 0;
                p.pen_v = 0;
                p.pen_w = 1;
                p.pen_h_sz = 1;
                p.tx_font = 0;
                p.tx_face = 0;
                p.tx_size = 12;
                let clip_rgn = p.clip_rgn;
                let vis_rgn = p.vis_rgn;
                let port_clone = p.clone();
                QuickDrawState::set_region_bbox(mem, clip_rgn, bounds);
                QuickDrawState::set_region_bbox(mem, vis_rgn, bounds);
                fill_rect_in_port(&port_clone, mem, bounds, (0xFFFF, 0xFFFF, 0xFFFF));
            }

            // Classic PMBeginPage automatically activates the print GrafPort.
            shim.qd.cur_port = print_port;
            shim.print.contexts.insert(ctx_id, ctx);
            cpu.r[3] = 0;
            Ok(())
        }
        "PMGetGrafPtr" => {
            // OSStatus PMGetGrafPtr(PMPrintContext printContext, GrafPtr *grafPort)
            let ctx_id = cpu.r[3];
            let port_out = cpu.r[4];
            let print_port = shim
                .print
                .contexts
                .get(&ctx_id)
                .map(|c| c.print_port)
                .unwrap_or(0);
            if port_out != 0 {
                mem.write_u32(port_out, print_port);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMEndPage" => {
            // OSStatus PMEndPage(PMPrintContext printContext)
            let ctx_id = cpu.r[3];
            if let Some(mut ctx) = shim.print.contexts.get(&ctx_id).cloned() {
                if ctx.in_page && ctx.print_port != 0 {
                    let landscape = ctx.orientation == PM_LANDSCAPE
                        || ctx.orientation == PM_REVERSE_LANDSCAPE
                        || ctx.width > ctx.height;
                    if let Some(page) = capture_port_rgba(shim, mem, ctx.print_port, landscape) {
                        eprintln!(
                            "  [Print] PMEndPage captured page #{} ({}x{}, landscape={})",
                            ctx.pages.len() + 1,
                            page.width,
                            page.height,
                            page.landscape
                        );
                        ctx.pages.push(page);
                    }
                    ctx.in_page = false;
                    shim.qd.cur_port = ctx.saved_port;
                }
                shim.print.contexts.insert(ctx_id, ctx);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "PMEndDocument" => {
            // OSStatus PMEndDocument(PMPrintContext printContext)
            let ctx_id = cpu.r[3];
            if let Some(ctx) = shim.print.contexts.remove(&ctx_id) {
                if ctx.print_port != 0 {
                    if shim.qd.cur_port == ctx.print_port {
                        shim.qd.cur_port = ctx.saved_port;
                    }
                    shim.qd.dispose_port(mem, ctx.print_port);
                }
                if !ctx.pages.is_empty() {
                    let page_count = ctx.pages.len();
                    let job = PrintJob {
                        title: "SpongeBob SquarePants Typing".to_string(),
                        pages: ctx.pages,
                    };
                    let delivered = shim.host.submit_print_job(job);
                    eprintln!(
                        "  [Print] PMEndDocument submitted {page_count} page(s) to macOS print host (delivered={delivered})"
                    );
                }
            }
            cpu.r[3] = 0;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}

#[cfg(test)]
mod tests {
    use std::sync::{Arc, Mutex};

    use pef::ResourceFork;
    use ppc_runtime::{CpuState, GuestMemory, ImportHandler};

    use crate::{CarbonShim, HostBridge, PrintJob};

    fn make_test_shim(captured: Arc<Mutex<Vec<PrintJob>>>) -> (CarbonShim, CpuState, GuestMemory) {
        let host = HostBridge::new();
        host.set_print_callback(move |job| {
            captured.lock().unwrap().push(job);
        });
        let tmp = std::env::temp_dir().join("spt-print-test");
        let mut shim = CarbonShim::with_host(
            ResourceFork::default(),
            tmp.clone(),
            tmp,
            host,
        );
        shim.log_all_calls = false;
        let cpu = CpuState::default();
        let mem = GuestMemory::new_test();
        (shim, cpu, mem)
    }

    fn call(
        shim: &mut CarbonShim,
        sym: &str,
        args: &[u32],
        cpu: &mut CpuState,
        mem: &mut GuestMemory,
    ) -> u32 {
        for (i, &v) in args.iter().enumerate() {
            cpu.r[3 + i] = v;
        }
        shim.call_import(0, "CarbonLib", sym, cpu, mem).unwrap();
        cpu.r[3]
    }

    #[test]
    fn landscape_print_job_captures_drawn_pixels() {
        let captured = Arc::new(Mutex::new(Vec::<PrintJob>::new()));
        let (mut shim, mut cpu, mut mem) = make_test_shim(captured.clone());

        let scratch = mem.alloc_ptr(256, true).unwrap();
        let pf_out = scratch;
        let ps_out = scratch + 4;
        let ctx_out = scratch + 8;
        let port_out = scratch + 12;
        let accepted_out = scratch + 16;
        let pm_rect = scratch + 32;
        let rect = scratch + 64;
        let rgb = scratch + 80;

        assert_eq!(call(&mut shim, "PMBegin", &[], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMNewPageFormat", &[pf_out], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMNewPrintSettings", &[ps_out], &mut cpu, &mut mem), 0);
        let pf = mem.read_u32(pf_out);
        let ps = mem.read_u32(ps_out);
        assert_ne!(pf, 0);
        assert_ne!(ps, 0);

        assert_eq!(call(&mut shim, "PMDefaultPageFormat", &[pf], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMDefaultPrintSettings", &[ps], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMSetOrientation", &[pf, 2, 0], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMPrintDialog", &[ps, pf, accepted_out], &mut cpu, &mut mem), 0);
        assert_eq!(mem.read_u8(accepted_out), 1);

        assert_eq!(call(&mut shim, "PMGetAdjustedPageRect", &[pf, pm_rect], &mut cpu, &mut mem), 0);
        let bottom = super::read_f64_be(&mem, pm_rect + 16);
        let right = super::read_f64_be(&mem, pm_rect + 24);
        assert_eq!((right, bottom), (800.0, 600.0));

        assert_eq!(call(&mut shim, "PMBeginDocument", &[ps, pf, ctx_out], &mut cpu, &mut mem), 0);
        let ctx = mem.read_u32(ctx_out);
        assert_eq!(call(&mut shim, "PMBeginPage", &[ctx, pm_rect], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMGetGrafPtr", &[ctx, port_out], &mut cpu, &mut mem), 0);
        let print_port = mem.read_u32(port_out);
        assert_ne!(print_port, 0);
        assert_eq!(shim.qd.cur_port, print_port);

        // Paint a blue rectangle at (10, 20)..(110, 80) on white paper
        mem.write_u16(rgb, 0x0000);
        mem.write_u16(rgb + 2, 0x4000);
        mem.write_u16(rgb + 4, 0xFFFF);
        call(&mut shim, "RGBForeColor", &[rgb], &mut cpu, &mut mem);
        mem.write_u16(rect, 20);
        mem.write_u16(rect + 2, 10);
        mem.write_u16(rect + 4, 80);
        mem.write_u16(rect + 6, 110);
        call(&mut shim, "PaintRect", &[rect], &mut cpu, &mut mem);

        assert_eq!(call(&mut shim, "PMEndPage", &[ctx], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMEndDocument", &[ctx], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMDisposePageFormat", &[pf], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMDisposePrintSettings", &[ps], &mut cpu, &mut mem), 0);
        assert_eq!(call(&mut shim, "PMEnd", &[], &mut cpu, &mut mem), 0);

        let jobs = captured.lock().unwrap();
        assert_eq!(jobs.len(), 1);
        assert_eq!(jobs[0].pages.len(), 1);
        let page = &jobs[0].pages[0];
        assert_eq!((page.width, page.height), (800, 600));
        assert!(page.landscape);

        // Corner (0, 0) should be pure white paper
        assert_eq!(&page.rgba[0..4], &[255, 255, 255, 255]);
        // Inside painted rect (50, 50) should be blue (0, 64, 255, 255)
        let idx = (50 * 800 + 50) * 4;
        assert_eq!(&page.rgba[idx..idx + 4], &[0, 64, 255, 255]);
    }
}
