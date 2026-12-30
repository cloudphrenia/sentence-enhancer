use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicI32, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::time::Duration;

use crate::qd::{SCREEN_HEIGHT, SCREEN_WIDTH};

/// One rendered page produced by Classic Carbon Printing Manager (`PMBeginPage`..`PMEndPage`).
#[derive(Debug, Clone)]
pub struct PrintedPage {
    pub width: u32,
    pub height: u32,
    pub landscape: bool,
    /// Top-down tightly packed RGBA8 pixels (`width * height * 4` bytes, opaque white paper background).
    pub rgba: Vec<u8>,
}

/// Complete document ready to present in the native macOS `NSPrintOperation` dialog.
#[derive(Debug, Clone)]
pub struct PrintJob {
    pub title: String,
    pub pages: Vec<PrintedPage>,
}

/// Classic Mac OS EventManager event passed from the native `winit` window thread
/// to the recompiled PowerPC guest thread.
#[derive(Debug, Clone, Copy)]
pub enum HostEvent {
    MouseDown {
        x: i16,
        y: i16,
        modifiers: u16,
    },
    MouseUp {
        x: i16,
        y: i16,
        modifiers: u16,
    },
    KeyDown {
        mac_char: u8,
        mac_keycode: u8,
        modifiers: u16,
        auto_key: bool,
    },
    KeyUp {
        mac_char: u8,
        mac_keycode: u8,
        modifiers: u16,
    },
}

/// One active sound voice inside the pure-Rust software audio mixer.
#[derive(Debug, Clone)]
pub struct AudioVoice {
    pub id: u32,
    /// Interleaved stereo f32 samples at 44,100 Hz.
    pub samples: Arc<Vec<f32>>,
    /// Current stereo frame index (fractional for glitch-free resampling across callbacks).
    pub frame_pos: f64,
    /// Remaining loops (0 = infinite, 1 = play once, N = play N times).
    pub loops_remaining: u32,
    pub volume: f32,
    pub pan: f32, // 0.0 = left, 0.5 = center, 1.0 = right
    pub playing: bool,
    pub finished: bool,
}

#[derive(Default)]
pub struct AudioMixer {
    pub voices: Vec<AudioVoice>,
    /// Interleaved stereo f32 FIFO at 44,100 Hz for Bink video audio tracks.
    pub bink_fifo: VecDeque<f32>,
    pub bink_volume: f32,
    /// Continuous linear-interpolation resampler state for Bink FIFO (persisted across CoreAudio callbacks).
    bink_frac: f64,
    bink_prev: (f32, f32),
    bink_next: (f32, f32),
    pub bink_primed: bool,
    /// Exact count of 44,100 Hz stereo frames consumed by CoreAudio from `bink_fifo` (master A/V sync clock).
    pub bink_played_frames: u64,
    next_voice_id: u32,
}

impl AudioMixer {
    pub fn new() -> Self {
        Self {
            voices: Vec::new(),
            bink_fifo: VecDeque::with_capacity(44100 * 8),
            bink_volume: 1.0,
            bink_frac: 0.0,
            bink_prev: (0.0, 0.0),
            bink_next: (0.0, 0.0),
            bink_primed: false,
            bink_played_frames: 0,
            next_voice_id: 1,
        }
    }

    pub fn reset_bink_audio(&mut self) {
        self.bink_fifo.clear();
        self.bink_frac = 0.0;
        self.bink_prev = (0.0, 0.0);
        self.bink_next = (0.0, 0.0);
        self.bink_primed = false;
    }

    pub fn allocate_voice(&mut self) -> u32 {
        let id = self.next_voice_id;
        self.next_voice_id = self.next_voice_id.wrapping_add(1).max(1);
        self.voices.push(AudioVoice {
            id,
            samples: Arc::new(Vec::new()),
            frame_pos: 0.0,
            loops_remaining: 1,
            volume: 1.0,
            pan: 0.5,
            playing: false,
            finished: true,
        });
        id
    }

