use std::collections::HashMap;
use std::path::Path;

use ab_glyph::{Font, FontArc, PxScale, ScaleFont};
use ppc_runtime::GuestMemory;

use crate::qd::{MacRect, PortInfo, QuickDrawState};

/// Classic Mac QuickDraw font family IDs we map onto macOS system TrueType fonts.
pub const FONT_SYSTEM: i16 = 0; // Chicago / Charcoal -> Arial Bold
pub const FONT_GENEVA: i16 = 3;
pub const FONT_MONACO: i16 = 4;
pub const FONT_TIMES: i16 = 20;
pub const FONT_HELVETICA: i16 = 21;
pub const FONT_COURIER: i16 = 22;
pub const FONT_COMIC_SANS: i16 = 100;

#[derive(Clone)]
struct CachedGlyph {
    dx: i32,
    dy: i32,
    w: usize,
    h: usize,
    advance: f32,
    /// Tightly packed `w * h` coverage alpha values in `0..=255`.
    cov: Vec<u8>,
}

#[derive(Default)]
pub struct FontCache {
    initialized: bool,
    sans_regular: Option<FontArc>,
    sans_bold: Option<FontArc>,
    geneva: Option<FontArc>,
    comic_regular: Option<FontArc>,
    comic_bold: Option<FontArc>,
    mono_regular: Option<FontArc>,
    mono_bold: Option<FontArc>,
    serif_regular: Option<FontArc>,
    serif_bold: Option<FontArc>,
    name_to_id: HashMap<String, i16>,
    /// Pre-rasterized glyph bitmap cache keyed by `(tx_font, bold, tx_size, mac_roman_byte)`.
    glyph_cache: HashMap<(i16, bool, i16, u8), CachedGlyph>,
}

fn load_font_file(path: &str) -> Option<FontArc> {
    let data = std::fs::read(Path::new(path)).ok()?;
    FontArc::try_from_vec(data).ok()
}

impl FontCache {
    fn ensure_loaded(&mut self) {
        if self.initialized {
            return;
        }
        self.initialized = true;
        self.sans_regular = load_font_file("/System/Library/Fonts/Supplemental/Arial.ttf")
            .or_else(|| load_font_file("/System/Library/Fonts/Geneva.ttf"));
        self.sans_bold = load_font_file("/System/Library/Fonts/Supplemental/Arial Bold.ttf")
            .or_else(|| self.sans_regular.clone());
        self.geneva = load_font_file("/System/Library/Fonts/Geneva.ttf")
            .or_else(|| self.sans_regular.clone());
        self.comic_regular = load_font_file("/System/Library/Fonts/Supplemental/Comic Sans MS.ttf")
            .or_else(|| self.sans_regular.clone());
        self.comic_bold =
            load_font_file("/System/Library/Fonts/Supplemental/Comic Sans MS Bold.ttf")
                .or_else(|| self.comic_regular.clone());
        self.mono_regular = load_font_file("/System/Library/Fonts/Supplemental/Courier New.ttf")
            .or_else(|| load_font_file("/System/Library/Fonts/Monaco.ttf"))
            .or_else(|| self.sans_regular.clone());
        self.mono_bold =
            load_font_file("/System/Library/Fonts/Supplemental/Courier New Bold.ttf")
                .or_else(|| self.mono_regular.clone());
        self.serif_regular =
            load_font_file("/System/Library/Fonts/Supplemental/Times New Roman.ttf")
                .or_else(|| self.sans_regular.clone());
        self.serif_bold =
            load_font_file("/System/Library/Fonts/Supplemental/Times New Roman Bold.ttf")
                .or_else(|| self.serif_regular.clone());
    }

    pub fn get_fnum(&mut self, name: &str) -> i16 {
        self.ensure_loaded();
        let lower = name.trim().to_ascii_lowercase();
        if let Some(&id) = self.name_to_id.get(&lower) {
            return id;
        }
        let id = if lower.contains("comic") {
            FONT_COMIC_SANS
        } else if lower.contains("courier") {
            FONT_COURIER
        } else if lower.contains("monaco") || lower.contains("menlo") {
            FONT_MONACO
        } else if lower.contains("times") {
            FONT_TIMES
        } else if lower.contains("geneva") {
            FONT_GENEVA
        } else if lower.contains("chicago") || lower.contains("charcoal") {
            FONT_SYSTEM
        } else {
            FONT_HELVETICA
        };
        self.name_to_id.insert(lower, id);
        id
    }

