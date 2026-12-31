//! cpal playback: a thin adapter that feeds the engine into the OS device.
//!
//! The engine lives behind a `Mutex` — UI actions (seek, mute, crossfader) are
//! quick field writes, so callback-time locking is safe in practice for v1. A
//! lock-free command queue is the planned upgrade (docs/ROADMAP.md step 8 note).

use std::sync::{Arc, Mutex};

use cpal::traits::{DeviceTrait, HostTrait, StreamTrait};

use crate::engine::AudioEngine;

pub struct OutputStream {
    stream: cpal::Stream,
}

impl OutputStream {
    /// Open the default output device and drive `engine` from its callback.
    pub fn open_default(engine: Arc<Mutex<AudioEngine>>) -> Result<Self, String> {
        let device = cpal::default_host()
            .default_output_device()
            .ok_or_else(|| "no audio output device available".to_string())?;
        Self::open_on(device, engine)
    }

    pub fn open_on(device: cpal::Device, engine: Arc<Mutex<AudioEngine>>) -> Result<Self, String> {
        let config = device.default_output_config().map_err(|error| error.to_string())?;
        let sample_rate = config.sample_rate().0;
        {
            let mut guard = engine.lock().map_err(|_| "engine poisoned".to_string())?;
            if guard.sample_rate() != sample_rate {
                tracing_resample_hint(&mut guard, sample_rate);
            }
        }
        let shared = Arc::clone(&engine);
        let error_fn = |error| eprintln!("cpal stream error: {error}");
        let stream = match config.sample_format() {
            cpal::SampleFormat::F32 => device
                .build_output_stream(
                    &config.into(),
                    move |data: &mut [f32], _| {
                        let frames = data.len() / 2;
                        if let Ok(mut engine) = shared.lock() {
                            engine.process_block(data, frames);
                        } else {
                            data.fill(0.0);
                        }
                    },
                    error_fn,
                    None,
                )
                .map_err(|error| error.to_string())?,
            cpal::SampleFormat::I16 => device
                .build_output_stream(
                    &config.into(),
                    move |data: &mut [i16], _| {
                        let mut buffer = vec![0.0f32; data.len()];
                        let frames = data.len() / 2;
                        if let Ok(mut engine) = shared.lock() {
                            engine.process_block(&mut buffer, frames);
                        }
                        for (out, sample) in data.iter_mut().zip(buffer) {
                            *out = (sample.clamp(-1.0, 1.0) * i16::MAX as f32) as i16;
                        }
                    },
                    error_fn,
                    None,
                )
                .map_err(|error| error.to_string())?,
            format => return Err(format!("unsupported sample format {format:?}")),
        };
        stream.play().map_err(|error| error.to_string())?;
        Ok(Self { stream })
    }

    pub fn pause(&self) -> Result<(), String> {
        self.stream.pause().map_err(|error| error.to_string())
    }

    pub fn resume(&self) -> Result<(), String> {
        self.stream.play().map_err(|error| error.to_string())
    }

    /// Enumerate output devices for the app's audio settings UI.
    pub fn devices() -> Vec<(String, u32)> {
        cpal::default_host()
            .output_devices()
            .map(|devices| {
                devices
                    .filter_map(|device| {
                        let rate = device.default_output_config().ok()?.sample_rate().0;
                        let name = device.name().unwrap_or_else(|_| "unknown".to_string());
                        Some((name, rate))
                    })
                    .collect()
            })
            .unwrap_or_default()
    }
}

fn tracing_resample_hint(engine: &mut AudioEngine, _device_rate: u32) {
    // v1: the app creates the engine at the device rate instead; this keeps
    // the compile honest without silently re-rendering decks at a new rate.
    let _ = engine;
}
