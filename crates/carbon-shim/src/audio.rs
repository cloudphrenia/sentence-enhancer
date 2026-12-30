//! Pure-Rust WAV decoder supporting all formats found in SpongeBob SquarePants Typing:
//! - PCM 8-bit unsigned (mono/stereo)
//! - PCM 16-bit signed (mono/stereo)
//! - Microsoft IMA ADPCM (format tag 17 / 0x0011, 4-bit mono/stereo)
//! Outputs interleaved stereo f32 resampled to 44,100 Hz for the `AudioMixer`.

pub struct WavInfo {
    pub format_tag: u16,
    pub channels: u16,
    pub sample_rate: u32,
    pub block_align: u16,
    pub bits_per_sample: u16,
    pub data_offset: usize,
    pub data_len: usize,
}

const IMA_INDEX_TABLE: [i32; 16] = [-1, -1, -1, -1, 2, 4, 6, 8, -1, -1, -1, -1, 2, 4, 6, 8];
const IMA_STEP_TABLE: [i32; 89] = [
    7, 8, 9, 10, 11, 12, 13, 14, 16, 17, 19, 21, 23, 25, 28, 31, 34, 37, 41, 45, 50, 55, 60, 66,
    73, 80, 88, 97, 107, 118, 130, 143, 157, 173, 190, 209, 230, 253, 279, 307, 337, 371, 408, 449,
    494, 544, 598, 658, 724, 796, 876, 963, 1060, 1166, 1282, 1411, 1552, 1707, 1878, 2066, 2272,
    2499, 2749, 3024, 3327, 3660, 4026, 4428, 4871, 5358, 5894, 6484, 7132, 7845, 8630, 9493,
    10442, 11487, 12635, 13899, 15289, 16818, 18500, 20350, 22385, 24623, 27086, 29794, 32767,
];

pub fn parse_wav_header(buf: &[u8]) -> Option<WavInfo> {
    if buf.len() < 12 || &buf[0..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return None;
    }
    let mut pos = 12usize;
    let mut fmt: Option<(u16, u16, u32, u16, u16)> = None;
    let mut data: Option<(usize, usize)> = None;

    while pos + 8 <= buf.len() {
        let id = &buf[pos..pos + 4];
        let size = u32::from_le_bytes(buf[pos + 4..pos + 8].try_into().unwrap()) as usize;
        let body = pos + 8;
        if id == b"fmt " && body + 16 <= buf.len() {
            let tag = u16::from_le_bytes(buf[body..body + 2].try_into().unwrap());
            let ch = u16::from_le_bytes(buf[body + 2..body + 4].try_into().unwrap());
            let sr = u32::from_le_bytes(buf[body + 4..body + 8].try_into().unwrap());
            let ba = u16::from_le_bytes(buf[body + 12..body + 14].try_into().unwrap());
            let bps = u16::from_le_bytes(buf[body + 14..body + 16].try_into().unwrap());
            fmt = Some((tag, ch, sr, ba, bps));
        } else if id == b"data" {
            let avail = size.min(buf.len().saturating_sub(body));
            data = Some((body, avail));
            break;
        }
        let step = (size + 1) & !1;
        pos = body.saturating_add(step);
    }

    let (format_tag, channels, sample_rate, block_align, bits_per_sample) = fmt?;
    let (data_offset, data_len) = data?;
    Some(WavInfo {
        format_tag,
        channels,
        sample_rate,
        block_align,
        bits_per_sample,
        data_offset,
        data_len,
    })
}

#[inline]
fn ima_decode_nibble(nibble: u8, predictor: &mut i32, index: &mut i32) -> f32 {
    let step = IMA_STEP_TABLE[(*index).clamp(0, 88) as usize];
    let mut diff = step >> 3;
    if (nibble & 1) != 0 {
        diff += step >> 2;
    }
    if (nibble & 2) != 0 {
        diff += step >> 1;
    }
    if (nibble & 4) != 0 {
        diff += step;
    }
    if (nibble & 8) != 0 {
        *predictor -= diff;
    } else {
        *predictor += diff;
    }
    *predictor = (*predictor).clamp(-32768, 32767);
    *index = (*index + IMA_INDEX_TABLE[(nibble & 0x0F) as usize]).clamp(0, 88);
    (*predictor as f32) / 32768.0
}