    pub fn voice_mut(&mut self, id: u32) -> Option<&mut AudioVoice> {
        self.voices.iter_mut().find(|v| v.id == id)
    }

    pub fn voice(&self, id: u32) -> Option<&AudioVoice> {
        self.voices.iter().find(|v| v.id == id)
    }

    pub fn remove_voice(&mut self, id: u32) {
        self.voices.retain(|v| v.id != id);
    }

    /// Mix `out_frames` stereo frames into `out` (interleaved f32) at `host_sample_rate`.
    /// Internal voices and Bink FIFO are normalized to 44,100 Hz stereo with continuous
    /// linear interpolation across callback boundaries (zero sample drops or clicks).
    pub fn mix_into(&mut self, out: &mut [f32], channels: usize, host_sample_rate: u32) {
        out.fill(0.0);
        if channels == 0 {
            return;
        }
        let out_frames = out.len() / channels;
        let step = 44100.0f64 / (host_sample_rate.max(8000) as f64);

        // Mix Miles voices with linear interpolation
        for v in &mut self.voices {
            if !v.playing || v.finished || v.samples.len() < 2 {
                continue;
            }
            let total_frames = v.samples.len() / 2;
            let left_gain = v.volume * ((1.0 - v.pan) * 2.0).min(1.0);
            let right_gain = v.volume * (v.pan * 2.0).min(1.0);
            let mut frac_pos = v.frame_pos;

            for i in 0..out_frames {
                let mut fidx = frac_pos as usize;
                if fidx >= total_frames {
                    if v.loops_remaining == 0 {
                        frac_pos %= total_frames as f64;
                        fidx = frac_pos as usize;
                    } else if v.loops_remaining > 1 {
                        v.loops_remaining -= 1;
                        frac_pos %= total_frames as f64;
                        fidx = frac_pos as usize;
                    } else {
                        v.playing = false;
                        v.finished = true;
                        break;
                    }
                }
                let next_idx = (fidx + 1).min(total_frames - 1);
                let frac = (frac_pos - (fidx as f64)) as f32;
                let l = (v.samples[fidx * 2] * (1.0 - frac) + v.samples[next_idx * 2] * frac) * left_gain;
                let r = (v.samples[fidx * 2 + 1] * (1.0 - frac) + v.samples[next_idx * 2 + 1] * frac) * right_gain;
                if channels == 1 {
                    out[i] += 0.5 * (l + r);
                } else {
                    out[i * channels] += l;
                    out[i * channels + 1] += r;
                }
                frac_pos += step;
            }
            v.frame_pos = frac_pos;
        }

        // Mix Bink streaming audio FIFO (44.1 kHz stereo) with continuous linear interpolation
        if !self.bink_fifo.is_empty() || self.bink_primed {
            if !self.bink_primed && self.bink_fifo.len() >= 4 {
                self.bink_prev = (
                    self.bink_fifo.pop_front().unwrap_or(0.0),
                    self.bink_fifo.pop_front().unwrap_or(0.0),
                );
                self.bink_next = (
                    self.bink_fifo.pop_front().unwrap_or(0.0),
                    self.bink_fifo.pop_front().unwrap_or(0.0),
                );
                self.bink_frac = 0.0;
                self.bink_primed = true;
                self.bink_played_frames = self.bink_played_frames.wrapping_add(1);
            }

            if self.bink_primed {
                let bvol = self.bink_volume;
                for i in 0..out_frames {
                    while self.bink_frac >= 1.0 {
                        self.bink_frac -= 1.0;
                        self.bink_prev = self.bink_next;
                        if self.bink_fifo.len() >= 2 {
                            self.bink_next = (
                                self.bink_fifo.pop_front().unwrap_or(0.0),
                                self.bink_fifo.pop_front().unwrap_or(0.0),
                            );
                            self.bink_played_frames = self.bink_played_frames.wrapping_add(1);
                        } else {
                            // Smooth fade to zero on underrun/EOF instead of hard click
                            self.bink_next = (0.0, 0.0);
                            self.bink_primed = false;
                            break;
                        }
                    }
                    let frac = self.bink_frac as f32;
                    let cur_l = self.bink_prev.0 * (1.0 - frac) + self.bink_next.0 * frac;
                    let cur_r = self.bink_prev.1 * (1.0 - frac) + self.bink_next.1 * frac;
                    if channels == 1 {
                        out[i] += 0.5 * (cur_l + cur_r) * bvol;
                    } else {
                        out[i * channels] += cur_l * bvol;
                        out[i * channels + 1] += cur_r * bvol;
                    }
                    if !self.bink_primed {
                        break;
                    }
                    self.bink_frac += step;
                }
            }
        }

        // Soft clip output
        for s in out.iter_mut() {
            *s = s.clamp(-1.0, 1.0);
        }
    }
}