    fn select_font(&mut self, tx_font: i16, tx_face: u8) -> Option<FontArc> {
        self.ensure_loaded();
        let bold = (tx_face & 0x01) != 0;
        let chosen = match tx_font {
            FONT_COMIC_SANS => {
                if bold {
                    self.comic_bold.as_ref()
                } else {
                    self.comic_regular.as_ref()
                }
            }
            FONT_COURIER | FONT_MONACO => {
                if bold {
                    self.mono_bold.as_ref()
                } else {
                    self.mono_regular.as_ref()
                }
            }
            FONT_TIMES => {
                if bold {
                    self.serif_bold.as_ref()
                } else {
                    self.serif_regular.as_ref()
                }
            }
            FONT_GENEVA => {
                if bold {
                    self.sans_bold.as_ref()
                } else {
                    self.geneva.as_ref()
                }
            }
            FONT_SYSTEM => self.sans_bold.as_ref(),
            _ => {
                if bold {
                    self.sans_bold.as_ref()
                } else {
                    self.sans_regular.as_ref()
                }
            }
        };
        chosen.or(self.sans_regular.as_ref()).cloned()
    }

    /// Classic Mac QuickDraw uses 72 DPI (1 point == 1 pixel em-square).
    fn mac_px_scale(font: &FontArc, tx_size: i16) -> PxScale {
        let pt = if tx_size <= 0 { 12.0 } else { tx_size as f32 };
        let upem = font.units_per_em().unwrap_or(1000.0);
        let h_unscaled = font.height_unscaled();
        PxScale::from((pt * (h_unscaled / upem)).max(6.0))
    }

    pub fn font_info(&mut self, tx_font: i16, tx_face: u8, tx_size: i16) -> (i16, i16, i16, i16) {
        if let Some(font) = self.select_font(tx_font, tx_face) {
            let scale = Self::mac_px_scale(&font, tx_size);
            let sf = font.as_scaled(scale);
            let ascent = sf.ascent().ceil().max(1.0) as i16;
            let descent = (-sf.descent()).ceil().max(1.0) as i16;
            let wid_max = sf
                .h_advance(font.glyph_id('W'))
                .max(sf.h_advance(font.glyph_id('M')))
                .ceil()
                .max(4.0) as i16;
            let leading = sf.line_gap().ceil().max(1.0) as i16;
            (ascent, descent, wid_max, leading)
        } else {
            let sz = tx_size.max(8);
            ((sz * 3) / 4, (sz / 4).max(1), (sz * 2) / 3, 2)
        }
    }

