use std::collections::HashMap;
use std::time::{Duration, Instant};

use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::font::FontCache;
use crate::host::convert_rgb555_to_xrgb;
use crate::CarbonShim;

pub const SCREEN_WIDTH: i16 = 800;
pub const SCREEN_HEIGHT: i16 = 600;
pub const SCREEN_DEPTH: i16 = 16;

#[derive(Debug, Clone, Copy, Default)]
pub struct MacRect {
    pub top: i16,
    pub left: i16,
    pub bottom: i16,
    pub right: i16,
}

impl MacRect {
    pub fn read(mem: &GuestMemory, addr: u32) -> Self {
        if addr == 0 {
            return Self::default();
        }
        Self {
            top: mem.read_i16(addr),
            left: mem.read_i16(addr.wrapping_add(2)),
            bottom: mem.read_i16(addr.wrapping_add(4)),
            right: mem.read_i16(addr.wrapping_add(6)),
        }
    }

    pub fn write(&self, mem: &mut GuestMemory, addr: u32) {
        if addr == 0 {
            return;
        }
        mem.write_u16(addr, self.top as u16);
        mem.write_u16(addr.wrapping_add(2), self.left as u16);
        mem.write_u16(addr.wrapping_add(4), self.bottom as u16);
        mem.write_u16(addr.wrapping_add(6), self.right as u16);
    }

    pub fn width(&self) -> i32 {
        (self.right as i32 - self.left as i32).max(0)
    }

    pub fn height(&self) -> i32 {
        (self.bottom as i32 - self.top as i32).max(0)
    }

    pub fn is_empty(&self) -> bool {
        self.right <= self.left || self.bottom <= self.top
    }

    pub fn intersect(&self, other: &Self) -> Self {
        let top = self.top.max(other.top);
        let left = self.left.max(other.left);
        let bottom = self.bottom.min(other.bottom);
        let right = self.right.min(other.right);
        if bottom <= top || right <= left {
            Self::default()
        } else {
            Self {
                top,
                left,
                bottom,
                right,
            }
        }
    }

    pub fn union(&self, other: &Self) -> Self {
        if self.is_empty() {
            return *other;
        }
        if other.is_empty() {
            return *self;
        }
        Self {
            top: self.top.min(other.top),
            left: self.left.min(other.left),
            bottom: self.bottom.max(other.bottom),
            right: self.right.max(other.right),
        }
    }
}

#[derive(Debug, Clone)]
pub struct PortInfo {
    pub port_ptr: u32,
    pub pixmap_handle: u32,
    pub ctab_handle: u32,
    pub fb_ptr: u32,
    pub owns_fb: bool,
    pub row_bytes: u16,
    pub depth: i16,
    pub bounds: MacRect,
    pub global_origin: (i16, i16),
    pub clip_rgn: u32,
    pub vis_rgn: u32,
    pub fg_rgb: (u16, u16, u16),
    pub bg_rgb: (u16, u16, u16),
    pub pen_h: i16,
    pub pen_v: i16,
    pub pen_w: i16,
    pub pen_h_sz: i16,
    pub tx_font: i16,
    pub tx_face: u8,
    pub tx_size: i16,
    pub is_window: bool,
    pub visible: bool,
    pub title: String,
    pub refcon: u32,
    pub variant: i16,
    pub palette: u32,
}

#[derive(Debug, Clone)]
pub struct PaletteInfo {
    pub handle: u32,
    pub entries: Vec<(u16, u16, u16)>,
}

pub struct QuickDrawState {
    pub main_gdevice: u32,
    pub main_pixmap: u32,
    pub screen_fb_ptr: u32,
    pub gray_rgn: u32,
    pub cur_port: u32,
    pub cur_gdevice: u32,
    pub front_window: u32,
    pub ports: HashMap<u32, PortInfo>,
    pub palettes: HashMap<u32, PaletteInfo>,
    pub open_rgn_bbox: Option<MacRect>,
    pub ct_seed: u32,
    pub menu_bar_visible: bool,
    pub fonts: FontCache,
    pub screen_dirty: bool,
    pub screen_dirty_y0: usize,
    pub screen_dirty_y1: usize,
    pub staging_xrgb: Vec<u32>,
    pub last_present: Instant,
    pub last_present_mouse: (i16, i16),
    pub force_present_next: bool,
    pub flush_count: usize,
    pub draw_count: usize,
}

impl Default for QuickDrawState {
    fn default() -> Self {
        Self {
            main_gdevice: 0,
            main_pixmap: 0,
            screen_fb_ptr: 0,
            gray_rgn: 0,
            cur_port: 0,
            cur_gdevice: 0,
            front_window: 0,
            ports: HashMap::new(),
            palettes: HashMap::new(),
            open_rgn_bbox: None,
            ct_seed: 1024,
            menu_bar_visible: true,
            fonts: FontCache::default(),
            screen_dirty: true,
            screen_dirty_y0: 0,
            screen_dirty_y1: SCREEN_HEIGHT as usize,
            staging_xrgb: vec![0u32; (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize)],
            last_present: Instant::now() - Duration::from_secs(1),
            last_present_mouse: (-1, -1),
            force_present_next: false,
            flush_count: 0,
            draw_count: 0,
        }
    }
}

impl QuickDrawState {
    /// Push the dirty horizontal band of the guest screen framebuffer to `HostBridge`.
    pub fn flush_dirty_to_host(&mut self, mem: &GuestMemory, host: &crate::host::HostBridge) {
        if self.screen_fb_ptr == 0 || !self.screen_dirty {
            return;
        }
        let sw = SCREEN_WIDTH as usize;
        let sh = SCREEN_HEIGHT as usize;
        let y0 = self.screen_dirty_y0.min(sh);
        let y1 = self.screen_dirty_y1.min(sh);
        if y1 <= y0 {
            self.screen_dirty = false;
            return;
        }
        let row_bytes = sw * 2;
        let src_addr = self.screen_fb_ptr + (y0 * row_bytes) as u32;
        let byte_len = (y1 - y0) * row_bytes;
        if let Ok(raw) = mem.read_slice(src_addr, byte_len) {
            convert_rgb555_to_xrgb(raw, &mut self.staging_xrgb[y0 * sw..y1 * sw]);
            host.present_xrgb_rows(&self.staging_xrgb, y0, y1);
            self.screen_dirty = false;
            self.screen_dirty_y0 = sh;
            self.screen_dirty_y1 = 0;
            self.last_present = Instant::now();
            self.last_present_mouse = host.mouse_pos();
            self.force_present_next = false;
        }
    }

    pub fn mark_screen_dirty_all(&mut self) {
        self.screen_dirty = true;
        self.screen_dirty_y0 = 0;
        self.screen_dirty_y1 = SCREEN_HEIGHT as usize;
    }

    pub fn mark_screen_dirty_rect(&mut self, r: MacRect) {
        let y0 = (r.top as i32).clamp(0, SCREEN_HEIGHT as i32) as usize;
        let y1 = (r.bottom as i32).clamp(0, SCREEN_HEIGHT as i32) as usize;
        if y1 > y0 {
            self.screen_dirty = true;
            self.screen_dirty_y0 = self.screen_dirty_y0.min(y0);
            self.screen_dirty_y1 = self.screen_dirty_y1.max(y1);
        }
    }

    pub fn alloc_region(mem: &mut GuestMemory, bbox: MacRect) -> Result<u32, RuntimeError> {
        let h = mem.alloc_handle(10, true)?;
        let p = mem.read_u32(h);
        mem.write_u16(p, 10); // rgnSize = 10 (rectangular region)
        bbox.write(mem, p + 2);
        Ok(h)
    }

    pub fn region_bbox(mem: &GuestMemory, rgn: u32) -> MacRect {
        if rgn == 0 {
            return MacRect::default();
        }
        let p = mem.read_u32(rgn);
        if p == 0 {
            return MacRect::default();
        }
        MacRect::read(mem, p + 2)
    }

    pub fn set_region_bbox(mem: &mut GuestMemory, rgn: u32, bbox: MacRect) {
        if rgn == 0 {
            return;
        }
        let p = mem.read_u32(rgn);
        if p != 0 {
            mem.write_u16(p, 10);
            bbox.write(mem, p + 2);
        }
    }

    pub fn ensure_gray_rgn(&mut self, mem: &mut GuestMemory) -> Result<u32, RuntimeError> {
        if self.gray_rgn == 0 {
            let screen = MacRect {
                top: 0,
                left: 0,
                bottom: SCREEN_HEIGHT,
                right: SCREEN_WIDTH,
            };
            self.gray_rgn = Self::alloc_region(mem, screen)?;
        }
        Ok(self.gray_rgn)
    }

    pub fn ensure_main_gdevice(&mut self, mem: &mut GuestMemory) -> Result<u32, RuntimeError> {
        if self.main_gdevice != 0 {
            return Ok(self.main_gdevice);
        }

        let row_bytes: u16 = (SCREEN_WIDTH as u16) * ((SCREEN_DEPTH as u16) / 8);
        let fb_ptr = mem.alloc_ptr((row_bytes as usize) * (SCREEN_HEIGHT as usize), true)?;

        // Default 256-entry ColorTable handle (8-byte header + 256 * 8-byte ColorSpec)
        let ctab_h = mem.alloc_handle(8 + 256 * 8, true)?;
        let ct = mem.read_u32(ctab_h);
        mem.write_u32(ct, self.ct_seed);
        mem.write_u16(ct + 4, 0x8000); // ctFlags
        mem.write_u16(ct + 6, 255); // ctSize (count - 1)

        let pmap_h = Self::alloc_pixmap(
            mem,
            fb_ptr,
            row_bytes,
            SCREEN_DEPTH,
            MacRect {
                top: 0,
                left: 0,
                bottom: SCREEN_HEIGHT,
                right: SCREEN_WIDTH,
            },
            ctab_h,
        )?;

        let gd_h = mem.alloc_handle(62, true)?;
        let gd = mem.read_u32(gd_h);
        mem.write_u16(gd + 4, 2); // gdType = directType
        mem.write_u16(gd + 20, 0xA801); // screenActive | screenDevice | mainScreen | color
        mem.write_u32(gd + 22, pmap_h); // gdPMap
        mem.write_u32(gd + 30, 0); // gdNextGD
        MacRect {
            top: 0,
            left: 0,
            bottom: SCREEN_HEIGHT,
            right: SCREEN_WIDTH,
        }
        .write(mem, gd + 34);
        mem.write_u32(gd + 42, 128); // gdMode

        self.main_gdevice = gd_h;
        self.main_pixmap = pmap_h;
        self.screen_fb_ptr = fb_ptr;
        if self.cur_gdevice == 0 {
            self.cur_gdevice = gd_h;
        }
        Ok(gd_h)
    }

