//! Native Rust HLE accelerations for SPT's hottest software pixel-blitting loops:
//! - `0x0023a5d0` (`sub_13a5d0`): single RGB555 pixel alpha-blend
//! - `0x0023a7d0` (`sub_13a7d0`): RLE alpha-blended sprite blitter (translucent SpongeBob hands)
//! - `0x00214080` (`sub_114080`): unclipped 8-bit palettized RLE sprite blitter
//! - `0x002149e0` (`sub_1149e0`): clipped 8-bit palettized RLE sprite blitter
//!
//! Each override is bit-for-bit faithful to the lifted PowerPC routine in `SPT`,
//! eliminating tens of thousands of per-pixel guest instructions during typing and minigames.

use ppc_runtime::{GuestMemory, Runtime, RuntimeError};

/// Register bit-for-bit native fast paths for SPT's hottest blitting routines.
/// Call this right after `spt_recomp::register_all(&mut rt)`.
pub fn register_fast_hooks(rt: &mut Runtime) {
    rt.register_function(0x0023a5d0, fast_blend_rgb555_pixel);
    rt.register_function(0x0023a7d0, fast_rle_alpha_blit);
    rt.register_function(0x00214080, fast_rle_pal8_unclipped);
    rt.register_function(0x002149e0, fast_rle_pal8_clipped);
}

#[inline(always)]
fn blend_pixel_masks(
    src: u32,
    dst: u32,
    alpha: u32,
    r_mask: u32,
    g_mask: u32,
    b_mask: u32,
) -> u16 {
    let sb = src & b_mask;
    let db = dst & b_mask;
    let b = db.wrapping_add(alpha.wrapping_mul(sb.wrapping_sub(db)) >> 8) & b_mask;

    let sr = src & r_mask;
    let dr = dst & r_mask;
    let r = dr.wrapping_add(alpha.wrapping_mul(sr.wrapping_sub(dr)) >> 8) & r_mask;

    let sg = src & g_mask;
    let dg = dst & g_mask;
    let g = dg.wrapping_add(alpha.wrapping_mul(sg.wrapping_sub(dg)) >> 8) & g_mask;

    (r | g | b) as u16
}

/// Read SPT's 256-entry RGB555 palette LUT (`*(*(TOC - 0x7254))`) into a local array once per sprite.
#[inline]
fn load_pal8_lut(mem: &GuestMemory, toc: u32) -> [u16; 256] {
    let mut lut = [0u16; 256];
    let lut_holder = mem.read_u32(toc.wrapping_add(0xffff_8dac));
    let lut_ptr = mem.read_u32(lut_holder);
    if lut_ptr != 0 {
        if let Ok(raw) = mem.read_slice(lut_ptr, 256 * 4) {
            for i in 0..256 {
                // Each 32-bit LUT slot stores `(rgb555 << 16) | rgb555`; low 16 bits are the pixel.
                lut[i] = u16::from_be_bytes([raw[i * 4 + 2], raw[i * 4 + 3]]);
            }
        }
    }
    lut
}

/// Skip one complete row of `width` pixels in SPT's 8-bit palettized RLE stream.
#[inline]
fn skip_pal8_rle_row(mem: &GuestMemory, mut rle_ptr: u32, width: i32) -> u32 {
    let mut rem = width;
    while rem > 0 {
        let op = mem.read_u8(rle_ptr);
        rle_ptr = rle_ptr.wrapping_add(1);
        if op == 0 {
            let count = mem.read_u8(rle_ptr) as i32;
            rle_ptr = rle_ptr.wrapping_add(1);
            rem -= count;
        } else if op == 255 {
            let count = mem.read_u8(rle_ptr.wrapping_add(1)) as i32;
            rle_ptr = rle_ptr.wrapping_add(2);
            rem -= count;
        } else {
            let count = op as i32;
            rle_ptr = rle_ptr.wrapping_add(count as u32);
            rem -= count;
        }
    }
    rle_ptr
}