    fn get_or_rasterize_glyph(
        &mut self,
        tx_font: i16,
        tx_face: u8,
        tx_size: i16,
        ch: u8,
    ) -> Option<CachedGlyph> {
        let bold = (tx_face & 0x01) != 0;
        let key = (tx_font, bold, tx_size, ch);
        if let Some(g) = self.glyph_cache.get(&key) {
            return Some(g.clone());
        }
        let font = self.select_font(tx_font, tx_face)?;
        let scale = Self::mac_px_scale(&font, tx_size);
        let sf = font.as_scaled(scale);
        let c = mac_roman_to_char(ch);
        let gid = font.glyph_id(c);
        let advance = sf.h_advance(gid);

        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(0.0, 0.0));
        let cached = if let Some(outlined) = font.outline_glyph(glyph) {
            let bb = outlined.px_bounds();
            let dx = bb.min.x.floor() as i32;
            let dy = bb.min.y.floor() as i32;
            let w = (bb.width().ceil() as i32).max(1) as usize;
            let h = (bb.height().ceil() as i32).max(1) as usize;
            let mut cov = vec![0u8; w * h];
            outlined.draw(|rx, ry, c_val| {
                let x = rx as usize;
                let y = ry as usize;
                if x < w && y < h && c_val > 0.04 {
                    cov[y * w + x] = (c_val.clamp(0.0, 1.0) * 255.0).round() as u8;
                }
            });
            CachedGlyph {
                dx,
                dy,
                w,
                h,
                advance,
                cov,
            }
        } else {
            CachedGlyph {
                dx: 0,
                dy: 0,
                w: 0,
                h: 0,
                advance,
                cov: Vec::new(),
            }
        };
        self.glyph_cache.insert(key, cached.clone());
        Some(cached)
    }

    pub fn char_width(&mut self, tx_font: i16, tx_face: u8, tx_size: i16, ch: u8) -> i16 {
        if let Some(g) = self.get_or_rasterize_glyph(tx_font, tx_face, tx_size, ch) {
            g.advance.round() as i16
        } else {
            (tx_size.max(8) * 2) / 3
        }
    }

    pub fn text_width(&mut self, tx_font: i16, tx_face: u8, tx_size: i16, bytes: &[u8]) -> i16 {
        let mut x = 0.0f32;
        for &b in bytes {
            if let Some(g) = self.get_or_rasterize_glyph(tx_font, tx_face, tx_size, b) {
                x += g.advance;
            } else {
                x += ((tx_size.max(8) * 2) / 3) as f32;
            }
        }
        x.round() as i16
    }

    /// Rasterize Mac Roman `bytes` into `port` at `(pen_h, pen_v)` (baseline!) using `port.fg_rgb`.
    /// Returns the horizontal advance to add to `port.pen_h`.
    pub fn draw_text_in_port(
        &mut self,
        port: &PortInfo,
        mem: &mut GuestMemory,
        bytes: &[u8],
        pen_h: i16,
        pen_v: i16,
        extra_clip: Option<MacRect>,
    ) -> i16 {
        if bytes.is_empty() || port.fb_ptr == 0 {
            return 0;
        }
        let clip_rgn = QuickDrawState::region_bbox(mem, port.clip_rgn);
        let mut clip = port.bounds.intersect(&clip_rgn);
        if let Some(ec) = extra_clip {
            clip = clip.intersect(&ec);
        }
        if clip.is_empty() {
            return self.text_width(port.tx_font, port.tx_face, port.tx_size, bytes);
        }

        let ox = port.bounds.left as i32;
        let oy = port.bounds.top as i32;
        let rb = port.row_bytes as usize;

        let fg_r = (port.fg_rgb.0 >> 8) as u32;
        let fg_g = (port.fg_rgb.1 >> 8) as u32;
        let fg_b = (port.fg_rgb.2 >> 8) as u32;
        let fg555 = ((((fg_r >> 3) & 0x1F) << 10)
            | (((fg_g >> 3) & 0x1F) << 5)
            | ((fg_b >> 3) & 0x1F)) as u16;
        let fg32 = 0xFF00_0000 | (fg_r << 16) | (fg_g << 8) | fg_b;

        let clip_l = clip.left as i32;
        let clip_r = clip.right as i32;
        let clip_t = clip.top as i32;
        let clip_b = clip.bottom as i32;

        let mut cursor_x = pen_h as f32;
        let baseline_y = pen_v as i32;

        for &b in bytes {
            let Some(g) = self.get_or_rasterize_glyph(port.tx_font, port.tx_face, port.tx_size, b)
            else {
                continue;
            };
            if g.w > 0 && g.h > 0 {
                let gx0 = cursor_x.round() as i32 + g.dx;
                let gy0 = baseline_y + g.dy;
                let rx_start = (clip_l - gx0).max(0) as usize;
                let rx_end = (clip_r - gx0).min(g.w as i32).max(0) as usize;
                let ry_start = (clip_t - gy0).max(0) as usize;
                let ry_end = (clip_b - gy0).min(g.h as i32).max(0) as usize;

                if rx_start < rx_end && ry_start < ry_end {
                    match port.depth {
                        16 => {
                            for ry in ry_start..ry_end {
                                let by = (gy0 + ry as i32 - oy) as usize;
                                let row_off = ry * g.w;
                                let row_base = port.fb_ptr + (by * rb) as u32;
                                for rx in rx_start..rx_end {
                                    let a = g.cov[row_off + rx] as u32;
                                    if a == 0 {
                                        continue;
                                    }
                                    let bx = (gx0 + rx as i32 - ox) as usize;
                                    let addr = row_base + (bx * 2) as u32;
                                    if a >= 250 {
                                        mem.write_u16(addr, fg555);
                                    } else {
                                        let inv_a = 255 - a;
                                        let dst = mem.read_u16(addr);
                                        let dr = (((dst >> 10) & 0x1F) as u32) * 255 / 31;
                                        let dg = (((dst >> 5) & 0x1F) as u32) * 255 / 31;
                                        let db = ((dst & 0x1F) as u32) * 255 / 31;
                                        let rr = (fg_r * a + dr * inv_a) / 255;
                                        let rg = (fg_g * a + dg * inv_a) / 255;
                                        let rb_c = (fg_b * a + db * inv_a) / 255;
                                        let out = (((rr >> 3) & 0x1F) << 10)
                                            | (((rg >> 3) & 0x1F) << 5)
                                            | ((rb_c >> 3) & 0x1F);
                                        mem.write_u16(addr, out as u16);
                                    }
                                }
                            }
                        }
                        32 => {
                            for ry in ry_start..ry_end {
                                let by = (gy0 + ry as i32 - oy) as usize;
                                let row_off = ry * g.w;
                                let row_base = port.fb_ptr + (by * rb) as u32;
                                for rx in rx_start..rx_end {
                                    let a = g.cov[row_off + rx] as u32;
                                    if a == 0 {
                                        continue;
                                    }
                                    let bx = (gx0 + rx as i32 - ox) as usize;
                                    let addr = row_base + (bx * 4) as u32;
                                    if a >= 250 {
                                        mem.write_u32(addr, fg32);
                                    } else {
                                        let inv_a = 255 - a;
                                        let dst = mem.read_u32(addr);
                                        let dr = (dst >> 16) & 0xFF;
                                        let dg = (dst >> 8) & 0xFF;
                                        let db = dst & 0xFF;
                                        let rr = (fg_r * a + dr * inv_a) / 255;
                                        let rg = (fg_g * a + dg * inv_a) / 255;
                                        let rb_c = (fg_b * a + db * inv_a) / 255;
                                        mem.write_u32(
                                            addr,
                                            0xFF00_0000 | (rr << 16) | (rg << 8) | rb_c,
                                        );
                                    }
                                }
                            }
                        }
                        8 => {
                            let val = if fg_r + fg_g + fg_b < 384 { 255u8 } else { 0u8 };
                            for ry in ry_start..ry_end {
                                let by = (gy0 + ry as i32 - oy) as usize;
                                let row_off = ry * g.w;
                                let row_base = port.fb_ptr + (by * rb) as u32;
                                for rx in rx_start..rx_end {
                                    if g.cov[row_off + rx] >= 128 {
                                        let bx = (gx0 + rx as i32 - ox) as usize;
                                        mem.write_u8(row_base + bx as u32, val);
                                    }
                                }
                            }
                        }
                        1 => {
                            let set = fg_r + fg_g + fg_b < 384;
                            for ry in ry_start..ry_end {
                                let by = (gy0 + ry as i32 - oy) as usize;
                                let row_off = ry * g.w;
                                for rx in rx_start..rx_end {
                                    if g.cov[row_off + rx] >= 128 {
                                        let bx = (gx0 + rx as i32 - ox) as usize;
                                        let addr = port.fb_ptr + (by * rb + bx / 8) as u32;
                                        let byte = mem.read_u8(addr);
                                        let bit_mask = 1u8 << (7 - (bx & 7));
                                        mem.write_u8(
                                            addr,
                                            if set { byte | bit_mask } else { byte & !bit_mask },
                                        );
                                    }
                                }
                            }
                        }
                        _ => {}
                    }
                }
            }
            cursor_x += g.advance;
        }

        let adv = (cursor_x - pen_h as f32).round() as i16;

        // Underline style (tx_face & 0x04)
        if (port.tx_face & 0x04) != 0 && adv > 0 {
            let uy = pen_v as i32 + 2;
            if uy >= clip.top as i32 && uy < clip.bottom as i32 {
                let x0 = (pen_h as i32).max(clip.left as i32);
                let x1 = ((pen_h + adv) as i32).min(clip.right as i32);
                let by = (uy - oy) as usize;
                let pix555 = (((fg_r >> 3) & 0x1F) << 10)
                    | (((fg_g >> 3) & 0x1F) << 5)
                    | ((fg_b >> 3) & 0x1F);
                for px in x0..x1 {
                    let bx = (px - ox) as usize;
                    if port.depth == 16 {
                        mem.write_u16(port.fb_ptr + (by * rb + bx * 2) as u32, pix555 as u16);
                    } else if port.depth == 32 {
                        mem.write_u32(
                            port.fb_ptr + (by * rb + bx * 4) as u32,
                            0xFF00_0000 | (fg_r << 16) | (fg_g << 8) | fg_b,
                        );
                    }
                }
            }
        }

        adv
    }

    /// Classic Mac TextEdit `TETextBox(text, len, box_rect, just)` with word-wrapping and alignment.
    pub fn draw_te_text_box(
        &mut self,
        port: &PortInfo,
        mem: &mut GuestMemory,
        bytes: &[u8],
        box_rect: MacRect,
        just: i16,
    ) {
        if box_rect.is_empty() {
            return;
        }
        let (ascent, descent, _wid_max, leading) =
            self.font_info(port.tx_font, port.tx_face, port.tx_size);
        let line_height = (ascent + descent + leading).max(8);
        let max_w = (box_rect.width() as i16).max(1);

        // Word-wrap paragraphs split by CR/LF
        let mut lines: Vec<Vec<u8>> = Vec::new();
        for para in bytes.split(|&b| b == b'\r' || b == b'\n') {
            if para.is_empty() {
                lines.push(Vec::new());
                continue;
            }
            let mut cur: Vec<u8> = Vec::new();
            for word in para.split(|&b| b == b' ') {
                let mut candidate = cur.clone();
                if !candidate.is_empty() {
                    candidate.push(b' ');
                }
                candidate.extend_from_slice(word);
                let w = self.text_width(port.tx_font, port.tx_face, port.tx_size, &candidate);
                if !cur.is_empty() && w > max_w {
                    lines.push(cur);
                    cur = word.to_vec();
                } else {
                    cur = candidate;
                }
            }
            lines.push(cur);
        }

        let mut baseline_y = box_rect.top.saturating_add(ascent);
        for line in lines {
            if baseline_y - ascent >= box_rect.bottom {
                break;
            }
            let line_w = self.text_width(port.tx_font, port.tx_face, port.tx_size, &line);
            let start_x = match just {
                1 => box_rect.left + ((box_rect.width() as i16 - line_w) / 2), // teCenter
                -1 => box_rect.right - line_w,                                 // teFlushRight
                _ => box_rect.left,                                            // teFlushLeft / default
            };
            self.draw_text_in_port(port, mem, &line, start_x, baseline_y, Some(box_rect));
            baseline_y = baseline_y.saturating_add(line_height);
        }
    }
}

fn mac_roman_to_char(b: u8) -> char {
    if b < 0x80 {
        return b as char;
    }
    match b {
        0xA5 => '\u{2022}', // bullet
        0xA8 => '\u{00AE}', // ®
        0xA9 => '\u{00A9}', // ©
        0xAA => '\u{2122}', // ™
        0xC9 => '\u{2026}', // …
        0xD0 => '\u{2013}', // –
        0xD1 => '\u{2014}', // —
        0xD2 => '\u{201C}', // “
        0xD3 => '\u{201D}', // ”
        0xD4 => '\u{2018}', // ‘
        0xD5 => '\u{2019}', // ’
        _ => b as char,
    }
}