/// Thread-safe bridge connecting the macOS UI/Audio host (`spt-app`) with the
/// recompiled PowerPC guest (`CarbonShim` running on its own thread).
pub struct HostBridge {
    /// 800x600 XRGB8888 (`0x00RRGGBB`) framebuffer ready for Metal / `softbuffer`.
    pub framebuffer: Mutex<Vec<u32>>,
    pub frame_seq: AtomicU64,
    /// Coalesces `FrameReady` notifications so the macOS main runloop is never flooded.
    pub frame_pending: AtomicBool,
    pub events: Mutex<VecDeque<HostEvent>>,
    /// Lock-free count of queued events so `QDFlushPortBuffer` can coalesce burst frames.
    pub pending_events: AtomicU32,
    /// Wakes the guest thread immediately (<0.1 ms) on mouse movement or key/click input.
    input_seq: Mutex<u64>,
    input_cvar: Condvar,
    pub mouse_x: AtomicI32,
    pub mouse_y: AtomicI32,
    pub mouse_down: AtomicBool,
    /// Classic Mac OS EventModifiers bitmask (cmd=0x100, shift=0x200, caps=0x400, opt=0x800, ctrl=0x1000).
    pub modifiers: AtomicU32,
    pub quit_requested: AtomicBool,
    pub audio: Mutex<AudioMixer>,
    /// Optional wakeup callback (e.g., `winit::EventLoopProxy`) invoked when a new frame is flushed.
    on_frame: Mutex<Option<Box<dyn Fn() + Send + Sync>>>,
    /// Optional print callback invoked when the guest finishes `PMEndDocument` with rendered pages.
    on_print: Mutex<Option<Box<dyn Fn(PrintJob) + Send + Sync>>>,
    /// Lightweight diagnostic telemetry for the Finder watchdog heartbeat.
    pub guest_calls: AtomicU64,
    pub guest_wne: AtomicU64,
    pub guest_in_import: AtomicBool,
    pub guest_last_import: Mutex<String>,
}