/// Decode one row of `width` pixels from SPT's 8-bit palettized RLE stream into `dst_row_ptr`
/// advancing by `px_step` bytes per pixel (`+2` left-to-right, `-2` right-to-left, or `±row_stride`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn blit_pal8_rle_row_unclipped(
    mem: &mut GuestMemory,
    mut rle_ptr: u32,
    mut dst_ptr: u32,
    px_step: i32,
    width: i32,
    lut: &[u16; 256],
    span_buf: &mut Vec<u8>,
) -> u32 {
    let mut rem = width;
    while rem > 0 {
        let op = mem.read_u8(rle_ptr);
        rle_ptr = rle_ptr.wrapping_add(1);
        if op == 0 {
            let count = mem.read_u8(rle_ptr) as i32;
            rle_ptr = rle_ptr.wrapping_add(1);
            dst_ptr = dst_ptr.wrapping_add((count * px_step) as u32);
            rem -= count;
        } else if op == 255 {
            let color_idx = mem.read_u8(rle_ptr) as usize;
            let count = mem.read_u8(rle_ptr.wrapping_add(1)) as i32;
            rle_ptr = rle_ptr.wrapping_add(2);
            let pix = lut[color_idx];
            if px_step == 2 && count > 0 {
                let bytes = pix.to_be_bytes();
                let n = count as usize;
                span_buf.resize(n * 2, 0);
                for c in span_buf.chunks_exact_mut(2) {
                    c[0] = bytes[0];
                    c[1] = bytes[1];
                }
                let _ = mem.write_slice(dst_ptr, span_buf);
                dst_ptr = dst_ptr.wrapping_add((n * 2) as u32);
            } else {
                for _ in 0..count {
                    mem.write_u16(dst_ptr, pix);
                    dst_ptr = dst_ptr.wrapping_add(px_step as u32);
                }
            }
            rem -= count;
        } else {
            let count = op as i32;
            let n = count as usize;
            if px_step == 2 {
                if let Ok(src_slice) = mem.read_slice(rle_ptr, n) {
                    span_buf.clear();
                    span_buf.reserve(n * 2);
                    for &idx in src_slice {
                        let b = lut[idx as usize].to_be_bytes();
                        span_buf.push(b[0]);
                        span_buf.push(b[1]);
                    }
                    let _ = mem.write_slice(dst_ptr, span_buf);
                }
                rle_ptr = rle_ptr.wrapping_add(n as u32);
                dst_ptr = dst_ptr.wrapping_add((n * 2) as u32);
            } else {
                for _ in 0..count {
                    let idx = mem.read_u8(rle_ptr) as usize;
                    rle_ptr = rle_ptr.wrapping_add(1);
                    mem.write_u16(dst_ptr, lut[idx]);
                    dst_ptr = dst_ptr.wrapping_add(px_step as u32);
                }
            }
            rem -= count;
        }
    }
    rle_ptr
}

