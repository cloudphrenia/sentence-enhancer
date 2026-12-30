use std::collections::HashMap;
use std::fs::File;
use std::io::{BufReader, Seek, SeekFrom};
use std::time::{Duration, Instant};

use infinitier_bik_decoder::{parse_header, BikOutputFormat, BikPixels, BikStreamingDecoder};
use ppc_runtime::{CpuState, GuestMemory, RuntimeError};

use crate::audio::resample_stereo_to_44100;
use crate::CarbonShim;

struct ActiveBink {
    decoder: Option<BikStreamingDecoder<BufReader<File>>>,
    width: u32,
    height: u32,
    frames: u32,
    frame_num: u32,
    has_audio: bool,
    last_rgba: Vec<u8>,
    frame_duration: Duration,
    /// Anchor timestamp when frame 1 began playing (zero cumulative drift).
    started_at: Option<Instant>,
    /// CoreAudio `bink_played_frames` snapshot when playback began (master A/V sync clock).
    audio_start_frames: u64,
    eof: bool,
}

struct ActiveBinkBuf {
    width: u32,
    height: u32,
    offset_x: i32,
    offset_y: i32,
    rgba: Vec<u8>,
}

#[derive(Default)]
pub struct BinkState {
    movies: HashMap<u32, ActiveBink>,
    buffers: HashMap<u32, ActiveBinkBuf>,
}