    fn alloc_pixmap(
        mem: &mut GuestMemory,
        fb_ptr: u32,
        row_bytes: u16,
        depth: i16,
        bounds: MacRect,
        ctab_h: u32,
    ) -> Result<u32, RuntimeError> {
        let pmap_h = mem.alloc_handle(50, true)?;
        let pm = mem.read_u32(pmap_h);
        mem.write_u32(pm, fb_ptr);
        mem.write_u16(pm + 4, 0x8000 | (row_bytes & 0x3FFF));
        bounds.write(mem, pm + 6);
        mem.write_u32(pm + 22, 0x0048_0000); // 72 dpi
        mem.write_u32(pm + 26, 0x0048_0000);
        let (pixel_type, cmp_count, cmp_size): (u16, u16, u16) = match depth {
            32 => (16, 3, 8),
            16 => (16, 3, 5),
            _ => (0, 1, depth.max(1) as u16),
        };
        mem.write_u16(pm + 30, pixel_type);
        mem.write_u16(pm + 32, depth as u16);
        mem.write_u16(pm + 34, cmp_count);
        mem.write_u16(pm + 36, cmp_size);
        mem.write_u32(pm + 38, depth as u32);
        mem.write_u32(pm + 42, ctab_h);
        Ok(pmap_h)
    }

    #[allow(clippy::too_many_arguments)]
    pub fn create_port(
        &mut self,
        mem: &mut GuestMemory,
        bounds: MacRect,
        depth: i16,
        existing_fb: Option<(u32, u16)>,
        ctab_h: u32,
        is_window: bool,
        title: String,
        visible: bool,
        variant: i16,
        refcon: u32,
    ) -> Result<u32, RuntimeError> {
        self.ensure_main_gdevice(mem)?;
        let depth = if depth <= 0 { SCREEN_DEPTH } else { depth };
        let w = bounds.width().max(1) as usize;
        let h = bounds.height().max(1) as usize;

        let (fb_ptr, row_bytes, owns_fb) = if let Some((ptr, rb)) = existing_fb {
            (ptr, rb, false)
        } else if is_window && w == SCREEN_WIDTH as usize && h == SCREEN_HEIGHT as usize && depth == SCREEN_DEPTH {
            // Back the primary 800x600 game window directly with the screen framebuffer!
            (self.screen_fb_ptr, (SCREEN_WIDTH as u16) * 2, false)
        } else {
            let bpp_bits = depth as usize;
            let rb = (((w * bpp_bits + 31) / 32) * 4) as u16;
            let ptr = mem.alloc_ptr((rb as usize) * h, true)?;
            (ptr, rb, true)
        };

        // Classic QuickDraw NewGWorld always makes its own private copy of cTable because
        // callers routinely DisposeHandle(cTable) immediately after NewGWorld returns!
        let ctab = if ctab_h != 0 {
            let src_p = mem.read_u32(ctab_h);
            let ct_size = if src_p != 0 {
                (mem.read_u16(src_p + 6) as usize).min(255)
            } else {
                255
            };
            let byte_len = 8 + (ct_size + 1) * 8;
            let cloned = mem.alloc_handle(byte_len, true)?;
            let dst_p = mem.read_u32(cloned);
            if src_p != 0 && dst_p != 0 {
                if let Ok(bytes) = mem.read_slice(src_p, byte_len).map(|s| s.to_vec()) {
                    let _ = mem.write_slice(dst_p, &bytes);
                }
            }
            cloned
        } else {
            let ct = mem.alloc_handle(8 + 256 * 8, true)?;
            let p = mem.read_u32(ct);
            self.ct_seed += 1;
            mem.write_u32(p, self.ct_seed);
            mem.write_u16(p + 4, 0);
            mem.write_u16(p + 6, 255);
            // Default Classic Mac 8-bit grayscale ramp: 0 = white, 255 = black.
            for i in 0u16..256 {
                let g = (255 - i) * 257;
                let e = p + 8 + (i as u32) * 8;
                mem.write_u16(e, i);
                mem.write_u16(e + 2, g);
                mem.write_u16(e + 4, g);
                mem.write_u16(e + 6, g);
            }
            ct
        };

        // For a window, local portRect starts at (0,0); for a GWorld, local portRect matches bounds.
        let local_bounds = if is_window {
            MacRect {
                top: 0,
                left: 0,
                bottom: bounds.height() as i16,
                right: bounds.width() as i16,
            }
        } else {
            bounds
        };

        let pmap_h = Self::alloc_pixmap(mem, fb_ptr, row_bytes, depth, local_bounds, ctab)?;
        let vis_rgn = Self::alloc_region(mem, local_bounds)?;
        let clip_rgn = Self::alloc_region(mem, local_bounds)?;

        // Allocate CGrafPort struct in guest RAM (128 bytes)
        let port_ptr = mem.alloc_ptr(128, true)?;
        mem.write_u32(port_ptr + 2, pmap_h); // portPixMap
        mem.write_u16(port_ptr + 6, 0xC000); // portVersion (Color GrafPort)
        local_bounds.write(mem, port_ptr + 16); // portRect
        mem.write_u32(port_ptr + 24, vis_rgn);
        mem.write_u32(port_ptr + 28, clip_rgn);
        mem.write_u16(port_ptr + 52, 1); // pnSize.v
        mem.write_u16(port_ptr + 54, 1); // pnSize.h
        mem.write_u16(port_ptr + 74, 12); // txSize

        let info = PortInfo {
            port_ptr,
            pixmap_handle: pmap_h,
            ctab_handle: ctab,
            fb_ptr,
            owns_fb,
            row_bytes,
            depth,
            bounds: local_bounds,
            global_origin: if is_window {
                (bounds.left, bounds.top)
            } else {
                (0, 0)
            },
            clip_rgn,
            vis_rgn,
            fg_rgb: (0, 0, 0),
            bg_rgb: (0xFFFF, 0xFFFF, 0xFFFF),
            pen_h: 0,
            pen_v: 0,
            pen_w: 1,
            pen_h_sz: 1,
            tx_font: 0,
            tx_face: 0,
            tx_size: 12,
            is_window,
            visible,
            title,
            refcon,
            variant,
            palette: 0,
        };
        self.ports.insert(port_ptr, info);
        if is_window {
            self.front_window = port_ptr;
            if self.cur_port == 0 {
                self.cur_port = port_ptr;
            }
        }
        Ok(port_ptr)
    }

    /// Dispose a port/window/GWorld and free its backing guest heap allocations.
    pub fn dispose_port(&mut self, mem: &mut GuestMemory, port_ptr: u32) {
        if let Some(p) = self.ports.remove(&port_ptr) {
            if p.owns_fb && p.fb_ptr != 0 {
                mem.free_ptr(p.fb_ptr);
            }
            if p.pixmap_handle != 0 {
                mem.free_handle(p.pixmap_handle);
            }
            if p.ctab_handle != 0 {
                mem.free_handle(p.ctab_handle);
            }
            if p.clip_rgn != 0 {
                mem.free_handle(p.clip_rgn);
            }
            if p.vis_rgn != 0 {
                mem.free_handle(p.vis_rgn);
            }
            mem.free_ptr(p.port_ptr);
        }
        if self.cur_port == port_ptr {
            self.cur_port = self.front_window;
        }
        if self.front_window == port_ptr {
            self.front_window = self
                .ports
                .values()
                .find(|p| p.is_window)
                .map(|p| p.port_ptr)
                .unwrap_or(0);
        }
    }

    /// Dump the current 800x600x16-bit screen framebuffer as an RGB888 PPM file (useful for headless debugging).
    pub fn dump_screen_ppm(&self, mem: &GuestMemory, path: &std::path::Path) -> std::io::Result<()> {
        if self.screen_fb_ptr == 0 {
            return Ok(());
        }
        let w = SCREEN_WIDTH as usize;
        let h = SCREEN_HEIGHT as usize;
        let rb = w * 2;
        let Ok(raw) = mem.read_slice(self.screen_fb_ptr, rb * h) else {
            return Ok(());
        };
        let mut out = Vec::with_capacity(32 + w * h * 3);
        use std::io::Write;
        write!(&mut out, "P6\n{w} {h}\n255\n")?;
        for chunk in raw.chunks_exact(2) {
            let p = u16::from_be_bytes([chunk[0], chunk[1]]);
            let r = (((p >> 10) & 0x1F) * 255 / 31) as u8;
            let g = (((p >> 5) & 0x1F) * 255 / 31) as u8;
            let b = ((p & 0x1F) * 255 / 31) as u8;
            out.push(r);
            out.push(g);
            out.push(b);
        }
        std::fs::write(path, out)
    }
}

fn rgb16_to_rgb555(r: u16, g: u16, b: u16) -> u16 {
    let r5 = (r >> 11) & 0x1F;
    let g5 = (g >> 11) & 0x1F;
    let b5 = (b >> 11) & 0x1F;
    (r5 << 10) | (g5 << 5) | b5
}

fn rgb16_to_argb8888(r: u16, g: u16, b: u16) -> u32 {
    0xFF00_0000 | (((r >> 8) as u32) << 16) | (((g >> 8) as u32) << 8) | ((b >> 8) as u32)
}