/// Decode one row of `width` pixels from SPT's 8-bit palettized RLE stream with 1D clipping along
/// the pixel axis (`coord` steps by `coord_step = ±1`, writing only while `clip_min <= coord < clip_max`).
#[inline]
#[allow(clippy::too_many_arguments)]
fn blit_pal8_rle_row_clipped(
    mem: &mut GuestMemory,
    mut rle_ptr: u32,
    mut dst_ptr: u32,
    px_step: i32,
    mut coord: i32,
    coord_step: i32,
    clip_min: i32,
    clip_max: i32,
    width: i32,
    lut: &[u16; 256],
    span_buf: &mut Vec<u8>,
) -> u32 {
    let mut rem = width;
    while rem > 0 {
        let op = mem.read_u8(rle_ptr);
        rle_ptr = rle_ptr.wrapping_add(1);
        if op == 0 {
            let count = mem.read_u8(rle_ptr) as i32;
            rle_ptr = rle_ptr.wrapping_add(1);
            dst_ptr = dst_ptr.wrapping_add((count * px_step) as u32);
            coord += count * coord_step;
            rem -= count;
        } else if op == 255 {
            let color_idx = mem.read_u8(rle_ptr) as usize;
            let count = mem.read_u8(rle_ptr.wrapping_add(1)) as i32;
            rle_ptr = rle_ptr.wrapping_add(2);
            let pix = lut[color_idx];
            if coord_step == 1 && px_step == 2 {
                let s0 = coord.max(clip_min);
                let s1 = (coord + count).min(clip_max);
                if s1 > s0 {
                    let n = (s1 - s0) as usize;
                    let bytes = pix.to_be_bytes();
                    span_buf.resize(n * 2, 0);
                    for c in span_buf.chunks_exact_mut(2) {
                        c[0] = bytes[0];
                        c[1] = bytes[1];
                    }
                    let write_ptr = dst_ptr.wrapping_add(((s0 - coord) * 2) as u32);
                    let _ = mem.write_slice(write_ptr, span_buf);
                }
                dst_ptr = dst_ptr.wrapping_add((count * 2) as u32);
                coord += count;
            } else {
                for _ in 0..count {
                    if coord >= clip_min && coord < clip_max {
                        mem.write_u16(dst_ptr, pix);
                    }
                    dst_ptr = dst_ptr.wrapping_add(px_step as u32);
                    coord += coord_step;
                }
            }
            rem -= count;
        } else {
            let count = op as i32;
            if coord_step == 1 && px_step == 2 {
                let s0 = coord.max(clip_min);
                let s1 = (coord + count).min(clip_max);
                if s1 > s0 {
                    let skip = (s0 - coord) as u32;
                    let n = (s1 - s0) as usize;
                    if let Ok(src_slice) = mem.read_slice(rle_ptr.wrapping_add(skip), n) {
                        span_buf.clear();
                        span_buf.reserve(n * 2);
                        for &idx in src_slice {
                            let b = lut[idx as usize].to_be_bytes();
                            span_buf.push(b[0]);
                            span_buf.push(b[1]);
                        }
                        let write_ptr = dst_ptr.wrapping_add(((s0 - coord) * 2) as u32);
                        let _ = mem.write_slice(write_ptr, span_buf);
                    }
                }
                rle_ptr = rle_ptr.wrapping_add(count as u32);
                dst_ptr = dst_ptr.wrapping_add((count * 2) as u32);
                coord += count;
            } else {
                for _ in 0..count {
                    let idx = mem.read_u8(rle_ptr) as usize;
                    rle_ptr = rle_ptr.wrapping_add(1);
                    if coord >= clip_min && coord < clip_max {
                        mem.write_u16(dst_ptr, lut[idx]);
                    }
                    dst_ptr = dst_ptr.wrapping_add(px_step as u32);
                    coord += coord_step;
                }
            }
            rem -= count;
        }
    }
    rle_ptr
}

/// Native replacement for `sub_13a5d0` @ `0x0023a5d0`:
/// `uint16_t *blend_rgb555_pixel(uint16_t src /*r3*/, uint16_t *dst /*r4*/, uint16_t alpha /*r5*/)`
fn fast_blend_rgb555_pixel(rt: &mut Runtime) -> Result<(), RuntimeError> {
    let src = rt.cpu.r[3] & 0xFFFF;
    let dst_ptr = rt.cpu.r[4];
    let alpha = rt.cpu.r[5] & 0xFFFF;

    let mask_tbl = rt.mem.read_u32(rt.cpu.r[2].wrapping_add(0xffff8ea8u32));
    let r_mask = rt.mem.read_u32(mask_tbl);
    let g_mask = rt.mem.read_u32(mask_tbl.wrapping_add(4));
    let b_mask = rt.mem.read_u32(mask_tbl.wrapping_add(8));

    let dst = rt.mem.read_u16(dst_ptr) as u32;
    let out = blend_pixel_masks(src, dst, alpha, r_mask, g_mask, b_mask);
    rt.mem.write_u16(dst_ptr, out);
    rt.cpu.r[3] = dst_ptr.wrapping_add(2);
    Ok(())
}

