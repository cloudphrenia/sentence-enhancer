use std::sync::Arc;

use carbon_shim::HostBridge;
use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};
use cpal::Stream;

/// Start a native CoreAudio (`cpal`) output stream that mixes Miles voices and Bink audio
/// from `HostBridge::audio`. Returns `None` gracefully if no audio output device is available.
pub fn start_audio(host: Arc<HostBridge>) -> Option<Stream> {
    let cpal_host = cpal::default_host();
    let device = cpal_host.default_output_device()?;
    let supported = device.default_output_config().ok()?;
    let sample_rate = supported.sample_rate().0;
    let channels = supported.channels() as usize;
    let config: cpal::StreamConfig = supported.into();

    let stream = device
        .build_output_stream(
            &config,
            move |data: &mut [f32], _: &cpal::OutputCallbackInfo| {
                if let Ok(mut mixer) = host.audio.lock() {
                    mixer.mix_into(data, channels, sample_rate);
                } else {
                    data.fill(0.0);
                }
            },
            |err| eprintln!("[Audio] cpal stream error: {err}"),
            None,
        )
        .ok()?;

    if let Err(e) = stream.play() {
        eprintln!("[Audio] failed to start stream: {e}");
        return None;
    }
    eprintln!("[Audio] CoreAudio started ({sample_rate} Hz, {channels} ch)");
    Some(stream)
}
