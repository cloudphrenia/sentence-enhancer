use std::collections::HashMap;
use std::fs;
use std::sync::Arc;

use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::audio::{decode_wav_to_stereo_44100, parse_wav_header};
use crate::CarbonShim;

// Miles sample / stream status constants
const SMP_DONE: u32 = 2;
const SMP_PLAYING: u32 = 4;
const SMP_STOPPED: u32 = 8;

#[derive(Default)]
pub struct MilesState {
    /// Guest `HSAMPLE` or `HSTREAM` pointer -> `AudioMixer` voice ID.
    handle_to_voice: HashMap<u32, u32>,
    /// Optional metadata per stream handle `(total_bytes, sample_rate)`.
    stream_meta: HashMap<u32, (u32, u32)>,
}

/// Real Miles Sound System (`Miles Carbon Library`) shim backed by `HostBridge::audio`.
pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "AIL_quick_startup" => {
            eprintln!(
                "  [Miles] AIL_quick_startup(digital={}, midi={}, rate={}Hz, bits={}, ch={})",
                cpu.r[3], cpu.r[4], cpu.r[5], cpu.r[6], cpu.r[7]
            );
            cpu.r[3] = 1;
            Ok(())
        }
        "AIL_quick_handles" => {
            if cpu.r[3] != 0 {
                mem.write_u32(cpu.r[3], 0x0000_1001);
            }
            if cpu.r[4] != 0 {
                mem.write_u32(cpu.r[4], 0);
            }
            if cpu.r[5] != 0 {
                mem.write_u32(cpu.r[5], 0);
            }
            Ok(())
        }
        "AIL_allocate_sample_handle" => match mem.alloc_ptr(64, true) {
            Ok(h) => {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    let vid = mixer.allocate_voice();
                    shim.miles.handle_to_voice.insert(h, vid);
                }
                cpu.r[3] = h;
                Ok(())
            }
            Err(e) => Err(e.into()),
        },
        "AIL_release_sample_handle" => {
            let h = cpu.r[3];
            if let Some(vid) = shim.miles.handle_to_voice.remove(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    mixer.remove_voice(vid);
                }
            }
            if h != 0 {
                mem.free_ptr(h);
            }
            Ok(())
        }
        "AIL_init_sample" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.frame_pos = 0.0;
                        v.loops_remaining = 1;
                        v.volume = 1.0;
                        v.pan = 0.5;
                        v.playing = false;
                        v.finished = false;
                    }
                }
            }
            Ok(())
        }
        "AIL_set_sample_file" => {
            // S32 AIL_set_sample_file(HSAMPLE S, const void *file_image, S32 block)
            let h = cpu.r[3];
            let file_ptr = cpu.r[4];
            let mut ok = false;
            if file_ptr != 0 {
                if let Ok(hdr) = mem.read_slice(file_ptr, 12) {
                    if &hdr[0..4] == b"RIFF" && &hdr[8..12] == b"WAVE" {
                        let riff_size = u32::from_le_bytes(hdr[4..8].try_into().unwrap()) as usize;
                        let total = riff_size.saturating_add(8).min(32 * 1024 * 1024);
                        if let Ok(raw) = mem.read_slice(file_ptr, total) {
                            if let Some(pcm) = decode_wav_to_stereo_44100(raw) {
                                if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                                    if let Ok(mut mixer) = shim.host.audio.lock() {
                                        if let Some(v) = mixer.voice_mut(vid) {
                                            v.samples = Arc::new(pcm);
                                            v.frame_pos = 0.0;
                                            v.playing = false;
                                            v.finished = false;
                                            ok = true;
                                        }
                                    }
                                }
                            }
                        }
                    }
                }
            }
            cpu.r[3] = if ok { 1 } else { 0 };
            Ok(())
        }
        "AIL_start_sample" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.frame_pos = 0.0;
                        v.playing = true;
                        v.finished = false;
                    }
                }
            }
            Ok(())
        }
        "AIL_resume_sample" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        if !v.finished {
                            v.playing = true;
                        }
                    }
                }
            }
            Ok(())
        }
        "AIL_stop_sample" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.playing = false;
                    }
                }
            }
            Ok(())
        }
        "AIL_end_sample" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.playing = false;
                        v.finished = true;
                    }
                }
            }
            Ok(())
        }
        "AIL_set_sample_volume_pan" | "AIL_set_stream_volume_pan" => {
            // void AIL_set_sample_volume_pan(HSAMPLE S, F32 volume, F32 pan)
            // PowerPC ABI passes F32 args in f1 and f2!
            let h = cpu.r[3];
            let vol = (cpu.f[1] as f32).clamp(0.0, 1.0);
            let pan = (cpu.f[2] as f32).clamp(0.0, 1.0);
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.volume = vol;
                        v.pan = pan;
                    }
                }
            }
            Ok(())
        }
        "AIL_set_sample_loop_count" | "AIL_set_stream_loop_count" => {
            let h = cpu.r[3];
            let loops = cpu.r[4];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.loops_remaining = loops;
                    }
                }
            }
            Ok(())
        }
        "AIL_sample_status" | "AIL_stream_status" => {
            let h = cpu.r[3];
            let mut status = SMP_DONE;
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice(vid) {
                        status = if v.playing {
                            SMP_PLAYING
                        } else if v.finished {
                            SMP_DONE
                        } else {
                            SMP_STOPPED
                        };
                    }
                }
            }
            cpu.r[3] = status;
            Ok(())
        }
        "AIL_open_stream" => {
            // HSTREAM AIL_open_stream(HDIGDRIVER dig, const char *filename, S32 stream_mem)
            let name = mem.read_cstr(cpu.r[4], 256);
            eprintln!("  [Miles] AIL_open_stream({name:?})");
            let pcm_opt = shim
                .fs
                .resolve_hfs_path(0, 0, &name)
                .and_then(|(_, p)| fs::read(p).ok())
                .and_then(|bytes| {
                    let meta = parse_wav_header(&bytes).map(|i| (i.data_len as u32, i.sample_rate));
                    decode_wav_to_stereo_44100(&bytes).map(|pcm| (pcm, meta.unwrap_or((0, 22050))))
                });
            match mem.alloc_ptr(64, true) {
                Ok(h) => {
                    if let Ok(mut mixer) = shim.host.audio.lock() {
                        let vid = mixer.allocate_voice();
                        if let Some((pcm, meta)) = pcm_opt {
                            if let Some(v) = mixer.voice_mut(vid) {
                                v.samples = Arc::new(pcm);
                                v.finished = false;
                            }
                            shim.miles.stream_meta.insert(h, meta);
                        }
                        shim.miles.handle_to_voice.insert(h, vid);
                    }
                    cpu.r[3] = h;
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        "AIL_start_stream" => {
            let h = cpu.r[3];
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.playing = true;
                        v.finished = false;
                    }
                }
            }
            Ok(())
        }
        "AIL_pause_stream" => {
            let h = cpu.r[3];
            let onoff = cpu.r[4] != 0;
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.playing = !onoff && !v.finished;
                    }
                }
            }
            Ok(())
        }
        "AIL_close_stream" => {
            let h = cpu.r[3];
            shim.miles.stream_meta.remove(&h);
            if let Some(vid) = shim.miles.handle_to_voice.remove(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    mixer.remove_voice(vid);
                }
            }
            if h != 0 {
                mem.free_ptr(h);
            }
            Ok(())
        }
        "AIL_set_stream_position" => {
            let h = cpu.r[3];
            let byte_pos = cpu.r[4] as usize;
            if let Some(&vid) = shim.miles.handle_to_voice.get(&h) {
                if let Ok(mut mixer) = shim.host.audio.lock() {
                    if let Some(v) = mixer.voice_mut(vid) {
                        v.frame_pos = (byte_pos / 2) as f64;
                        v.finished = false;
                    }
                }
            }
            Ok(())
        }
        "AIL_stream_info" => {
            // void AIL_stream_info(HSTREAM stream, S32 *datarate, S32 *sndtype, S32 *length, S32 *memory)
            let h = cpu.r[3];
            let (len, sr) = shim.miles.stream_meta.get(&h).copied().unwrap_or((0, 22050));
            if cpu.r[4] != 0 {
                mem.write_u32(cpu.r[4], sr * 2);
            }
            if cpu.r[5] != 0 {
                mem.write_u32(cpu.r[5], 1);
            }
            if cpu.r[6] != 0 {
                mem.write_u32(cpu.r[6], len);
            }
            if cpu.r[7] != 0 {
                mem.write_u32(cpu.r[7], 65536);
            }
            Ok(())
        }
        "AIL_WAV_info" => {
            // S32 AIL_WAV_info(const void *data, AILSOUNDINFO *info)
            let data_ptr = cpu.r[3];
            let info_ptr = cpu.r[4];
            let mut ok = false;
            if data_ptr != 0 {
                if let Ok(hdr) = mem.read_slice(data_ptr, 128) {
                    if let Some(wi) = parse_wav_header(hdr) {
                        if info_ptr != 0 {
                            mem.write_u32(info_ptr, wi.format_tag as u32);
                            mem.write_u32(info_ptr + 4, data_ptr + wi.data_offset as u32);
                            mem.write_u32(info_ptr + 8, wi.data_len as u32);
                            mem.write_u32(info_ptr + 12, wi.sample_rate);
                            mem.write_u32(info_ptr + 16, wi.bits_per_sample as u32);
                            mem.write_u32(info_ptr + 20, wi.channels as u32);
                            mem.write_u32(info_ptr + 24, 0);
                            mem.write_u32(info_ptr + 28, wi.block_align as u32);
                        }
                        ok = true;
                    }
                }
            }
            cpu.r[3] = if ok { 1 } else { 0 };
            Ok(())
        }
        "AIL_quick_shutdown" => {
            if let Ok(mut mixer) = shim.host.audio.lock() {
                mixer.voices.clear();
            }
            shim.miles.handle_to_voice.clear();
            Ok(())
        }
        "AIL_serve" | "AIL_set_redist_directory" | "AIL_digital_handle_release"
        | "AIL_digital_handle_reacquire" => {
            cpu.r[3] = 0;
            Ok(())
        }
        "AIL_digital_CPU_percent" => {
            cpu.r[3] = 1;
            Ok(())
        }
        "AIL_last_error" => {
            cpu.r[3] = 0;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