/// Native replacement for `sub_13a7d0` @ `0x0023a7d0`:
/// RLE alpha-blended sprite blitter used heavily for the translucent SpongeBob typing hands.
fn fast_rle_alpha_blit(rt: &mut Runtime) -> Result<(), RuntimeError> {
    let dst_x = rt.cpu.r[3];
    let dst_y = rt.cpu.r[4];
    let width = rt.cpu.r[5] as i16 as i32;
    let height = rt.cpu.r[6] as i32;
    let rle_base = rt.cpu.r[7];
    let canvas = rt.cpu.r[8];
    let saved_toc = rt.cpu.r[2];

    let saved_sp = rt.cpu.r[1];
    let frame_sp = saved_sp.wrapping_sub(0x70);
    rt.mem.write_u32(frame_sp, saved_sp);
    rt.mem.write_u32(frame_sp.wrapping_add(0x14), saved_toc);
    rt.cpu.r[1] = frame_sp;

    let base_out = frame_sp.wrapping_add(0x44);
    let rb_out = frame_sp.wrapping_add(0x4c);

    // canvas->vtable[+0x1c](canvas, &base_ptr, &row_bytes)
    rt.cpu.r[3] = canvas;
    rt.cpu.r[4] = base_out;
    rt.cpu.r[5] = rb_out;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x1c));
    rt.cpu.lr = 0x0023a810;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;

    let base_ptr = rt.mem.read_u32(base_out);
    let row_bytes = rt.mem.read_u32(rb_out);
    let row_stride = row_bytes & !1;

    let mask_tbl = rt.mem.read_u32(saved_toc.wrapping_add(0xffff8ea8u32));
    let r_mask = rt.mem.read_u32(mask_tbl);
    let g_mask = rt.mem.read_u32(mask_tbl.wrapping_add(4));
    let b_mask = rt.mem.read_u32(mask_tbl.wrapping_add(8));

    let row_offset_pixels = dst_y.wrapping_mul(row_bytes) >> 1;
    let mut dst_row_ptr = base_ptr.wrapping_add(dst_x.wrapping_add(row_offset_pixels).wrapping_mul(2));
    let mut rle_ptr = rle_base.wrapping_add((height as u32).wrapping_mul(4));

    if height > 0 && width > 0 {
        let mut src_buf: Vec<u8> = Vec::with_capacity(2048);
        let mut dst_buf: Vec<u8> = Vec::with_capacity(2048);
        for _row in 0..height {
            let mut rem = width;
            let mut dst_ptr = dst_row_ptr;
            let next_row_ptr = dst_row_ptr.wrapping_add(row_stride);

            while rem != 0 {
                let op = rt.mem.read_u16(rle_ptr);
                rle_ptr = rle_ptr.wrapping_add(2);
                match op {
                    0 => {
                        let count = rt.mem.read_i16(rle_ptr) as i32;
                        rle_ptr = rle_ptr.wrapping_add(2);
                        rem = rem.wrapping_sub(count);
                        dst_ptr = dst_ptr.wrapping_add(((count as u32) << 1) & 0xffff_fffe);
                    }
                    1 => {
                        let count = rt.mem.read_i16(rle_ptr) as i32;
                        rle_ptr = rle_ptr.wrapping_add(2);
                        rem = rem.wrapping_sub(count);
                        let byte_len = (count.max(0) as usize) * 2;
                        if byte_len > 0 {
                            if let Ok(src_slice) = rt.mem.read_slice(rle_ptr, byte_len) {
                                src_buf.clear();
                                src_buf.extend_from_slice(src_slice);
                                let _ = rt.mem.write_slice(dst_ptr, &src_buf);
                            }
                        }
                        let step = (count as u32).wrapping_mul(2);
                        rle_ptr = rle_ptr.wrapping_add(step);
                        dst_ptr = dst_ptr.wrapping_add(step);
                    }
                    2 => {
                        let count = rt.mem.read_i16(rle_ptr) as i32;
                        rle_ptr = rle_ptr.wrapping_add(2);
                        rem = rem.wrapping_sub(count);
                        let n = count.max(0) as usize;
                        if n > 0 {
                            let src_bytes = n * 3;
                            let dst_bytes = n * 2;
                            if let Ok(src_slice) = rt.mem.read_slice(rle_ptr, src_bytes) {
                                src_buf.clear();
                                src_buf.extend_from_slice(src_slice);
                                if let Ok(dst_slice) = rt.mem.read_slice(dst_ptr, dst_bytes) {
                                    dst_buf.clear();
                                    dst_buf.extend_from_slice(dst_slice);
                                    for i in 0..n {
                                        let si = i * 3;
                                        let di = i * 2;
                                        let sp = u16::from_be_bytes([src_buf[si], src_buf[si + 1]]) as u32;
                                        let alpha = src_buf[si + 2] as u32;
                                        let dp = u16::from_be_bytes([dst_buf[di], dst_buf[di + 1]]) as u32;
                                        let out = blend_pixel_masks(sp, dp, alpha, r_mask, g_mask, b_mask)
                                            .to_be_bytes();
                                        dst_buf[di] = out[0];
                                        dst_buf[di + 1] = out[1];
                                    }
                                    let _ = rt.mem.write_slice(dst_ptr, &dst_buf);
                                }
                            }
                            rle_ptr = rle_ptr.wrapping_add(src_bytes as u32);
                            dst_ptr = dst_ptr.wrapping_add(dst_bytes as u32);
                        }
                    }
                    _ => break,
                }
            }
            dst_row_ptr = next_row_ptr;
        }
    }

    // canvas->vtable[+0x20](canvas) (unlock)
    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x20));
    rt.cpu.lr = 0x0023a9b4;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    rt.cpu.r[1] = saved_sp;
    Ok(())
}