/// Real RAD Game Tools Bink (`BinkCarbonLibrary`) shim backed by `infinitier_bik_decoder`
/// for full pure-Rust Bink v1 (`BIKi`) video & audio decoding with CoreAudio-locked A/V sync.
pub fn dispatch(
    shim: &mut CarbonShim,
    symbol: &str,
    cpu: &mut CpuState,
    mem: &mut GuestMemory,
) -> Option<Result<(), RuntimeError>> {
    let res: Result<(), RuntimeError> = match symbol {
        "BinkOpen" => {
            let name = mem.read_cstr(cpu.r[3], 256);
            let flags = cpu.r[4];

            if let Ok(mut mixer) = shim.host.audio.lock() {
                mixer.reset_bink_audio();
                mixer.bink_volume = 1.0;
            }

            if shim.skip_bink_movies {
                eprintln!("  [Bink] BinkOpen({name:?}, flags=0x{flags:x}) -> fast-skip dummy");
                match mem.alloc_ptr(256, true) {
                    Ok(b) => {
                        mem.write_u32(b, 800);
                        mem.write_u32(b + 4, 600);
                        mem.write_u32(b + 8, 2);
                        mem.write_u32(b + 12, 1);
                        mem.write_u32(b + 16, 1);
                        mem.write_u32(b + 20, 30);
                        mem.write_u32(b + 24, 1);
                        shim.bink.movies.insert(
                            b,
                            ActiveBink {
                                decoder: None,
                                width: 800,
                                height: 600,
                                frames: 2,
                                frame_num: 1,
                                has_audio: false,
                                last_rgba: Vec::new(),
                                frame_duration: Duration::from_millis(1),
                                started_at: None,
                                audio_start_frames: 0,
                                eof: false,
                            },
                        );
                        cpu.r[3] = b;
                        Ok(())
                    }
                    Err(e) => Err(e.into()),
                }
            } else {
                let opened = shim
                    .fs
                    .resolve_hfs_path(0, 0, &name)
                    .and_then(|(_, path)| {
                        let f = File::open(&path).ok()?;
                        let mut reader = BufReader::new(f);
                        let hdr = parse_header(&mut reader).ok()?;
                        reader.seek(SeekFrom::Start(0)).ok()?;
                        let dec = BikStreamingDecoder::new(reader, name.clone())
                            .ok()?
                            .with_output_format(BikOutputFormat::Rgba);
                        Some((path, hdr, dec))
                    });

                let Some((path, hdr, dec)) = opened else {
                    eprintln!("  [Bink] BinkOpen({name:?}) -> failed to open, returning NULL");
                    cpu.r[3] = 0;
                    return Some(Ok(()));
                };

                let w = hdr.width;
                let h = hdr.height;
                let frames = hdr.frame_count.max(2);
                let fps_num = hdr.fps_num.max(1);
                let fps_den = hdr.fps_den.max(1);
                let frame_us = (fps_den as u64) * 1_000_000 / (fps_num as u64);
                let has_audio = !hdr.audio_tracks.is_empty();
                eprintln!(
                    "  [Bink] BinkOpen({name:?}) -> {} ({w}x{h}, {frames} frames, {fps_num}/{fps_den} fps, audio={has_audio})",
                    path.display()
                );

                match mem.alloc_ptr(256, true) {
                    Ok(b) => {
                        mem.write_u32(b, w);
                        mem.write_u32(b + 4, h);
                        mem.write_u32(b + 8, frames);
                        mem.write_u32(b + 12, 1); // FrameNum starts at 1
                        mem.write_u32(b + 16, 1);
                        mem.write_u32(b + 20, fps_num);
                        mem.write_u32(b + 24, fps_den);
                        let audio_start = shim
                            .host
                            .audio
                            .lock()
                            .map(|m| m.bink_played_frames)
                            .unwrap_or(0);
                        shim.bink.movies.insert(
                            b,
                            ActiveBink {
                                decoder: Some(dec),
                                width: w,
                                height: h,
                                frames,
                                frame_num: 1,
                                has_audio,
                                last_rgba: vec![0u8; (w * h * 4) as usize],
                                frame_duration: Duration::from_micros(frame_us.max(1000)),
                                started_at: None,
                                audio_start_frames: audio_start,
                                eof: false,
                            },
                        );
                        cpu.r[3] = b;
                        Ok(())
                    }
                    Err(e) => Err(e.into()),
                }
            }
        }
        "BinkClose" => {
            let b = cpu.r[3];
            shim.bink.movies.remove(&b);
            if let Ok(mut mixer) = shim.host.audio.lock() {
                mixer.reset_bink_audio();
            }
            if b != 0 {
                mem.free_ptr(b);
            }
            Ok(())
        }
        "BinkWait" => {
            let b = cpu.r[3];
            let waiting = if let Some(m) = shim.bink.movies.get(&b) {
                if m.decoder.is_none() || m.eof {
                    false
                } else if let Some(started_at) = m.started_at {
                    // Target presentation timestamp of current frame_num (frame 1 -> 0.0s, frame 2 -> 1/fps, ...)
                    let target_secs =
                        (m.frame_num.saturating_sub(1) as f64) * m.frame_duration.as_secs_f64();
                    // Prefer CoreAudio hardware playback clock when audio is actively playing,
                    // falling back to monotonic wall clock if audio device is unavailable.
                    let (audio_played, audio_active) = shim
                        .host
                        .audio
                        .lock()
                        .map(|mx| {
                            (
                                mx.bink_played_frames.saturating_sub(m.audio_start_frames),
                                !mx.bink_fifo.is_empty() || mx.bink_primed,
                            )
                        })
                        .unwrap_or((0, false));
                    let wall_secs = started_at.elapsed().as_secs_f64();
                    let clock_secs = if m.has_audio && audio_played > 0 && audio_active {
                        // Lock video to CoreAudio while audio is flowing, but never let a stalled
                        // or slightly shorter audio track freeze BinkWait indefinitely.
                        ((audio_played as f64) / 44100.0).max(wall_secs - 0.25)
                    } else {
                        wall_secs
                    };
                    clock_secs < target_secs
                } else {
                    // Frame 1 is immediately ready to decode & show!
                    false
                }
            } else {
                false
            };
            cpu.r[3] = if waiting { 1 } else { 0 };
            Ok(())
        }
        "BinkDoFrame" => {
            let b = cpu.r[3];
            if let Some(m) = shim.bink.movies.get_mut(&b) {
                if m.started_at.is_none() {
                    m.started_at = Some(Instant::now());
                    if let Ok(mx) = shim.host.audio.lock() {
                        m.audio_start_frames = mx.bink_played_frames;
                    }
                }
                if let Some(ref mut dec) = m.decoder {
                    match dec.next_frame() {
                        Ok(Some(frame)) => {
                            if frame.video.duration_us > 0 {
                                m.frame_duration =
                                    Duration::from_micros(frame.video.duration_us as u64);
                            }
                            if let BikPixels::Rgba(rgba) = frame.video.pixels {
                                m.last_rgba = rgba;
                            }
                            for chunk in frame.audio {
                                let ch = chunk.channels.max(1) as usize;
                                let mut stereo = Vec::with_capacity(if ch == 1 {
                                    chunk.samples.len() * 2
                                } else {
                                    chunk.samples.len()
                                });
                                if ch == 1 {
                                    for s in chunk.samples {
                                        let f = (s as f32) / 32768.0;
                                        stereo.push(f);
                                        stereo.push(f);
                                    }
                                } else {
                                    for pair in chunk.samples.chunks_exact(ch) {
                                        stereo.push((pair[0] as f32) / 32768.0);
                                        stereo.push((pair[1] as f32) / 32768.0);
                                    }
                                }
                                let resampled =
                                    resample_stereo_to_44100(&stereo, chunk.sample_rate);
                                if let Ok(mut mixer) = shim.host.audio.lock() {
                                    // Generous 10-second cap so Bink's initial ~0.75s pre-roll never drops
                                    if mixer.bink_fifo.len() < 44100 * 2 * 10 {
                                        mixer.bink_fifo.extend(resampled);
                                    }
                                }
                            }
                        }
                        Ok(None) | Err(_) => {
                            m.eof = true;
                        }
                    }
                }
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "BinkNextFrame" => {
            let b = cpu.r[3];
            if let Some(m) = shim.bink.movies.get_mut(&b) {
                m.frame_num = if m.eof {
                    m.frames
                } else {
                    m.frame_num.saturating_add(1).min(m.frames)
                };
                mem.write_u32(b + 12, m.frame_num);
            }
            Ok(())
        }
        "BinkSetVolume" => {
            // void BinkSetVolume(HBINK bnk, U32 trackid, S32 volume) (0..32768)
            let vol = ((cpu.r[5] as i32).clamp(0, 32768) as f32) / 32768.0;
            if let Ok(mut mixer) = shim.host.audio.lock() {
                mixer.bink_volume = vol;
            }
            Ok(())
        }
        "BinkBufferOpen" => {
            let w = cpu.r[4].max(1);
            let h = cpu.r[5].max(1);
            match mem.alloc_ptr(256, true) {
                Ok(buf) => {
                    let pitch = w * 2;
                    let pix = mem.alloc_ptr((pitch * h) as usize, true).unwrap_or(0);
                    mem.write_u32(buf, w);
                    mem.write_u32(buf + 4, h);
                    mem.write_u32(buf + 8, w);
                    mem.write_u32(buf + 12, h);
                    mem.write_u32(buf + 16, 10); // BINKSURFACE555
                    mem.write_u32(buf + 20, pix);
                    mem.write_u32(buf + 24, pitch);
                    shim.bink.buffers.insert(
                        buf,
                        ActiveBinkBuf {
                            width: w,
                            height: h,
                            offset_x: 0,
                            offset_y: 0,
                            rgba: vec![0u8; (w * h * 4) as usize],
                        },
                    );
                    cpu.r[3] = buf;
                    Ok(())
                }
                Err(e) => Err(e.into()),
            }
        }
        "BinkBufferClose" => {
            let buf = cpu.r[3];
            shim.bink.buffers.remove(&buf);
            if buf != 0 {
                mem.free_ptr(buf);
            }
            Ok(())
        }
        "BinkBufferSetOffset" => {
            let buf = cpu.r[3];
            let x = cpu.r[4] as i32;
            let y = cpu.r[5] as i32;
            if let Some(bb) = shim.bink.buffers.get_mut(&buf) {
                bb.offset_x = x;
                bb.offset_y = y;
            }
            cpu.r[3] = 1;
            Ok(())
        }
        "BinkBufferLock" => {
            cpu.r[3] = 1;
            Ok(())
        }
        "BinkBufferUnlock" => {
            cpu.r[3] = 1;
            Ok(())
        }
        "BinkCopyToBuffer" => {
            let b = cpu.r[3];
            if let Some(m) = shim.bink.movies.get(&b) {
                if !m.last_rgba.is_empty() {
                    if let Some(bb) = shim.bink.buffers.values_mut().next() {
                        bb.width = m.width;
                        bb.height = m.height;
                        bb.rgba = m.last_rgba.clone();
                    }
                }
            }
            cpu.r[3] = 0;
            Ok(())
        }
        "BinkGetRects" => {
            cpu.r[3] = 1;
            Ok(())
        }
        "BinkBufferBlit" => {
            let buf = cpu.r[3];
            if let Some(bb) = shim.bink.buffers.get(&buf) {
                if !bb.rgba.is_empty() {
                    shim.host.present_rgba_rect(
                        &bb.rgba,
                        bb.width as usize,
                        bb.height as usize,
                        bb.offset_x,
                        bb.offset_y,
                    );
                }
            }
            Ok(())
        }
        "BinkGetSummary" => {
            cpu.r[3] = 0;
            Ok(())
        }
        _ => return None,
    };
    Some(res)
}