/// Decode WAV bytes into interleaved stereo f32 at 44,100 Hz.
pub fn decode_wav_to_stereo_44100(buf: &[u8]) -> Option<Vec<f32>> {
    let info = parse_wav_header(buf)?;
    let data = &buf[info.data_offset..info.data_offset + info.data_len];
    let ch = info.channels.max(1) as usize;

    // Decode into interleaved stereo f32 at source sample_rate first
    let mut stereo_src: Vec<f32> = Vec::new();
    match info.format_tag {
        // PCM
        1 => match info.bits_per_sample {
            8 => {
                if ch == 1 {
                    stereo_src.reserve(data.len() * 2);
                    for &b in data {
                        let s = ((b as f32) - 128.0) / 128.0;
                        stereo_src.push(s);
                        stereo_src.push(s);
                    }
                } else {
                    stereo_src.reserve(data.len());
                    for pair in data.chunks_exact(ch) {
                        let l = ((pair[0] as f32) - 128.0) / 128.0;
                        let r = ((pair[1] as f32) - 128.0) / 128.0;
                        stereo_src.push(l);
                        stereo_src.push(r);
                    }
                }
            }
            16 => {
                if ch == 1 {
                    stereo_src.reserve(data.len());
                    for c in data.chunks_exact(2) {
                        let s = (i16::from_le_bytes([c[0], c[1]]) as f32) / 32768.0;
                        stereo_src.push(s);
                        stereo_src.push(s);
                    }
                } else {
                    stereo_src.reserve(data.len() / 2);
                    for frame in data.chunks_exact(ch * 2) {
                        let l = (i16::from_le_bytes([frame[0], frame[1]]) as f32) / 32768.0;
                        let r = (i16::from_le_bytes([frame[2], frame[3]]) as f32) / 32768.0;
                        stereo_src.push(l);
                        stereo_src.push(r);
                    }
                }
            }
            _ => return None,
        },
        // Microsoft IMA ADPCM (0x11 = 17)
        17 => {
            let block_align = (info.block_align as usize).max(4 * ch);
            for block in data.chunks(block_align) {
                if block.len() < 4 * ch {
                    break;
                }
                if ch == 1 {
                    let mut pred = i16::from_le_bytes([block[0], block[1]]) as i32;
                    let mut idx = (block[2] as i32).clamp(0, 88);
                    let s0 = (pred as f32) / 32768.0;
                    stereo_src.push(s0);
                    stereo_src.push(s0);
                    for &byte in &block[4..] {
                        let s1 = ima_decode_nibble(byte & 0x0F, &mut pred, &mut idx);
                        stereo_src.push(s1);
                        stereo_src.push(s1);
                        let s2 = ima_decode_nibble((byte >> 4) & 0x0F, &mut pred, &mut idx);
                        stereo_src.push(s2);
                        stereo_src.push(s2);
                    }
                } else {
                    let mut pred = [
                        i16::from_le_bytes([block[0], block[1]]) as i32,
                        i16::from_le_bytes([block[4], block[5]]) as i32,
                    ];
                    let mut idx = [(block[2] as i32).clamp(0, 88), (block[6] as i32).clamp(0, 88)];
                    stereo_src.push((pred[0] as f32) / 32768.0);
                    stereo_src.push((pred[1] as f32) / 32768.0);
                    for chunk in block[8..].chunks_exact(8) {
                        let mut ls = [0.0f32; 8];
                        let mut rs = [0.0f32; 8];
                        for i in 0..4 {
                            ls[i * 2] = ima_decode_nibble(chunk[i] & 0x0F, &mut pred[0], &mut idx[0]);
                            ls[i * 2 + 1] =
                                ima_decode_nibble((chunk[i] >> 4) & 0x0F, &mut pred[0], &mut idx[0]);
                            rs[i * 2] =
                                ima_decode_nibble(chunk[4 + i] & 0x0F, &mut pred[1], &mut idx[1]);
                            rs[i * 2 + 1] = ima_decode_nibble(
                                (chunk[4 + i] >> 4) & 0x0F,
                                &mut pred[1],
                                &mut idx[1],
                            );
                        }
                        for i in 0..8 {
                            stereo_src.push(ls[i]);
                            stereo_src.push(rs[i]);
                        }
                    }
                }
            }
        }
        _ => return None,
    }

    Some(resample_stereo_to_44100(&stereo_src, info.sample_rate))
}