/// Native replacement for `sub_114080` @ `0x00214080`:
/// Unclipped 8-bit palettized RLE sprite blitter (all 8 orientation flags).
///
/// Signature:
/// `void sub_114080(int dst_x /*r3*/, int dst_y /*r4*/, const RleSprite *spr /*r5*/,
///                  Canvas *canvas /*r6*/, uint32_t flags /*r7*/)`
fn fast_rle_pal8_unclipped(rt: &mut Runtime) -> Result<(), RuntimeError> {
    let dst_x = rt.cpu.r[3] as i32;
    let mut dst_y = rt.cpu.r[4] as i32;
    let spr_ptr = rt.cpu.r[5];
    let canvas = rt.cpu.r[6];
    let flags = rt.cpu.r[7];
    let saved_toc = rt.cpu.r[2];

    let saved_sp = rt.cpu.r[1];
    let frame_sp = saved_sp.wrapping_sub(0x80);
    rt.mem.write_u32(frame_sp, saved_sp);
    rt.mem.write_u32(frame_sp.wrapping_add(0x14), saved_toc);
    rt.cpu.r[1] = frame_sp;

    // canvas_height = canvas->vtable[+0x0c](canvas)
    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x0c));
    rt.cpu.lr = 0x002140b8;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    let canvas_h = rt.cpu.r[3] as i32;

    if dst_y >= canvas_h {
        rt.cpu.r[1] = saved_sp;
        return Ok(());
    }
    if dst_y < 0 {
        dst_y = 0;
    }

    let mut width = rt.mem.read_i16(spr_ptr.wrapping_add(2)) as i32;
    let height = rt.mem.read_i16(spr_ptr.wrapping_add(4)) as i32;
    let mut y_end = dst_y + height;
    if (flags & 4) != 0 {
        if dst_y + width > canvas_h {
            width -= (dst_y + width) - canvas_h;
        }
    } else if y_end > canvas_h {
        y_end = canvas_h;
    }

    // row_base = sub_1120e0(dst_y, canvas, &row_bytes) (locks canvas)
    let rb_out = frame_sp.wrapping_add(0x48);
    rt.cpu.r[3] = dst_y as u32;
    rt.cpu.r[4] = canvas;
    rt.cpu.r[5] = rb_out;
    rt.cpu.lr = 0x00214128;
    rt.call_guest(0x002120e0)?;
    rt.cpu.r[2] = saved_toc;

    let row_base = rt.cpu.r[3];
    let row_bytes = rt.mem.read_u32(rb_out) as i32;
    let row_stride = row_bytes & !1;
    let base_ptr = row_base.wrapping_add(((dst_x as u32).wrapping_mul(2)) & 0xffff_fffe);
    let mut rle_ptr = spr_ptr.wrapping_add(6);

    if flags <= 7 && width > 0 {
        let lut = load_pal8_lut(&rt.mem, saved_toc);
        let jtbl = rt.mem.read_u32(saved_toc.wrapping_add(0xffff_a0d0));
        let target = rt.mem.read_u32(jtbl.wrapping_add(flags * 4));
        let num_rows = (y_end - dst_y).max(0);
        let mut span_buf: Vec<u8> = Vec::with_capacity(1024);

        let (mut cur_row_ptr, row_step, px_step): (u32, i32, i32) = match target {
            0x00214158 => (base_ptr, row_bytes, 2),
            0x00214314 => (
                base_ptr.wrapping_add(((width - 1) * 2) as u32),
                row_bytes,
                -2,
            ),
            0x002143f8 => (
                base_ptr.wrapping_add(((num_rows - 1) * row_bytes) as u32),
                -row_bytes,
                2,
            ),
            0x002144e4 => (
                base_ptr
                    .wrapping_add(((width - 1) * 2) as u32)
                    .wrapping_add(((num_rows - 1) * row_bytes) as u32),
                -row_bytes,
                -2,
            ),
            0x002145dc => (
                base_ptr.wrapping_add(((num_rows - 1) * 2) as u32),
                -2,
                row_stride,
            ),
            0x002146d0 => (
                base_ptr
                    .wrapping_add(((num_rows - 1) * 2) as u32)
                    .wrapping_add(((width - 1) * row_bytes) as u32),
                -2,
                -row_stride,
            ),
            0x002147d8 => (base_ptr, 2, row_stride),
            0x002148c0 => (
                base_ptr.wrapping_add(((width - 1) * row_bytes) as u32),
                2,
                -row_stride,
            ),
            _ => (0, 0, 0),
        };

        if cur_row_ptr != 0 && num_rows > 0 {
            for _ in 0..num_rows {
                rle_ptr = blit_pal8_rle_row_unclipped(
                    &mut rt.mem,
                    rle_ptr,
                    cur_row_ptr,
                    px_step,
                    width,
                    &lut,
                    &mut span_buf,
                );
                cur_row_ptr = cur_row_ptr.wrapping_add(row_step as u32);
            }
        }
    }

    // canvas->vtable[+0x20](canvas) (unlock)
    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x20));
    rt.cpu.lr = 0x002149c0;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    rt.cpu.r[1] = saved_sp;
    Ok(())
}