pub(crate) fn fill_rect_in_port(
    port: &PortInfo,
    mem: &mut GuestMemory,
    rect: MacRect,
    rgb: (u16, u16, u16),
) {
    let clip = QuickDrawState::region_bbox(mem, port.clip_rgn);
    let r = rect.intersect(&port.bounds).intersect(&clip);
    if r.is_empty() || port.fb_ptr == 0 {
        return;
    }
    let rb = port.row_bytes as usize;
    let ox = port.bounds.left as i32;
    let oy = port.bounds.top as i32;

    match port.depth {
        16 => {
            let pix = rgb16_to_rgb555(rgb.0, rgb.1, rgb.2).to_be_bytes();
            let x0 = (r.left as i32 - ox).max(0) as usize;
            let x1 = (r.right as i32 - ox).max(0) as usize;
            let mut row_buf = vec![0u8; (x1 - x0) * 2];
            for c in row_buf.chunks_exact_mut(2) {
                c.copy_from_slice(&pix);
            }
            for y in r.top..r.bottom {
                let yy = (y as i32 - oy) as usize;
                let addr = port.fb_ptr + (yy * rb + x0 * 2) as u32;
                let _ = mem.write_slice(addr, &row_buf);
            }
        }
        32 => {
            let pix = rgb16_to_argb8888(rgb.0, rgb.1, rgb.2).to_be_bytes();
            let x0 = (r.left as i32 - ox).max(0) as usize;
            let x1 = (r.right as i32 - ox).max(0) as usize;
            let mut row_buf = vec![0u8; (x1 - x0) * 4];
            for c in row_buf.chunks_exact_mut(4) {
                c.copy_from_slice(&pix);
            }
            for y in r.top..r.bottom {
                let yy = (y as i32 - oy) as usize;
                let addr = port.fb_ptr + (yy * rb + x0 * 4) as u32;
                let _ = mem.write_slice(addr, &row_buf);
            }
        }
        8 => {
            let val = if rgb == (0, 0, 0) { 255u8 } else { 0u8 };
            let x0 = (r.left as i32 - ox).max(0) as usize;
            let x1 = (r.right as i32 - ox).max(0) as usize;
            let row_buf = vec![val; x1 - x0];
            for y in r.top..r.bottom {
                let yy = (y as i32 - oy) as usize;
                let addr = port.fb_ptr + (yy * rb + x0) as u32;
                let _ = mem.write_slice(addr, &row_buf);
            }
        }
        1 => {
            let set = rgb.0 < 0x8000 && rgb.1 < 0x8000 && rgb.2 < 0x8000;
            for y in r.top..r.bottom {
                let yy = (y as i32 - oy) as usize;
                for x in r.left..r.right {
                    let xx = (x as i32 - ox) as usize;
                    let addr = port.fb_ptr + (yy * rb + xx / 8) as u32;
                    let byte = mem.read_u8(addr);
                    let mask = 1u8 << (7 - (xx & 7));
                    mem.write_u8(addr, if set { byte | mask } else { byte & !mask });
                }
            }
        }
        _ => {}
    }
}

fn draw_line_in_port(port: &PortInfo, mem: &mut GuestMemory, x0: i16, y0: i16, x1: i16, y1: i16) {
    let pw = port.pen_w.max(1);
    let ph = port.pen_h_sz.max(1);
    // Fast path for horizontal and vertical lines (very common in printed report rules/tables).
    if y0 == y1 {
        let left = x0.min(x1);
        let right = x0.max(x1).saturating_add(pw);
        fill_rect_in_port(
            port,
            mem,
            MacRect {
                top: y0,
                left,
                bottom: y0.saturating_add(ph),
                right,
            },
            port.fg_rgb,
        );
        return;
    }
    if x0 == x1 {
        let top = y0.min(y1);
        let bottom = y0.max(y1).saturating_add(ph);
        fill_rect_in_port(
            port,
            mem,
            MacRect {
                top,
                left: x0,
                bottom,
                right: x0.saturating_add(pw),
            },
            port.fg_rgb,
        );
        return;
    }
    // General Bresenham line stamping a (pen_w x pen_h_sz) rect along the path.
    let mut cx = x0 as i32;
    let mut cy = y0 as i32;
    let tx = x1 as i32;
    let ty = y1 as i32;
    let dx = (tx - cx).abs();
    let dy = -(ty - cy).abs();
    let sx = if cx < tx { 1 } else { -1 };
    let sy = if cy < ty { 1 } else { -1 };
    let mut err = dx + dy;
    loop {
        fill_rect_in_port(
            port,
            mem,
            MacRect {
                top: cy as i16,
                left: cx as i16,
                bottom: (cy as i16).saturating_add(ph),
                right: (cx as i16).saturating_add(pw),
            },
            port.fg_rgb,
        );
        if cx == tx && cy == ty {
            break;
        }
        let e2 = 2 * err;
        if e2 >= dy {
            err += dy;
            cx += sx;
        }
        if e2 <= dx {
            err += dx;
            cy += sy;
        }
    }
}

struct BitmapDesc {
    base: u32,
    row_bytes: usize,
    bounds: MacRect,
    depth: i16,
    ctab_h: u32,
}

fn read_bitmap_desc(mem: &GuestMemory, addr: u32) -> Option<BitmapDesc> {
    if addr == 0 {
        return None;
    }
    let base = mem.read_u32(addr);
    let raw_rb = mem.read_u16(addr + 4);
    let is_pixmap = (raw_rb & 0x8000) != 0;
    let row_bytes = (raw_rb & 0x3FFF) as usize;
    let bounds = MacRect::read(mem, addr + 6);
    let (depth, ctab_h) = if is_pixmap {
        let d = mem.read_i16(addr + 32);
        let ct = mem.read_u32(addr + 42);
        (if d > 0 { d } else { 16 }, ct)
    } else {
        (1, 0)
    };
    Some(BitmapDesc {
        base,
        row_bytes,
        bounds,
        depth,
        ctab_h,
    })
}

fn read_ctab_rgb(mem: &GuestMemory, ctab_h: u32, idx: u8) -> (u16, u16, u16) {
    if ctab_h != 0 {
        let ct = mem.read_u32(ctab_h);
        if ct != 0 {
            let count = (mem.read_u16(ct + 6) as usize) + 1;
            if (idx as usize) < count {
                let entry = ct + 8 + (idx as u32) * 8;
                let r = mem.read_u16(entry + 2);
                let g = mem.read_u16(entry + 4);
                let b = mem.read_u16(entry + 6);
                return (r, g, b);
            }
        }
    }
    let g = (idx as u16) * 257;
    (g, g, g)
}