/// Linear-interpolation stereo resampler to 44,100 Hz.
pub fn resample_stereo_to_44100(stereo_src: &[f32], src_rate: u32) -> Vec<f32> {
    if src_rate == 44100 || src_rate == 0 || stereo_src.len() < 2 {
        return stereo_src.to_vec();
    }
    let src_frames = stereo_src.len() / 2;
    let dst_frames = ((src_frames as u64) * 44100 / (src_rate as u64)).max(1) as usize;
    let mut out = Vec::with_capacity(dst_frames * 2);
    let ratio = (src_rate as f64) / 44100.0;
    for i in 0..dst_frames {
        let pos = (i as f64) * ratio;
        let idx = (pos as usize).min(src_frames - 1);
        let next = (idx + 1).min(src_frames - 1);
        let frac = (pos - (idx as f64)) as f32;
        let l = stereo_src[idx * 2] * (1.0 - frac) + stereo_src[next * 2] * frac;
        let r = stereo_src[idx * 2 + 1] * (1.0 - frac) + stereo_src[next * 2 + 1] * frac;
        out.push(l);
        out.push(r);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinitier_bik_decoder::{BikOutputFormat, BikPixels, BikStreamingDecoder};
    use std::fs::File;
    use std::io::BufReader;
    use std::path::Path;

    #[test]
    fn test_decode_real_bink_and_wav_assets() {
        let root = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let logo_bik = root.join("SpongeBob Typing/data/logo.bik");
        if logo_bik.is_file() {
            let f = File::open(&logo_bik).expect("open logo.bik");
            let mut dec = BikStreamingDecoder::new(BufReader::new(f), "logo.bik")
                .expect("parse logo.bik")
                .with_output_format(BikOutputFormat::Rgba);
            assert!(dec.width() > 0 && dec.height() > 0 && dec.frame_count() > 0);
            let mut max_abs: i32 = 0;
            let mut clipped: usize = 0;
            let mut total_s: usize = 0;
            for fi in 0..40 {
                if let Some(f) = dec.next_frame().expect("decode frame") {
                    if fi == 0 {
                        match f.video.pixels {
                            BikPixels::Rgba(px) => {
                                assert_eq!(px.len(), (f.video.width * f.video.height * 4) as usize);
                            }
                            _ => panic!("expected RGBA"),
                        }
                    }
                    for c in &f.audio {
                        for &s in &c.samples {
                            let a = (s as i32).abs();
                            if a > max_abs { max_abs = a; }
                            if a >= 32760 { clipped += 1; }
                            total_s += 1;
                        }
                    }
                }
            }
            eprintln!(
                "logo.bik 40 frames audio: total_samples={total_s}, max_abs={max_abs}, clipped={clipped} ({:.2}%)",
                100.0 * (clipped as f64) / (total_s.max(1) as f64)
            );
        }

        // Verify both PCM and IMA-ADPCM WAVs embedded in .rsc archives decode cleanly
        let main_rsc = root.join("SpongeBob Typing/data/main.rsc");
        if main_rsc.is_file() {
            let raw = std::fs::read(&main_rsc).unwrap();
            let mut decoded_count = 0;
            let mut pos = 0;
            while let Some(rel) = raw[pos..].windows(4).position(|w| w == b"RIFF") {
                let i = pos + rel;
                if i + 12 <= raw.len() && &raw[i + 8..i + 12] == b"WAVE" {
                    let sz = u32::from_le_bytes(raw[i + 4..i + 8].try_into().unwrap()) as usize;
                    let end = (i + 8 + sz).min(raw.len());
                    let pcm = decode_wav_to_stereo_44100(&raw[i..end]).expect("decode WAV");
                    assert!(!pcm.is_empty());
                    decoded_count += 1;
                }
                pos = i + 4;
            }
            assert!(decoded_count > 0);
            eprintln!("Decoded {decoded_count} embedded WAVs from main.rsc cleanly");
        }
    }
}