impl HostBridge {
    pub fn new() -> Arc<Self> {
        let len = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize);
        Arc::new(Self {
            framebuffer: Mutex::new(vec![0u32; len]),
            frame_seq: AtomicU64::new(0),
            frame_pending: AtomicBool::new(false),
            events: Mutex::new(VecDeque::with_capacity(64)),
            pending_events: AtomicU32::new(0),
            input_seq: Mutex::new(0),
            input_cvar: Condvar::new(),
            mouse_x: AtomicI32::new(400),
            mouse_y: AtomicI32::new(300),
            mouse_down: AtomicBool::new(false),
            modifiers: AtomicU32::new(0),
            quit_requested: AtomicBool::new(false),
            audio: Mutex::new(AudioMixer::new()),
            on_frame: Mutex::new(None),
            on_print: Mutex::new(None),
            guest_calls: AtomicU64::new(0),
            guest_wne: AtomicU64::new(0),
            guest_in_import: AtomicBool::new(false),
            guest_last_import: Mutex::new(String::with_capacity(64)),
        })
    }

    pub fn record_import_enter(&self, symbol: &str) {
        self.guest_calls.fetch_add(1, Ordering::Relaxed);
        self.guest_in_import.store(true, Ordering::Release);
        if let Ok(mut s) = self.guest_last_import.try_lock() {
            s.clear();
            s.push_str(symbol);
        }
    }

    pub fn record_import_exit(&self) {
        self.guest_in_import.store(false, Ordering::Release);
    }

    pub fn set_frame_callback<F: Fn() + Send + Sync + 'static>(&self, cb: F) {
        if let Ok(mut guard) = self.on_frame.lock() {
            *guard = Some(Box::new(cb));
        }
    }

    pub fn set_print_callback<F: Fn(PrintJob) + Send + Sync + 'static>(&self, cb: F) {
        if let Ok(mut guard) = self.on_print.lock() {
            *guard = Some(Box::new(cb));
        }
    }

    pub fn submit_print_job(&self, job: PrintJob) -> bool {
        if let Ok(guard) = self.on_print.lock() {
            if let Some(cb) = guard.as_ref() {
                cb(job);
                return true;
            }
        }
        false
    }

    pub fn mark_frame_consumed(&self) {
        self.frame_pending.store(false, Ordering::Release);
    }

    pub fn notify_frame(&self) {
        self.frame_seq.fetch_add(1, Ordering::Release);
        if !self.frame_pending.swap(true, Ordering::AcqRel) {
            if let Ok(guard) = self.on_frame.lock() {
                if let Some(cb) = guard.as_ref() {
                    cb();
                }
            }
        }
    }

    fn wake_guest(&self) {
        if let Ok(mut seq) = self.input_seq.lock() {
            *seq = seq.wrapping_add(1);
            self.input_cvar.notify_one();
        }
    }

    /// Wait up to `timeout` for a mouse move, click, or key event (returns immediately on input).
    pub fn wait_for_input_or_timeout(&self, timeout: Duration) {
        if let Ok(guard) = self.input_seq.lock() {
            let _ = self.input_cvar.wait_timeout(guard, timeout);
        }
    }

    pub fn push_event(&self, ev: HostEvent) {
        if let Ok(mut q) = self.events.lock() {
            if q.len() < 256 {
                q.push_back(ev);
                self.pending_events.store(q.len() as u32, Ordering::Release);
            }
        }
        self.wake_guest();
    }

    pub fn pop_event(&self) -> Option<HostEvent> {
        let mut q = self.events.lock().ok()?;
        let ev = q.pop_front();
        self.pending_events.store(q.len() as u32, Ordering::Release);
        ev
    }

    pub fn has_pending_events(&self) -> bool {
        self.pending_events.load(Ordering::Acquire) > 0
    }

    pub fn flush_events(&self) {
        if let Ok(mut q) = self.events.lock() {
            q.clear();
            self.pending_events.store(0, Ordering::Release);
        }
    }

    pub fn set_mouse_pos(&self, x: i32, y: i32) {
        let cx = x.clamp(0, (SCREEN_WIDTH as i32) - 1);
        let cy = y.clamp(0, (SCREEN_HEIGHT as i32) - 1);
        let prev_x = self.mouse_x.swap(cx, Ordering::Relaxed);
        let prev_y = self.mouse_y.swap(cy, Ordering::Relaxed);
        if prev_x != cx || prev_y != cy {
            self.wake_guest();
        }
    }

    pub fn mouse_pos(&self) -> (i16, i16) {
        (
            self.mouse_x.load(Ordering::Relaxed) as i16,
            self.mouse_y.load(Ordering::Relaxed) as i16,
        )
    }

    pub fn mac_modifiers(&self) -> u16 {
        let mut m = self.modifiers.load(Ordering::Relaxed) as u16;
        // Classic Mac EventRecord: btnState (0x0080) is SET when mouse button is UP.
        if !self.mouse_down.load(Ordering::Relaxed) {
            m |= 0x0080;
        }
        m
    }

    /// Zero-contention framebuffer swap: guest converts into a private staging Vec and swaps in O(1).
    pub fn present_xrgb_swap(&self, staging: &mut Vec<u32>) {
        if let Ok(mut fb) = self.framebuffer.lock() {
            if fb.len() == staging.len() {
                std::mem::swap(&mut *fb, staging);
            } else {
                *fb = staging.clone();
            }
        }
        self.notify_frame();
    }

    /// Copy only the dirty horizontal band `[y0..y1)` from `staging` into `framebuffer` and notify UI.
    pub fn present_xrgb_rows(&self, staging: &[u32], y0: usize, y1: usize) {
        let sw = SCREEN_WIDTH as usize;
        let sh = SCREEN_HEIGHT as usize;
        let y0 = y0.min(sh);
        let y1 = y1.min(sh);
        if y1 > y0 {
            let start = y0 * sw;
            let end = y1 * sw;
            if let Ok(mut fb) = self.framebuffer.lock() {
                if fb.len() >= end && staging.len() >= end {
                    fb[start..end].copy_from_slice(&staging[start..end]);
                }
            }
        }
        self.notify_frame();
    }

    /// Convert a big-endian 16-bit RGB555 800x600 guest framebuffer slice into XRGB8888 and notify UI.
    pub fn present_rgb555(&self, raw_be: &[u8]) {
        let len = (SCREEN_WIDTH as usize) * (SCREEN_HEIGHT as usize);
        let mut tmp = vec![0u32; len];
        let count = len.min(raw_be.len() / 2);
        convert_rgb555_to_xrgb(raw_be, &mut tmp[..count]);
        self.present_xrgb_swap(&mut tmp);
    }

    /// Blit an RGBA8 rectangle (e.g. from Bink video) into the 800x600 XRGB8888 display framebuffer.
    pub fn present_rgba_rect(&self, rgba: &[u8], w: usize, h: usize, dst_x: i32, dst_y: i32) {
        let sw = SCREEN_WIDTH as usize;
        let sh = SCREEN_HEIGHT as usize;
        if let Ok(mut fb) = self.framebuffer.lock() {
            for y in 0..h {
                let dy = dst_y + y as i32;
                if dy < 0 || dy >= sh as i32 {
                    continue;
                }
                for x in 0..w {
                    let dx = dst_x + x as i32;
                    if dx < 0 || dx >= sw as i32 {
                        continue;
                    }
                    let si = (y * w + x) * 4;
                    if si + 3 < rgba.len() {
                        let r = rgba[si] as u32;
                        let g = rgba[si + 1] as u32;
                        let b = rgba[si + 2] as u32;
                        fb[(dy as usize) * sw + (dx as usize)] = (r << 16) | (g << 8) | b;
                    }
                }
            }
        }
        self.notify_frame();
    }
}

/// Fast 5-bit to 8-bit lookup conversion from big-endian RGB555 into XRGB8888.
pub fn convert_rgb555_to_xrgb(raw_be: &[u8], dst: &mut [u32]) {
    const LUT5: [u32; 32] = [
        0, 8, 16, 25, 33, 41, 49, 58, 66, 74, 82, 90, 99, 107, 115, 123, 132, 140, 148, 156, 165,
        173, 181, 189, 197, 206, 214, 222, 230, 239, 247, 255,
    ];
    for (out, chunk) in dst.iter_mut().zip(raw_be.chunks_exact(2)) {
        let p = u16::from_be_bytes([chunk[0], chunk[1]]) as usize;
        let r = LUT5[(p >> 10) & 0x1F];
        let g = LUT5[(p >> 5) & 0x1F];
        let b = LUT5[p & 0x1F];
        *out = (r << 16) | (g << 8) | b;
    }
}