#[allow(clippy::too_many_arguments)]
fn do_copy_bits(
    mem: &mut GuestMemory,
    src_addr: u32,
    dst_addr: u32,
    src_rect: MacRect,
    dst_rect: MacRect,
    mode: i16,
    fg_rgb: (u16, u16, u16),
    bg_rgb: (u16, u16, u16),
    clip_rect: Option<MacRect>,
    mask_addr: Option<u32>,
    mask_rect: Option<MacRect>,
) {
    let (Some(src), Some(dst)) = (read_bitmap_desc(mem, src_addr), read_bitmap_desc(mem, dst_addr))
    else {
        return;
    };
    if src.base == 0 || dst.base == 0 || src_rect.is_empty() || dst_rect.is_empty() {
        return;
    }
    let mask = mask_addr.and_then(|a| read_bitmap_desc(mem, a));
    let mrect = mask_rect.unwrap_or(src_rect);

    let dw = dst_rect.width();
    let dh = dst_rect.height();
    let sw = src_rect.width();
    let sh = src_rect.height();
    if dw <= 0 || dh <= 0 || sw <= 0 || sh <= 0 {
        return;
    }

    let eff_clip = match clip_rect {
        Some(cr) => dst.bounds.intersect(&cr),
        None => dst.bounds,
    };
    if eff_clip.is_empty() {
        return;
    }

    // Classic QuickDraw transfer mode (bit 6 = ditherCopy modifier)
    let base_mode = mode & 0x3F;
    let transparent = base_mode == 36;
    let bg555 = rgb16_to_rgb555(bg_rgb.0, bg_rgb.1, bg_rgb.2);

    // Clip bounds in destination pixel coordinates (relative to dst.bounds.left/top)
    let clip_x0 = (eff_clip.left - dst.bounds.left) as i32;
    let clip_y0 = (eff_clip.top - dst.bounds.top) as i32;
    let clip_x1 = (eff_clip.right - dst.bounds.left) as i32;
    let clip_y1 = (eff_clip.bottom - dst.bounds.top) as i32;

    // Fast path: 1:1 unmasked 16-bit -> 16-bit srcCopy (mode 0 or ditherCopy 64)
    if mask.is_none() && base_mode == 0 && src.depth == 16 && dst.depth == 16 && sw == dw && sh == dh {
        let sx0 = (src_rect.left - src.bounds.left) as i32;
        let sy0 = (src_rect.top - src.bounds.top) as i32;
        let dx0 = (dst_rect.left - dst.bounds.left) as i32;
        let dy0 = (dst_rect.top - dst.bounds.top) as i32;
        let src_w = src.bounds.width();
        let src_h = src.bounds.height();

        let cx0 = 0.max(-sx0).max(clip_x0 - dx0);
        let cx1 = dw.min(src_w - sx0).min(clip_x1 - dx0);
        if cx1 <= cx0 {
            return;
        }
        let len = ((cx1 - cx0) * 2) as usize;
        let mut row_buf = vec![0u8; len];
        for row in 0..dh {
            let sy = sy0 + row;
            let dy = dy0 + row;
            if sy < 0 || sy >= src_h || dy < clip_y0 || dy >= clip_y1 {
                continue;
            }
            let saddr = src.base + ((sy as usize) * src.row_bytes + ((sx0 + cx0) as usize) * 2) as u32;
            let daddr = dst.base + ((dy as usize) * dst.row_bytes + ((dx0 + cx0) as usize) * 2) as u32;
            if let Ok(bytes) = mem.read_slice(saddr, len) {
                row_buf.copy_from_slice(bytes);
                let _ = mem.write_slice(daddr, &row_buf);
            }
        }
        return;
    }

    // Fast path 2: 1:1 8-bit -> 16-bit (unmasked or 1-bit CopyMask, srcCopy/ditherCopy)
    if (base_mode == 0 || transparent)
        && src.depth == 8
        && dst.depth == 16
        && sw == dw
        && sh == dh
        && mask.as_ref().is_none_or(|m| m.depth == 1 && mrect.width() == dw && mrect.height() == dh)
    {
        let mut clut_rgb = [(0u16, 0u16, 0u16); 256];
        let mut clut555 = [0u16; 256];
        for i in 0..256usize {
            let rgb = read_ctab_rgb(mem, src.ctab_h, i as u8);
            clut_rgb[i] = rgb;
            clut555[i] = rgb16_to_rgb555(rgb.0, rgb.1, rgb.2);
        }
        let sx0 = (src_rect.left - src.bounds.left) as i32;
        let sy0 = (src_rect.top - src.bounds.top) as i32;
        let dx0 = (dst_rect.left - dst.bounds.left) as i32;
        let dy0 = (dst_rect.top - dst.bounds.top) as i32;
        let src_w = src.bounds.width();
        let src_h = src.bounds.height();
        let cx0 = 0.max(-sx0).max(clip_x0 - dx0);
        let cx1 = dw.min(src_w - sx0).min(clip_x1 - dx0);
        if cx1 <= cx0 {
            return;
        }
        let span = (cx1 - cx0) as usize;
        let mut dst_row_buf = vec![0u8; span * 2];

        for row in 0..dh {
            let sy = sy0 + row;
            let dy = dy0 + row;
            if sy < 0 || sy >= src_h || dy < clip_y0 || dy >= clip_y1 {
                continue;
            }
            let saddr = src.base + ((sy as usize) * src.row_bytes + (sx0 + cx0) as usize) as u32;
            let daddr = dst.base + ((dy as usize) * dst.row_bytes + ((dx0 + cx0) as usize) * 2) as u32;
            let Ok(src_row) = mem.read_slice(saddr, span).map(|s| s.to_vec()) else {
                continue;
            };
            if let Ok(cur_dst) = mem.read_slice(daddr, span * 2) {
                dst_row_buf.copy_from_slice(cur_dst);
            }
            if let Some(ref m) = mask {
                let my = (mrect.top - m.bounds.top) as i32 + row;
                let mx0 = (mrect.left - m.bounds.left) as i32 + cx0;
                if my >= 0 && my < m.bounds.height() {
                    let mrow_base = m.base + ((my as usize) * m.row_bytes) as u32;
                    for i in 0..span {
                        let mx = mx0 + i as i32;
                        if mx >= 0 && mx < m.bounds.width() {
                            let mb = mem.read_u8(mrow_base + ((mx as usize) >> 3) as u32);
                            if ((mb >> (7 - (mx & 7))) & 1) == 0 {
                                continue;
                            }
                        }
                        let idx = src_row[i] as usize;
                        if transparent && clut_rgb[idx] == bg_rgb {
                            continue;
                        }
                        let p = clut555[idx].to_be_bytes();
                        dst_row_buf[i * 2] = p[0];
                        dst_row_buf[i * 2 + 1] = p[1];
                    }
                }
            } else {
                for i in 0..span {
                    let idx = src_row[i] as usize;
                    if transparent && clut_rgb[idx] == bg_rgb {
                        continue;
                    }
                    let p = clut555[idx].to_be_bytes();
                    dst_row_buf[i * 2] = p[0];
                    dst_row_buf[i * 2 + 1] = p[1];
                }
            }
            let _ = mem.write_slice(daddr, &dst_row_buf);
        }
        return;
    }

    // General pixel-by-pixel blit (supports 1/8/16/32-bit, scaling, srcCopy/srcOr/srcXor/srcBic/transparent, and CopyMask).
    let src_w = src.bounds.width();
    let src_h = src.bounds.height();

    for ry in 0..dh {
        let dy = (dst_rect.top - dst.bounds.top) as i32 + ry;
        if dy < clip_y0 || dy >= clip_y1 {
            continue;
        }
        let sy = (src_rect.top - src.bounds.top) as i32 + (ry * sh) / dh;
        if sy < 0 || sy >= src_h {
            continue;
        }
        for rx in 0..dw {
            let dx = (dst_rect.left - dst.bounds.left) as i32 + rx;
            if dx < clip_x0 || dx >= clip_x1 {
                continue;
            }
            let sx = (src_rect.left - src.bounds.left) as i32 + (rx * sw) / dw;
            if sx < 0 || sx >= src_w {
                continue;
            }

            if let Some(ref m) = mask {
                let mx = (mrect.left - m.bounds.left) as i32 + (rx * mrect.width()) / dw;
                let my = (mrect.top - m.bounds.top) as i32 + (ry * mrect.height()) / dh;
                if mx >= 0 && my >= 0 && mx < m.bounds.width() && my < m.bounds.height() {
                    let m_set = match m.depth {
                        1 => {
                            let b = mem.read_u8(m.base + ((my as usize) * m.row_bytes + (mx as usize) / 8) as u32);
                            ((b >> (7 - (mx & 7))) & 1) != 0
                        }
                        8 => mem.read_u8(m.base + ((my as usize) * m.row_bytes + (mx as usize)) as u32) != 0,
                        16 => {
                            let p = mem.read_u16(m.base + ((my as usize) * m.row_bytes + (mx as usize) * 2) as u32);
                            (p & 0x7FFF) != 0x7FFF
                        }
                        32 => {
                            let p = mem.read_u32(m.base + ((my as usize) * m.row_bytes + (mx as usize) * 4) as u32);
                            (p & 0x00FF_FFFF) != 0x00FF_FFFF
                        }
                        _ => true,
                    };
                    if !m_set {
                        continue;
                    }
                }
            }

            let rgb16: (u16, u16, u16) = match src.depth {
                16 => {
                    let p = mem.read_u16(src.base + ((sy as usize) * src.row_bytes + (sx as usize) * 2) as u32);
                    if transparent && (p & 0x7FFF) == (bg555 & 0x7FFF) {
                        continue;
                    }
                    if base_mode == 1 && (p & 0x7FFF) == 0x7FFF {
                        continue;
                    }
                    let r = ((p >> 10) & 0x1F) * 2114;
                    let g = ((p >> 5) & 0x1F) * 2114;
                    let b = (p & 0x1F) * 2114;
                    (r, g, b)
                }
                32 => {
                    let p = mem.read_u32(src.base + ((sy as usize) * src.row_bytes + (sx as usize) * 4) as u32);
                    let r = (((p >> 16) & 0xFF) as u16) * 257;
                    let g = (((p >> 8) & 0xFF) as u16) * 257;
                    let b = ((p & 0xFF) as u16) * 257;
                    if transparent && (r, g, b) == bg_rgb {
                        continue;
                    }
                    (r, g, b)
                }
                8 => {
                    let idx = mem.read_u8(src.base + ((sy as usize) * src.row_bytes + (sx as usize)) as u32);
                    let rgb = read_ctab_rgb(mem, src.ctab_h, idx);
                    if transparent && rgb == bg_rgb {
                        continue;
                    }
                    rgb
                }
                1 => {
                    // Classic Color QuickDraw: 1-bit source expands 1 -> fg_rgb, 0 -> bg_rgb.
                    // In srcOr (1) / transparent (36), 0 bits are transparent; in srcBic (3), 1 bits erase to bg_rgb.
                    let byte = mem.read_u8(src.base + ((sy as usize) * src.row_bytes + (sx as usize) / 8) as u32);
                    let bit = ((byte >> (7 - (sx & 7))) & 1) != 0;
                    match base_mode {
                        1 | 36 => {
                            if !bit {
                                continue;
                            }
                            fg_rgb
                        }
                        3 => {
                            if !bit {
                                continue;
                            }
                            bg_rgb
                        }
                        2 => {
                            if !bit {
                                continue;
                            }
                            if dst.depth == 16 {
                                let daddr = dst.base + ((dy as usize) * dst.row_bytes + (dx as usize) * 2) as u32;
                                let cur = mem.read_u16(daddr);
                                mem.write_u16(daddr, cur ^ 0x7FFF);
                            }
                            continue;
                        }
                        _ => {
                            if bit { fg_rgb } else { bg_rgb }
                        }
                    }
                }
                _ => continue,
            };

            match dst.depth {
                16 => {
                    let v = rgb16_to_rgb555(rgb16.0, rgb16.1, rgb16.2);
                    mem.write_u16(dst.base + ((dy as usize) * dst.row_bytes + (dx as usize) * 2) as u32, v);
                }
                32 => {
                    let v = rgb16_to_argb8888(rgb16.0, rgb16.1, rgb16.2);
                    mem.write_u32(dst.base + ((dy as usize) * dst.row_bytes + (dx as usize) * 4) as u32, v);
                }
                8 => {
                    let v = ((rgb16.0 as u32 + rgb16.1 as u32 + rgb16.2 as u32) / (3 * 257)) as u8;
                    mem.write_u8(dst.base + ((dy as usize) * dst.row_bytes + (dx as usize)) as u32, v);
                }
                1 => {
                    let addr = dst.base + ((dy as usize) * dst.row_bytes + (dx as usize) / 8) as u32;
                    let byte = mem.read_u8(addr);
                    let bit_mask = 1u8 << (7 - (dx & 7));
                    let dark = (rgb16.0 as u32 + rgb16.1 as u32 + rgb16.2 as u32) < 0x18000;
                    mem.write_u8(addr, if dark { byte | bit_mask } else { byte & !bit_mask });
                }
                _ => {}
            }
        }
    }
}

pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        // --- Display Manager / Main Device ---
        "GetMainDevice" | "DMGetFirstScreenDevice" => match shim.qd.ensure_main_gdevice(mem) {
            Ok(gd_h) => {
                cpu.r[3] = gd_h;
                Ok(())
            }
            Err(e) => Err(e),
        },
        "DMGetNextScreenDevice" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "DMGetDisplayIDByGDevice" => {
            let id_out = cpu.r[4];
            if id_out != 0 {
                mem.write_u32(id_out, 1);
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "SetDepth" | "SetDeviceAttribute" | "DMSetDisplayMode" | "DMDisposeList" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "HideMenuBar" => {
            shim.qd.menu_bar_visible = false;
            cpu.r[3] = 0;
            Ok(())
        }
        "ShowMenuBar" => {
            shim.qd.menu_bar_visible = true;
            cpu.r[3] = 0;
            Ok(())
        }
        "GetMBarHeight" => {
            cpu.r[3] = if shim.qd.menu_bar_visible { 20 } else { 0 };
            Ok(())
        }

        // --- Windows ---
        "NewCWindow" | "NewWindow" => {
            let bounds = MacRect::read(mem, cpu.r[4]);
            let title = if cpu.r[5] != 0 { mem.read_pstr(cpu.r[5]) } else { String::new() };
            let visible = (cpu.r[6] & 0xFF) != 0;
            let variant = cpu.r[7] as i16;
            let refcon = cpu.r[10];
            match shim.qd.create_port(
                mem,
                bounds,
                SCREEN_DEPTH,
                None,
                0,
                true,
                title.clone(),
                visible,
                variant,
                refcon,
            ) {
                Ok(w) => {
                    eprintln!(
                        "  [QD] {symbol}(title={title:?}, bounds=({},{})..({},{}), vis={visible}) -> 0x{w:08x}",
                        bounds.left, bounds.top, bounds.right, bounds.bottom
                    );
                    cpu.r[3] = w;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "DisposeWindow" => {
            shim.qd.dispose_port(mem, cpu.r[3]);
            Ok(())
        }
        "ShowWindow" => {
            if let Some(p) = shim.qd.ports.get_mut(&cpu.r[3]) {
                p.visible = true;
            }
            Ok(())
        }
        "ShowHide" => {
            if let Some(p) = shim.qd.ports.get_mut(&cpu.r[3]) {
                p.visible = (cpu.r[4] & 0xFF) != 0;
            }
            Ok(())
        }
        "IsWindowVisible" => {
            let vis = shim.qd.ports.get(&cpu.r[3]).map(|p| p.visible).unwrap_or(false);
            cpu.r[3] = if vis { 1 } else { 0 };
            Ok(())
        }
        "SelectWindow" | "BringToFront" => {
            if shim.qd.ports.contains_key(&cpu.r[3]) {
                shim.qd.front_window = cpu.r[3];
            }
            Ok(())
        }
        "FrontWindow" | "FrontNonFloatingWindow" => {
            cpu.r[3] = shim.qd.front_window;
            Ok(())
        }
        "GetWVariant" => {
            let v = shim.qd.ports.get(&cpu.r[3]).map(|p| p.variant).unwrap_or(0);
            cpu.r[3] = v as i32 as u32;
            Ok(())
        }
        "GetWRefCon" => {
            cpu.r[3] = shim.qd.ports.get(&cpu.r[3]).map(|p| p.refcon).unwrap_or(0);
            Ok(())
        }
        "SetWTitle" => {
            if let Some(p) = shim.qd.ports.get_mut(&cpu.r[3]) {
                p.title = mem.read_pstr(cpu.r[4]);
            }
            Ok(())
        }
        "GetWTitle" => {
            let title = shim
                .qd
                .ports
                .get(&cpu.r[3])
                .map(|p| p.title.clone())
                .unwrap_or_default();
            let dst = cpu.r[4];
            if dst != 0 {
                let bytes = title.as_bytes();
                let len = bytes.len().min(255);
                mem.write_u8(dst, len as u8);
                if len > 0 {
                    let _ = mem.write_slice(dst + 1, &bytes[..len]);
                }
            }
            Ok(())
        }
        "GetWindowPort" => {
            let w = cpu.r[3];
            cpu.r[3] = if shim.qd.ports.contains_key(&w) { w } else { shim.qd.front_window };
            Ok(())
        }
        "SetPortWindowPort" => {
            let w = cpu.r[3];
            if shim.qd.ports.contains_key(&w) {
                shim.qd.cur_port = w;
            }
            Ok(())
        }
        "GetWindowPortBounds" | "GetPortBounds" => {
            let p_addr = cpu.r[3];
            let rect_out = cpu.r[4];
            let bounds = shim
                .qd
                .ports
                .get(&p_addr)
                .map(|p| p.bounds)
                .unwrap_or(MacRect {
                    top: 0,
                    left: 0,
                    bottom: SCREEN_HEIGHT,
                    right: SCREEN_WIDTH,
                });
            bounds.write(mem, rect_out);
            cpu.r[3] = rect_out;
            Ok(())
        }
        "SetWindowContentColor" | "MoveWindow" | "SizeWindow" | "HiliteWindow" | "SendBehind"
        | "BeginUpdate" | "EndUpdate" | "InvalWindowRect" | "ValidWindowRect" | "CalcVis"
        | "CalcVisBehind" | "DrawGrowIcon" | "DragWindow" | "ZoomWindow" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "FindWindow" => {
            // WindowPartCode FindWindow(Point thePoint, WindowRef *theWindow)
            let win_out = cpu.r[4];
            if win_out != 0 {
                mem.write_u32(win_out, shim.qd.front_window);
            }
            cpu.r[3] = 3; // inContent
            Ok(())
        }
        "GrowWindow" | "TrackGoAway" | "TrackBox" => {
            cpu.r[3] = 0;
            Ok(())
        }

        // --- GWorlds & PixMaps ---
        "NewGWorld" => {
            // QDErr NewGWorld(GWorldPtr *offscreenGWorld, short PixelDepth, const Rect *boundsRect, CTabHandle cTable, GDHandle aGDevice, GWorldFlags flags)
            let out_ptr = cpu.r[3];
            let depth = cpu.r[4] as i16;
            let bounds = MacRect::read(mem, cpu.r[5]);
            let ctab = cpu.r[6];
            match shim
                .qd
                .create_port(mem, bounds, depth, None, ctab, false, String::new(), false, 0, 0)
            {
                Ok(gw) => {
                    if out_ptr != 0 {
                        mem.write_u32(out_ptr, gw);
                    }
                    eprintln!(
                        "  [QD] NewGWorld(depth={depth}, bounds=({},{})..({},{})) -> 0x{gw:08x}",
                        bounds.left, bounds.top, bounds.right, bounds.bottom
                    );
                    cpu.r[3] = 0;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "NewGWorldFromPtr" => {
            // QDErr NewGWorldFromPtr(GWorldPtr *gw, unsigned long pixelFormat, const Rect *bounds, CTabHandle cTable, GDHandle gdh, GWorldFlags flags, Ptr newBuffer, long rowBytes)
            let out_ptr = cpu.r[3];
            let fmt = cpu.r[4];
            let bounds = MacRect::read(mem, cpu.r[5]);
            let ctab = cpu.r[6];
            let buf_ptr = cpu.r[9];
            let row_bytes = cpu.r[10] as u16;
            let depth: i16 = match fmt {
                8 => 8,
                16 | 0x3136_4245 | 0x3136_4C45 => 16,
                32 | 0x3332_4152 | 0x3332_4247 => 32,
                other if other <= 32 => other as i16,
                _ => 16,
            };
            let existing = if buf_ptr != 0 {
                let rb = if row_bytes > 0 {
                    row_bytes
                } else {
                    (bounds.width() as u16) * ((depth as u16) / 8)
                };
                Some((buf_ptr, rb))
            } else {
                None
            };
            match shim
                .qd
                .create_port(mem, bounds, depth, existing, ctab, false, String::new(), false, 0, 0)
            {
                Ok(gw) => {
                    if out_ptr != 0 {
                        mem.write_u32(out_ptr, gw);
                    }
                    eprintln!(
                        "  [QD] NewGWorldFromPtr(fmt=0x{fmt:x} depth={depth}, bounds=({},{})..({},{}), buf=0x{buf_ptr:08x}, rb={row_bytes}) -> 0x{gw:08x}",
                        bounds.left, bounds.top, bounds.right, bounds.bottom
                    );
                    cpu.r[3] = 0;
                    Ok(())
                }
                Err(e) => Err(e),
            }
        }
        "DisposeGWorld" => {
            shim.qd.dispose_port(mem, cpu.r[3]);
            Ok(())
        }
        "GetGWorld" => {
            let port_out = cpu.r[3];
            let gdh_out = cpu.r[4];
            if port_out != 0 {
                mem.write_u32(port_out, shim.qd.cur_port);
            }
            if gdh_out != 0 {
                mem.write_u32(gdh_out, shim.qd.cur_gdevice);
            }
            Ok(())
        }
        "SetGWorld" => {
            let port = cpu.r[3];
            let gdh = cpu.r[4];
            if port != 0 && port != 0xFFFF_FFFF && shim.qd.ports.contains_key(&port) {
                shim.qd.cur_port = port;
            }
            if gdh != 0 && gdh != 0xFFFF_FFFF {
                shim.qd.cur_gdevice = gdh;
            }
            Ok(())
        }
        "GetPort" => {
            let port_out = cpu.r[3];
            if port_out != 0 {
                mem.write_u32(port_out, shim.qd.cur_port);
            }
            Ok(())
        }
        "SetPort" => {
            let port = cpu.r[3];
            if port != 0 && shim.qd.ports.contains_key(&port) {
                shim.qd.cur_port = port;
            }
            Ok(())
        }
        "GetQDGlobalsThePort" => {
            cpu.r[3] = shim.qd.cur_port;
            Ok(())
        }
        "GetGWorldPixMap" | "GetPortPixMap" => {
            let p_addr = cpu.r[3];
            let pm = shim
                .qd
                .ports
                .get(&p_addr)
                .map(|p| p.pixmap_handle)
                .unwrap_or(shim.qd.main_pixmap);
            cpu.r[3] = pm;
            Ok(())
        }
        "GetPortBitMapForCopyBits" => {
            let p_addr = cpu.r[3];
            let pm_h = shim
                .qd
                .ports
                .get(&p_addr)
                .map(|p| p.pixmap_handle)
                .unwrap_or(shim.qd.main_pixmap);
            cpu.r[3] = if pm_h != 0 { mem.read_u32(pm_h) } else { 0 };
            Ok(())
        }
        "LockPixels" => {
            cpu.r[3] = 1; // true
            Ok(())
        }
        "UnlockPixels" => Ok(()),
        "LockPortBits" | "UnlockPortBits" => {
            cpu.r[3] = 0; // noErr
            Ok(())
        }
        "QDIsPortBuffered" => {
            cpu.r[3] = 1;
            Ok(())
        }
        "QDFlushPortBuffer" => {
            shim.qd.flush_count += 1;
            if shim.interactive && shim.qd.screen_fb_ptr != 0 && shim.qd.screen_dirty {
                let mouse_now = shim.host.mouse_pos();
                let mouse_moved = mouse_now != shim.qd.last_present_mouse;
                let has_more_events = shim.host.has_pending_events();
                // Present immediately on mouse movement or right after handling a key/click
                // (when no burst events remain). Pace steady background animations to ~60 Hz
                // so the guest never floods the macOS main runloop faster than display refresh.
                let due = if (mouse_moved || shim.qd.force_present_next) && !has_more_events {
                    true
                } else {
                    shim.qd.last_present.elapsed() >= Duration::from_millis(16)
                };
                if due {
                    shim.qd.flush_dirty_to_host(mem, &shim.host);
                }
            }
            Ok(())
        }
        "GetPixBaseAddr" => {
            let pm_h = cpu.r[3];
            let base = if pm_h != 0 {
                let pm = mem.read_u32(pm_h);
                if pm != 0 { mem.read_u32(pm) } else { 0 }
            } else {
                0
            };
            if base == shim.qd.screen_fb_ptr && base != 0 {
                shim.qd.mark_screen_dirty_all();
            }
            cpu.r[3] = base;
            Ok(())
        }
        "GetPixRowBytes" => {
            let pm_h = cpu.r[3];
            let rb = if pm_h != 0 {
                let pm = mem.read_u32(pm_h);
                if pm != 0 { (mem.read_u16(pm + 4) & 0x3FFF) as u32 } else { 0 }
            } else {
                0
            };
            cpu.r[3] = rb;
            Ok(())
        }

        // --- Colors, Pen & Drawing ---
        "RGBForeColor" => {
            let c = cpu.r[3];
            if c != 0 {
                let rgb = (mem.read_u16(c), mem.read_u16(c + 2), mem.read_u16(c + 4));
                if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                    p.fg_rgb = rgb;
                }
            }
            Ok(())
        }
        "RGBBackColor" => {
            let c = cpu.r[3];
            if c != 0 {
                let rgb = (mem.read_u16(c), mem.read_u16(c + 2), mem.read_u16(c + 4));
                if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                    p.bg_rgb = rgb;
                }
            }
            Ok(())
        }
        "GetForeColor" => {
            let c = cpu.r[3];
            let rgb = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| p.fg_rgb)
                .unwrap_or((0, 0, 0));
            if c != 0 {
                mem.write_u16(c, rgb.0);
                mem.write_u16(c + 2, rgb.1);
                mem.write_u16(c + 4, rgb.2);
            }
            Ok(())
        }
        "GetBackColor" => {
            let c = cpu.r[3];
            let rgb = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| p.bg_rgb)
                .unwrap_or((0xFFFF, 0xFFFF, 0xFFFF));
            if c != 0 {
                mem.write_u16(c, rgb.0);
                mem.write_u16(c + 2, rgb.1);
                mem.write_u16(c + 4, rgb.2);
            }
            Ok(())
        }
        "ForeColor" => {
            let rgb = match cpu.r[3] {
                30 => (0xFFFF, 0xFFFF, 0xFFFF), // whiteColor
                33 => (0, 0, 0),                // blackColor
                _ => (0, 0, 0),
            };
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.fg_rgb = rgb;
            }
            Ok(())
        }
        "BackColor" => {
            let rgb = match cpu.r[3] {
                30 => (0xFFFF, 0xFFFF, 0xFFFF),
                33 => (0, 0, 0),
                _ => (0xFFFF, 0xFFFF, 0xFFFF),
            };
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.bg_rgb = rgb;
            }
            Ok(())
        }
        "PenNormal" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.pen_w = 1;
                p.pen_h_sz = 1;
            }
            Ok(())
        }
        "PenSize" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.pen_w = cpu.r[3] as i16;
                p.pen_h_sz = cpu.r[4] as i16;
            }
            Ok(())
        }
        "MoveTo" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.pen_h = cpu.r[3] as i16;
                p.pen_v = cpu.r[4] as i16;
            }
            Ok(())
        }
        "LineTo" => {
            let x1 = cpu.r[3] as i16;
            let y1 = cpu.r[4] as i16;
            if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                draw_line_in_port(&port, mem, port.pen_h, port.pen_v, x1, y1);
                if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                    p.pen_h = x1;
                    p.pen_v = y1;
                }
                if port.fb_ptr == shim.qd.screen_fb_ptr {
                    shim.qd.mark_screen_dirty_all();
                }
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "Line" => {
            let dh = cpu.r[3] as i16;
            let dv = cpu.r[4] as i16;
            if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                let x1 = port.pen_h.wrapping_add(dh);
                let y1 = port.pen_v.wrapping_add(dv);
                draw_line_in_port(&port, mem, port.pen_h, port.pen_v, x1, y1);
                if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                    p.pen_h = x1;
                    p.pen_v = y1;
                }
                if port.fb_ptr == shim.qd.screen_fb_ptr {
                    shim.qd.mark_screen_dirty_all();
                }
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "PaintRect" => {
            let r = MacRect::read(mem, cpu.r[3]);
            if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                fill_rect_in_port(&port, mem, r, port.fg_rgb);
                if port.fb_ptr == shim.qd.screen_fb_ptr {
                    shim.qd.mark_screen_dirty_all();
                }
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "EraseRect" => {
            let r = MacRect::read(mem, cpu.r[3]);
            if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                fill_rect_in_port(&port, mem, r, port.bg_rgb);
                if port.fb_ptr == shim.qd.screen_fb_ptr {
                    shim.qd.mark_screen_dirty_all();
                }
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "FrameRect" => {
            let r = MacRect::read(mem, cpu.r[3]);
            if let Some(ref mut bbox) = shim.qd.open_rgn_bbox {
                *bbox = bbox.union(&r);
            } else if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                // Draw 1px border
                fill_rect_in_port(&port, mem, MacRect { bottom: r.top + 1, ..r }, port.fg_rgb);
                fill_rect_in_port(&port, mem, MacRect { top: r.bottom - 1, ..r }, port.fg_rgb);
                fill_rect_in_port(&port, mem, MacRect { right: r.left + 1, ..r }, port.fg_rgb);
                fill_rect_in_port(&port, mem, MacRect { left: r.right - 1, ..r }, port.fg_rgb);
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "FrameOval" | "FrameRoundRect" | "FrameRgn" | "PaintRgn" | "DrawPicture" | "PlotIcon" => {
            Ok(())
        }
        "CopyBits" => {
            let src_bits = cpu.r[3];
            let dst_bits = cpu.r[4];
            let src_rect = MacRect::read(mem, cpu.r[5]);
            let dst_rect = MacRect::read(mem, cpu.r[6]);
            let mode = cpu.r[7] as i16;
            let mask_rgn = cpu.r[8];
            let (fg, bg, port_clip) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| {
                    let cur_pm = if p.pixmap_handle != 0 { mem.read_u32(p.pixmap_handle) } else { 0 };
                    let pc = if cur_pm == dst_bits && p.clip_rgn != 0 {
                        Some(QuickDrawState::region_bbox(mem, p.clip_rgn))
                    } else {
                        None
                    };
                    (p.fg_rgb, p.bg_rgb, pc)
                })
                .unwrap_or(((0, 0, 0), (0xFFFF, 0xFFFF, 0xFFFF), None));
            let mask_bbox = if mask_rgn != 0 {
                Some(QuickDrawState::region_bbox(mem, mask_rgn))
            } else {
                None
            };
            let clip_rect = match (port_clip, mask_bbox) {
                (Some(a), Some(b)) => Some(a.intersect(&b)),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            if shim.log_qd {
                let sd = read_bitmap_desc(mem, src_bits);
                let dd = read_bitmap_desc(mem, dst_bits);
                eprintln!(
                    "  [QD #{:05}] CopyBits src=(0x{:x} d={} {}x{}) dst=(0x{:x} d={} {}x{}) sr=({},{})..({},{}) dr=({},{})..({},{}) mode={} maskRgn=0x{:x}({:?}) fg={:?} bg={:?}",
                    shim.call_count,
                    sd.as_ref().map(|b| b.base).unwrap_or(0), sd.as_ref().map(|b| b.depth).unwrap_or(0), sd.as_ref().map(|b| b.bounds.width()).unwrap_or(0), sd.as_ref().map(|b| b.bounds.height()).unwrap_or(0),
                    dd.as_ref().map(|b| b.base).unwrap_or(0), dd.as_ref().map(|b| b.depth).unwrap_or(0), dd.as_ref().map(|b| b.bounds.width()).unwrap_or(0), dd.as_ref().map(|b| b.bounds.height()).unwrap_or(0),
                    src_rect.left, src_rect.top, src_rect.right, src_rect.bottom,
                    dst_rect.left, dst_rect.top, dst_rect.right, dst_rect.bottom,
                    mode, mask_rgn, mask_bbox, fg, bg
                );
            }
            do_copy_bits(
                mem,
                src_bits,
                dst_bits,
                src_rect,
                dst_rect,
                mode,
                fg,
                bg,
                clip_rect,
                None,
                None,
            );
            if dst_bits != 0 && mem.read_u32(dst_bits) == shim.qd.screen_fb_ptr {
                shim.qd.mark_screen_dirty_rect(dst_rect);
            }
            shim.qd.draw_count += 1;
            Ok(())
        }
        "CopyMask" => {
            let src_bits = cpu.r[3];
            let mask_bits = cpu.r[4];
            let dst_bits = cpu.r[5];
            let src_rect = MacRect::read(mem, cpu.r[6]);
            let mask_rect = MacRect::read(mem, cpu.r[7]);
            let dst_rect = MacRect::read(mem, cpu.r[8]);
            let (fg, bg, clip_rect) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| {
                    let cur_pm = if p.pixmap_handle != 0 { mem.read_u32(p.pixmap_handle) } else { 0 };
                    let pc = if cur_pm == dst_bits && p.clip_rgn != 0 {
                        Some(QuickDrawState::region_bbox(mem, p.clip_rgn))
                    } else {
                        None
                    };
                    (p.fg_rgb, p.bg_rgb, pc)
                })
                .unwrap_or(((0, 0, 0), (0xFFFF, 0xFFFF, 0xFFFF), None));
            if shim.log_qd {
                let sd = read_bitmap_desc(mem, src_bits);
                let md = read_bitmap_desc(mem, mask_bits);
                let dd = read_bitmap_desc(mem, dst_bits);
                eprintln!(
                    "  [QD #{:05}] CopyMask src=(0x{:x} d={} {}x{}) mask=(0x{:x} d={} rb={}) dst=(0x{:x} d={} {}x{}) sr=({},{})..({},{}) dr=({},{})..({},{})",
                    shim.call_count,
                    sd.as_ref().map(|b| b.base).unwrap_or(0), sd.as_ref().map(|b| b.depth).unwrap_or(0), sd.as_ref().map(|b| b.bounds.width()).unwrap_or(0), sd.as_ref().map(|b| b.bounds.height()).unwrap_or(0),
                    md.as_ref().map(|b| b.base).unwrap_or(0), md.as_ref().map(|b| b.depth).unwrap_or(0), md.as_ref().map(|b| b.row_bytes).unwrap_or(0),
                    dd.as_ref().map(|b| b.base).unwrap_or(0), dd.as_ref().map(|b| b.depth).unwrap_or(0), dd.as_ref().map(|b| b.bounds.width()).unwrap_or(0), dd.as_ref().map(|b| b.bounds.height()).unwrap_or(0),
                    src_rect.left, src_rect.top, src_rect.right, src_rect.bottom,
                    dst_rect.left, dst_rect.top, dst_rect.right, dst_rect.bottom,
                );
            }
            do_copy_bits(
                mem,
                src_bits,
                dst_bits,
                src_rect,
                dst_rect,
                0,
                fg,
                bg,
                clip_rect,
                Some(mask_bits),
                Some(mask_rect),
            );
            if dst_bits != 0 && mem.read_u32(dst_bits) == shim.qd.screen_fb_ptr {
                shim.qd.mark_screen_dirty_rect(dst_rect);
            }
            shim.qd.draw_count += 1;
            Ok(())
        }

        // --- Rects ---
        "SetRect" => {
            let r = MacRect {
                top: cpu.r[5] as i16,
                left: cpu.r[4] as i16,
                bottom: cpu.r[7] as i16,
                right: cpu.r[6] as i16,
            };
            r.write(mem, cpu.r[3]);
            Ok(())
        }
        "OffsetRect" => {
            let mut r = MacRect::read(mem, cpu.r[3]);
            let dh = cpu.r[4] as i16;
            let dv = cpu.r[5] as i16;
            r.top = r.top.wrapping_add(dv);
            r.left = r.left.wrapping_add(dh);
            r.bottom = r.bottom.wrapping_add(dv);
            r.right = r.right.wrapping_add(dh);
            r.write(mem, cpu.r[3]);
            Ok(())
        }
        "InsetRect" => {
            let mut r = MacRect::read(mem, cpu.r[3]);
            let dh = cpu.r[4] as i16;
            let dv = cpu.r[5] as i16;
            r.top = r.top.wrapping_add(dv);
            r.left = r.left.wrapping_add(dh);
            r.bottom = r.bottom.wrapping_sub(dv);
            r.right = r.right.wrapping_sub(dh);
            r.write(mem, cpu.r[3]);
            Ok(())
        }
        "SectRect" => {
            let a = MacRect::read(mem, cpu.r[3]);
            let b = MacRect::read(mem, cpu.r[4]);
            let c = a.intersect(&b);
            c.write(mem, cpu.r[5]);
            cpu.r[3] = if c.is_empty() { 0 } else { 1 };
            Ok(())
        }
        "UnionRect" => {
            let a = MacRect::read(mem, cpu.r[3]);
            let b = MacRect::read(mem, cpu.r[4]);
            a.union(&b).write(mem, cpu.r[5]);
            Ok(())
        }
        "PtInRect" => {
            // Boolean PtInRect(Point pt, const Rect *r) — Point is packed (v << 16 | h) in r3
            let pt = cpu.r[3];
            let v = (pt >> 16) as i16;
            let h = (pt & 0xFFFF) as i16;
            let r = MacRect::read(mem, cpu.r[4]);
            let inside = h >= r.left && h < r.right && v >= r.top && v < r.bottom;
            cpu.r[3] = if inside { 1 } else { 0 };
            Ok(())
        }
        "LocalToGlobal" => {
            // void LocalToGlobal(Point *pt) — Point is { v: i16, h: i16 }
            let pt = cpu.r[3];
            if pt != 0 {
                let (ox, oy) = shim
                    .qd
                    .ports
                    .get(&shim.qd.cur_port)
                    .map(|p| p.global_origin)
                    .unwrap_or((0, 0));
                let v = mem.read_i16(pt).wrapping_add(oy);
                let h = mem.read_i16(pt + 2).wrapping_add(ox);
                mem.write_u16(pt, v as u16);
                mem.write_u16(pt + 2, h as u16);
            }
            Ok(())
        }
        "GlobalToLocal" => {
            // void GlobalToLocal(Point *pt)
            let pt = cpu.r[3];
            if pt != 0 {
                let (ox, oy) = shim
                    .qd
                    .ports
                    .get(&shim.qd.cur_port)
                    .map(|p| p.global_origin)
                    .unwrap_or((0, 0));
                let v = mem.read_i16(pt).wrapping_sub(oy);
                let h = mem.read_i16(pt + 2).wrapping_sub(ox);
                mem.write_u16(pt, v as u16);
                mem.write_u16(pt + 2, h as u16);
            }
            Ok(())
        }

        // --- Regions & Clipping ---
        "NewRgn" => match QuickDrawState::alloc_region(mem, MacRect::default()) {
            Ok(h) => {
                cpu.r[3] = h;
                Ok(())
            }
            Err(e) => Err(e),
        },
        "DisposeRgn" => {
            if cpu.r[3] != 0 {
                mem.free_handle(cpu.r[3]);
            }
            Ok(())
        }
        "GetGrayRgn" => match shim.qd.ensure_gray_rgn(mem) {
            Ok(h) => {
                cpu.r[3] = h;
                Ok(())
            }
            Err(e) => Err(e),
        },
        "OpenRgn" => {
            shim.qd.open_rgn_bbox = Some(MacRect::default());
            Ok(())
        }
        "CloseRgn" => {
            let bbox = shim.qd.open_rgn_bbox.take().unwrap_or_default();
            QuickDrawState::set_region_bbox(mem, cpu.r[3], bbox);
            Ok(())
        }
        "SetEmptyRgn" => {
            QuickDrawState::set_region_bbox(mem, cpu.r[3], MacRect::default());
            Ok(())
        }
        "EmptyRgn" => {
            let empty = QuickDrawState::region_bbox(mem, cpu.r[3]).is_empty();
            cpu.r[3] = if empty { 1 } else { 0 };
            Ok(())
        }
        "SetRectRgn" => {
            let r = MacRect {
                top: cpu.r[5] as i16,
                left: cpu.r[4] as i16,
                bottom: cpu.r[7] as i16,
                right: cpu.r[6] as i16,
            };
            QuickDrawState::set_region_bbox(mem, cpu.r[3], r);
            Ok(())
        }
        "RectRgn" => {
            let r = MacRect::read(mem, cpu.r[4]);
            QuickDrawState::set_region_bbox(mem, cpu.r[3], r);
            Ok(())
        }
        "CopyRgn" => {
            let b = QuickDrawState::region_bbox(mem, cpu.r[3]);
            QuickDrawState::set_region_bbox(mem, cpu.r[4], b);
            Ok(())
        }
        "UnionRgn" => {
            let a = QuickDrawState::region_bbox(mem, cpu.r[3]);
            let b = QuickDrawState::region_bbox(mem, cpu.r[4]);
            QuickDrawState::set_region_bbox(mem, cpu.r[5], a.union(&b));
            Ok(())
        }
        "SectRgn" => {
            let a = QuickDrawState::region_bbox(mem, cpu.r[3]);
            let b = QuickDrawState::region_bbox(mem, cpu.r[4]);
            QuickDrawState::set_region_bbox(mem, cpu.r[5], a.intersect(&b));
            Ok(())
        }
        "OffsetRgn" => {
            let mut b = QuickDrawState::region_bbox(mem, cpu.r[3]);
            let dh = cpu.r[4] as i16;
            let dv = cpu.r[5] as i16;
            b.top = b.top.wrapping_add(dv);
            b.left = b.left.wrapping_add(dh);
            b.bottom = b.bottom.wrapping_add(dv);
            b.right = b.right.wrapping_add(dh);
            QuickDrawState::set_region_bbox(mem, cpu.r[3], b);
            Ok(())
        }
        "EqualRgn" => {
            let a = QuickDrawState::region_bbox(mem, cpu.r[3]);
            let b = QuickDrawState::region_bbox(mem, cpu.r[4]);
            let eq = a.top == b.top && a.left == b.left && a.bottom == b.bottom && a.right == b.right;
            cpu.r[3] = if eq { 1 } else { 0 };
            Ok(())
        }
        "GetRegionBounds" => {
            let b = QuickDrawState::region_bbox(mem, cpu.r[3]);
            b.write(mem, cpu.r[4]);
            cpu.r[3] = cpu.r[4];
            Ok(())
        }
        "RectInRgn" => {
            let r = MacRect::read(mem, cpu.r[3]);
            let b = QuickDrawState::region_bbox(mem, cpu.r[4]);
            cpu.r[3] = if r.intersect(&b).is_empty() { 0 } else { 1 };
            Ok(())
        }
        "PtInRgn" => {
            let pt = cpu.r[3];
            let v = (pt >> 16) as i16;
            let h = (pt & 0xFFFF) as i16;
            let r = QuickDrawState::region_bbox(mem, cpu.r[4]);
            cpu.r[3] = if h >= r.left && h < r.right && v >= r.top && v < r.bottom { 1 } else { 0 };
            Ok(())
        }
        "GetClip" => {
            if let Some(p) = shim.qd.ports.get(&shim.qd.cur_port) {
                let b = QuickDrawState::region_bbox(mem, p.clip_rgn);
                QuickDrawState::set_region_bbox(mem, cpu.r[3], b);
            }
            Ok(())
        }
        "SetClip" => {
            if let Some(p) = shim.qd.ports.get(&shim.qd.cur_port) {
                let b = QuickDrawState::region_bbox(mem, cpu.r[3]);
                QuickDrawState::set_region_bbox(mem, p.clip_rgn, b);
            }
            Ok(())
        }
        "ClipRect" => {
            let r = MacRect::read(mem, cpu.r[3]);
            if let Some(p) = shim.qd.ports.get(&shim.qd.cur_port) {
                QuickDrawState::set_region_bbox(mem, p.clip_rgn, r);
            }
            Ok(())
        }

        // --- Palettes & ColorTables ---
        "NewPalette" => {
            let entries = (cpu.r[3] as i16).max(1) as usize;
            match mem.alloc_handle(16 + entries * 16, true) {
                Ok(h) => {
                    shim.qd.palettes.insert(
                        h,
                        PaletteInfo {
                            handle: h,
                            entries: vec![(0, 0, 0); entries],
                        },
                    );
                    cpu.r[3] = h;
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        "DisposePalette" => {
            let h = cpu.r[3];
            shim.qd.palettes.remove(&h);
            if h != 0 {
                mem.free_handle(h);
            }
            Ok(())
        }
        "SetPalette" => {
            if let Some(p) = shim.qd.ports.get_mut(&cpu.r[3]) {
                p.palette = cpu.r[4];
            }
            Ok(())
        }
        "ActivatePalette" | "CTabChanged" => Ok(()),
        "SetEntryColor" => {
            let pal_h = cpu.r[3];
            let idx = cpu.r[4] as i16 as usize;
            let rgb_ptr = cpu.r[5];
            if rgb_ptr != 0 {
                let rgb = (
                    mem.read_u16(rgb_ptr),
                    mem.read_u16(rgb_ptr + 2),
                    mem.read_u16(rgb_ptr + 4),
                );
                if let Some(pal) = shim.qd.palettes.get_mut(&pal_h) {
                    if idx < pal.entries.len() {
                        pal.entries[idx] = rgb;
                    }
                }
            }
            Ok(())
        }
        "GetEntryColor" => {
            let pal_h = cpu.r[3];
            let idx = cpu.r[4] as i16 as usize;
            let rgb_ptr = cpu.r[5];
            if rgb_ptr != 0 {
                let rgb = shim
                    .qd
                    .palettes
                    .get(&pal_h)
                    .and_then(|pal| pal.entries.get(idx).copied())
                    .unwrap_or((0, 0, 0));
                mem.write_u16(rgb_ptr, rgb.0);
                mem.write_u16(rgb_ptr + 2, rgb.1);
                mem.write_u16(rgb_ptr + 4, rgb.2);
            }
            Ok(())
        }
        "Palette2CTab" => {
            let pal_h = cpu.r[3];
            let ctab_h = cpu.r[4];
            if let Some(pal) = shim.qd.palettes.get(&pal_h).cloned() {
                if ctab_h != 0 {
                    let needed = 8 + pal.entries.len() * 8;
                    if let Ok(new_ptr) = mem.alloc_ptr(needed, true) {
                        shim.qd.ct_seed += 1;
                        mem.write_u32(new_ptr, shim.qd.ct_seed);
                        mem.write_u16(new_ptr + 4, 0);
                        mem.write_u16(new_ptr + 6, pal.entries.len().saturating_sub(1) as u16);
                        for (i, &(r, g, b)) in pal.entries.iter().enumerate() {
                            let e = new_ptr + 8 + (i as u32) * 8;
                            mem.write_u16(e, i as u16);
                            mem.write_u16(e + 2, r);
                            mem.write_u16(e + 4, g);
                            mem.write_u16(e + 6, b);
                        }
                        mem.update_handle_ptr(ctab_h, new_ptr);
                    }
                }
            }
            Ok(())
        }
        "GetCTSeed" => {
            shim.qd.ct_seed += 1;
            cpu.r[3] = shim.qd.ct_seed;
            Ok(())
        }

        // --- Fonts & Text metrics (minimal clean defaults) ---
        "TextFont" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.tx_font = cpu.r[3] as i16;
            }
            Ok(())
        }
        "TextFace" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.tx_face = cpu.r[3] as u8;
            }
            Ok(())
        }
        "TextSize" => {
            if let Some(p) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                p.tx_size = cpu.r[3] as i16;
            }
            Ok(())
        }
        "GetPortTextFont" => {
            cpu.r[3] = shim.qd.ports.get(&cpu.r[3]).map(|p| p.tx_font).unwrap_or(0) as i32 as u32;
            Ok(())
        }
        "GetPortTextFace" => {
            cpu.r[3] = shim.qd.ports.get(&cpu.r[3]).map(|p| p.tx_face).unwrap_or(0) as u32;
            Ok(())
        }
        "GetPortTextSize" => {
            cpu.r[3] = shim.qd.ports.get(&cpu.r[3]).map(|p| p.tx_size).unwrap_or(12) as i32 as u32;
            Ok(())
        }
        "GetFNum" => {
            let name = if cpu.r[3] != 0 { mem.read_pstr(cpu.r[3]) } else { String::new() };
            let fid = shim.qd.fonts.get_fnum(&name);
            let out_ptr = cpu.r[4];
            if out_ptr != 0 {
                mem.write_u16(out_ptr, fid as u16);
            }
            if shim.log_qd {
                eprintln!("  [QD #{:05}] GetFNum({name:?}) -> {fid}", shim.call_count);
            }
            Ok(())
        }
        "GetFontInfo" => {
            let info_ptr = cpu.r[3];
            let (font, face, sz) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| (p.tx_font, p.tx_face, p.tx_size))
                .unwrap_or((0, 0, 12));
            let (ascent, descent, wid_max, leading) = shim.qd.fonts.font_info(font, face, sz);
            if info_ptr != 0 {
                mem.write_u16(info_ptr, ascent as u16);
                mem.write_u16(info_ptr + 2, descent as u16);
                mem.write_u16(info_ptr + 4, wid_max as u16);
                mem.write_u16(info_ptr + 6, leading as u16);
            }
            Ok(())
        }
        "CharWidth" => {
            let ch = (cpu.r[3] & 0xFF) as u8;
            let (font, face, sz) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| (p.tx_font, p.tx_face, p.tx_size))
                .unwrap_or((0, 0, 12));
            let w = shim.qd.fonts.char_width(font, face, sz, ch);
            cpu.r[3] = w as i32 as u32;
            Ok(())
        }
        "TextWidth" => {
            // short TextWidth(const void *textBuf, short firstByte, short byteCount)
            let buf_ptr = cpu.r[3];
            let first = (cpu.r[4] as i16).max(0) as u32;
            let count = (cpu.r[5] as i16).max(0) as usize;
            let (font, face, sz) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| (p.tx_font, p.tx_face, p.tx_size))
                .unwrap_or((0, 0, 12));
            let w = if buf_ptr != 0 && count > 0 {
                if let Ok(bytes) = mem.read_slice(buf_ptr.wrapping_add(first), count).map(|s| s.to_vec()) {
                    shim.qd.fonts.text_width(font, face, sz, &bytes)
                } else {
                    0
                }
            } else {
                0
            };
            cpu.r[3] = w as i32 as u32;
            Ok(())
        }
        "StringWidth" => {
            let pstr_ptr = cpu.r[3];
            let (font, face, sz) = shim
                .qd
                .ports
                .get(&shim.qd.cur_port)
                .map(|p| (p.tx_font, p.tx_face, p.tx_size))
                .unwrap_or((0, 0, 12));
            let w = if pstr_ptr != 0 {
                let len = mem.read_u8(pstr_ptr) as usize;
                if len > 0 {
                    if let Ok(bytes) = mem.read_slice(pstr_ptr.wrapping_add(1), len).map(|s| s.to_vec()) {
                        shim.qd.fonts.text_width(font, face, sz, &bytes)
                    } else {
                        0
                    }
                } else {
                    0
                }
            } else {
                0
            };
            cpu.r[3] = w as i32 as u32;
            Ok(())
        }
        "DrawText" => {
            // void DrawText(const void *textBuf, short firstByte, short byteCount)
            let buf_ptr = cpu.r[3];
            let first = (cpu.r[4] as i16).max(0) as u32;
            let count = (cpu.r[5] as i16).max(0) as usize;
            if buf_ptr != 0 && count > 0 {
                if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                    if let Ok(bytes) = mem.read_slice(buf_ptr.wrapping_add(first), count).map(|s| s.to_vec()) {
                        if shim.log_qd {
                            eprintln!(
                                "  [QD #{:05}] DrawText({:?}, pos=({},{}), sz={}, face={}, fg={:?})",
                                shim.call_count,
                                String::from_utf8_lossy(&bytes),
                                port.pen_h,
                                port.pen_v,
                                port.tx_size,
                                port.tx_face,
                                port.fg_rgb
                            );
                        }
                        let adv = shim.qd.fonts.draw_text_in_port(
                            &port,
                            mem,
                            &bytes,
                            port.pen_h,
                            port.pen_v,
                            None,
                        );
                        if let Some(pmut) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                            pmut.pen_h = pmut.pen_h.wrapping_add(adv);
                        }
                        if port.fb_ptr == shim.qd.screen_fb_ptr {
                            shim.qd.screen_dirty = true;
                        }
                        shim.qd.draw_count += 1;
                    }
                }
            }
            Ok(())
        }
        "DrawString" => {
            // void DrawString(ConstStr255Param s)
            let pstr_ptr = cpu.r[3];
            if pstr_ptr != 0 {
                let len = mem.read_u8(pstr_ptr) as usize;
                if len > 0 {
                    if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                        if let Ok(bytes) = mem.read_slice(pstr_ptr.wrapping_add(1), len).map(|s| s.to_vec()) {
                            let adv = shim.qd.fonts.draw_text_in_port(
                                &port,
                                mem,
                                &bytes,
                                port.pen_h,
                                port.pen_v,
                                None,
                            );
                            if let Some(pmut) = shim.qd.ports.get_mut(&shim.qd.cur_port) {
                                pmut.pen_h = pmut.pen_h.wrapping_add(adv);
                            }
                            shim.qd.draw_count += 1;
                        }
                    }
                }
            }
            Ok(())
        }
        "TETextBox" => {
            // void TETextBox(const void *text, long length, const Rect *box, short just)
            let text_ptr = cpu.r[3];
            let len = (cpu.r[4] as i32).max(0) as usize;
            let box_rect = MacRect::read(mem, cpu.r[5]);
            let just = cpu.r[6] as i16;
            if let Some(port) = shim.qd.ports.get(&shim.qd.cur_port).cloned() {
                fill_rect_in_port(&port, mem, box_rect, port.bg_rgb);
                if text_ptr != 0 && len > 0 {
                    if let Ok(bytes) = mem.read_slice(text_ptr, len).map(|s| s.to_vec()) {
                        shim.qd.fonts.draw_te_text_box(&port, mem, &bytes, box_rect, just);
                    }
                }
                if port.fb_ptr == shim.qd.screen_fb_ptr {
                    shim.qd.mark_screen_dirty_all();
                }
                shim.qd.draw_count += 1;
            }
            Ok(())
        }
        "SetOutlinePreferred" => Ok(()),
        "IsOutline" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "GetQDGlobalsArrow" => {
            // Cursor *GetQDGlobalsArrow(Cursor *arrow) — 68 bytes
            let dst = cpu.r[3];
            cpu.r[3] = dst;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