/// Native replacement for `sub_1149e0` @ `0x002149e0`:
/// Clipped 8-bit palettized RLE sprite blitter (all 8 orientation flags).
///
/// Signature:
/// `void sub_1149e0(int dst_x /*r3*/, int dst_y /*r4*/, const RleSprite *spr /*r5*/,
///                  Canvas *canvas /*r6*/, const OMRect *clip /*r7*/, uint32_t flags /*r8*/)`
fn fast_rle_pal8_clipped(rt: &mut Runtime) -> Result<(), RuntimeError> {
    let dst_x = rt.cpu.r[3] as i32;
    let dst_y = rt.cpu.r[4] as i32;
    let spr_ptr = rt.cpu.r[5];
    let canvas = rt.cpu.r[6];
    let clip_obj = rt.cpu.r[7];
    let flags = rt.cpu.r[8];
    let saved_toc = rt.cpu.r[2];

    let saved_sp = rt.cpu.r[1];
    let frame_sp = saved_sp.wrapping_sub(0x1a0);
    rt.mem.write_u32(frame_sp, saved_sp);
    rt.mem.write_u32(frame_sp.wrapping_add(0x14), saved_toc);
    rt.cpu.r[1] = frame_sp;

    // Query canvas height & width and compute exact intersected clip rect via guest helpers.
    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x0c));
    rt.cpu.lr = 0x00214a18;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    let canvas_h = rt.cpu.r[3];

    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x10));
    rt.cpu.lr = 0x00214a30;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    let canvas_w = rt.cpu.r[3];

    let canvas_rect_ptr = frame_sp.wrapping_add(0x150);
    let out_rect_ptr = frame_sp.wrapping_add(0x148);
    rt.cpu.r[3] = canvas_rect_ptr;
    rt.cpu.r[4] = 0;
    rt.cpu.r[5] = 0;
    rt.cpu.r[6] = canvas_w;
    rt.cpu.r[7] = canvas_h;
    rt.cpu.lr = 0x00214a50;
    rt.call_guest(0x0026bc50)?;
    rt.cpu.r[2] = saved_toc;

    rt.cpu.r[3] = out_rect_ptr;
    rt.cpu.r[4] = clip_obj;
    rt.cpu.r[5] = canvas_rect_ptr;
    rt.cpu.lr = 0x00214a68;
    rt.call_guest(0x0026c0c0)?;
    rt.cpu.r[2] = saved_toc;

    let clip_top = rt.mem.read_i16(out_rect_ptr) as i32;
    let clip_left = rt.mem.read_i16(out_rect_ptr.wrapping_add(2)) as i32;
    let clip_bottom = rt.mem.read_i16(out_rect_ptr.wrapping_add(4)) as i32;
    let clip_right = rt.mem.read_i16(out_rect_ptr.wrapping_add(6)) as i32;

    if dst_y >= clip_bottom || clip_left >= clip_right || clip_top >= clip_bottom {
        rt.cpu.r[1] = saved_sp;
        return Ok(());
    }

    let width = rt.mem.read_i16(spr_ptr.wrapping_add(2)) as i32;
    let height = rt.mem.read_i16(spr_ptr.wrapping_add(4)) as i32;
    if width <= 0 || height <= 0 || flags > 7 {
        rt.cpu.r[1] = saved_sp;
        return Ok(());
    }

    let mut rle_ptr = spr_ptr.wrapping_add(6);
    let rb_out = frame_sp.wrapping_add(0x60);

    // Match the exact row/col pre-skip & canvas lock logic of sub_1149e0.
    let jtbl = rt.mem.read_u32(saved_toc.wrapping_add(0xffff_a0cc));
    let target = rt.mem.read_u32(jtbl.wrapping_add(flags * 4));

    let (lock_y, skip_rows, vis_rows, start_x_offset): (i32, i32, i32, i32) = match target {
        0x00214d98 | 0x00214fc0 => {
            // Normal / Flip-H: rows increase top-to-bottom from dst_y .. dst_y + height
            let y_end = (dst_y + height).min(clip_bottom);
            let y_start = dst_y.max(clip_top);
            if y_start >= y_end {
                rt.cpu.r[1] = saved_sp;
                return Ok(());
            }
            (y_start, y_start - dst_y, y_end - y_start, dst_x)
        }
        0x00215224 | 0x00215448 => {
            // Flip-V / Flip-HV: rows decrease bottom-to-top from dst_y + height - 1 .. dst_y
            let y_top = dst_y.max(clip_top);
            let y_bot = dst_y + height;
            let skip = (y_bot - clip_bottom).max(0);
            let vis = (y_bot - skip) - y_top;
            if vis <= 0 {
                rt.cpu.r[1] = saved_sp;
                return Ok(());
            }
            (y_top, skip, vis, dst_x)
        }
        0x002156a8 | 0x00215924 => {
            // Rotated right-to-left columns: dst_x + height - 1 .. dst_x
            let x_left = dst_x.max(clip_left);
            let x_right = dst_x + height;
            let skip = (x_right - clip_right).max(0);
            let vis = (x_right - skip) - x_left;
            if vis <= 0 {
                rt.cpu.r[1] = saved_sp;
                return Ok(());
            }
            (dst_y, skip, vis, x_left)
        }
        _ => {
            // Rotated left-to-right columns: dst_x .. dst_x + height
            let x_end = (dst_x + height).min(clip_right);
            let x_start = dst_x.max(clip_left);
            if x_start >= x_end {
                rt.cpu.r[1] = saved_sp;
                return Ok(());
            }
            (dst_y, x_start - dst_x, x_end - x_start, x_start)
        }
    };

    // Lock canvas at `lock_y` via sub_1120e0(lock_y, canvas, &row_bytes)
    rt.cpu.r[3] = lock_y as u32;
    rt.cpu.r[4] = canvas;
    rt.cpu.r[5] = rb_out;
    rt.cpu.lr = 0x00214b2c;
    rt.call_guest(0x002120e0)?;
    rt.cpu.r[2] = saved_toc;

    let row_base = rt.cpu.r[3];
    let row_bytes = rt.mem.read_u32(rb_out) as i32;
    let row_stride = row_bytes & !1;
    let base_ptr = row_base.wrapping_add(((start_x_offset as u32).wrapping_mul(2)) & 0xffff_fffe);

    // Skip clipped leading RLE rows
    for _ in 0..skip_rows {
        rle_ptr = skip_pal8_rle_row(&rt.mem, rle_ptr, width);
    }

    let lut = load_pal8_lut(&rt.mem, saved_toc);
    let mut span_buf: Vec<u8> = Vec::with_capacity(1024);

    let (mut cur_row_ptr, row_step, px_step, start_coord, coord_step, cmin, cmax) = match target {
        0x00214d98 => (base_ptr, row_bytes, 2, dst_x, 1, clip_left, clip_right),
        0x00214fc0 => (
            base_ptr.wrapping_add(((width - 1) * 2) as u32),
            row_bytes,
            -2,
            dst_x + width - 1,
            -1,
            clip_left,
            clip_right,
        ),
        0x00215224 => (
            base_ptr.wrapping_add(((vis_rows - 1) * row_bytes) as u32),
            -row_bytes,
            2,
            dst_x,
            1,
            clip_left,
            clip_right,
        ),
        0x00215448 => (
            base_ptr
                .wrapping_add(((width - 1) * 2) as u32)
                .wrapping_add(((vis_rows - 1) * row_bytes) as u32),
            -row_bytes,
            -2,
            dst_x + width - 1,
            -1,
            clip_left,
            clip_right,
        ),
        0x002156a8 => (
            base_ptr.wrapping_add(((vis_rows - 1) * 2) as u32),
            -2,
            row_stride,
            dst_y,
            1,
            clip_top,
            clip_bottom,
        ),
        0x00215924 => (
            base_ptr
                .wrapping_add(((vis_rows - 1) * 2) as u32)
                .wrapping_add(((width - 1) * row_bytes) as u32),
            -2,
            -row_stride,
            dst_y + width - 1,
            -1,
            clip_top,
            clip_bottom,
        ),
        0x00215bb8 => (base_ptr, 2, row_stride, dst_y, 1, clip_top, clip_bottom),
        _ => (
            base_ptr.wrapping_add(((width - 1) * row_bytes) as u32),
            2,
            -row_stride,
            dst_y + width - 1,
            -1,
            clip_top,
            clip_bottom,
        ),
    };

    for _ in 0..vis_rows {
        rle_ptr = blit_pal8_rle_row_clipped(
            &mut rt.mem,
            rle_ptr,
            cur_row_ptr,
            px_step,
            start_coord,
            coord_step,
            cmin,
            cmax,
            width,
            &lut,
            &mut span_buf,
        );
        cur_row_ptr = cur_row_ptr.wrapping_add(row_step as u32);
    }

    // canvas->vtable[+0x20](canvas) (unlock)
    rt.cpu.r[3] = canvas;
    let vtbl = rt.mem.read_u32(canvas);
    rt.cpu.r[12] = rt.mem.read_u32(vtbl.wrapping_add(0x20));
    rt.cpu.lr = 0x002160b0;
    rt.call_guest(0x00295ea0)?;
    rt.cpu.r[2] = saved_toc;
    rt.cpu.r[1] = saved_sp;
    Ok(())
}
