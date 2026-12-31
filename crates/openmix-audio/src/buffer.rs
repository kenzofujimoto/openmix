//! PCM audio buffer type + a minimal WAV codec (PCM 16 + float 32).
//!
//! `AudioBuffer` is the engine's sample container: planar f32, one Arc<[f32]>
//! per channel, always at the context sample rate (decode/resample happens at
//! import time, never in the audio callback).

use std::sync::Arc;

#[derive(Debug, Clone)]
pub struct AudioBuffer {
    /// One channel per entry, all the same length.
    pub channels: Vec<Arc<[f32]>>,
    pub sample_rate: u32,
}

impl AudioBuffer {
    pub fn new(sample_rate: u32, channels: Vec<Vec<f32>>) -> Self {
        let channels: Vec<Arc<[f32]>> = channels.into_iter().map(Arc::from).collect();
        let length = channels.first().map_or(0, |c| c.len());
        assert!(
            channels.iter().all(|c| c.len() == length),
            "all channels must be the same length"
        );
        Self { channels, sample_rate }
    }

    pub fn mono(samples: Vec<f32>, sample_rate: u32) -> Self {
        Self::new(sample_rate, vec![samples])
    }

    pub fn channel_count(&self) -> usize {
        self.channels.len()
    }

    pub fn frames(&self) -> usize {
        self.channels.first().map_or(0, |c| c.len())
    }

    pub fn duration(&self) -> f64 {
        self.frames() as f64 / self.sample_rate as f64
    }

    /// Mix down to stereo planar: channel 0 -> L, channel 1 (or mono dup) -> R.
    pub fn stereo(&self) -> (Vec<f32>, Vec<f32>) {
        let frames = self.frames();
        let mut left = vec![0.0f32; frames];
        let mut right = vec![0.0f32; frames];
        if let Some(first) = self.channels.first() {
            for (i, sample) in first.iter().enumerate().take(frames) {
                left[i] = *sample;
                right[i] = *sample;
            }
        }
        if let Some(second) = self.channels.get(1) {
            for (i, sample) in second.iter().enumerate().take(frames) {
                right[i] = *sample;
            }
        }
        (left, right)
    }

    /// Frame-accurate sample read: channel `ch`, fractional frame `pos`,
    /// linear interpolation, silence past the end.
    pub fn read_frame(&self, ch: usize, pos: f64) -> f32 {
        let Some(channel) = self.channels.get(ch.min(self.channels.len().saturating_sub(1))) else {
            return 0.0;
        };
        let i0 = pos.floor() as usize;
        if i0 >= channel.len() {
            return 0.0;
        }
        let i1 = (i0 + 1).min(channel.len() - 1);
        let frac = (pos - i0 as f64) as f32;
        channel[i0] * (1.0 - frac) + channel[i1] * frac
    }

    /// Linear-resample the buffer to `target_rate` (import-time only helper).
    pub fn resample_to(&self, target_rate: u32) -> AudioBuffer {
        if self.sample_rate == target_rate {
            return self.clone();
        }
        let ratio = self.sample_rate as f64 / target_rate as f64;
        let new_len = (self.frames() as f64 / ratio).ceil() as usize;
        let channels = self
            .channels
            .iter()
            .map(|channel| {
                let mut out = vec![0.0f32; new_len];
                for (i, sample) in out.iter_mut().enumerate() {
                    let src = i as f64 * ratio;
                    let i0 = src.floor() as usize;
                    let i1 = (i0 + 1).min(channel.len().saturating_sub(1));
                    let frac = (src - i0 as f64) as f32;
                    *sample = channel.get(i0).copied().unwrap_or(0.0) * (1.0 - frac)
                        + channel.get(i1).copied().unwrap_or(0.0) * frac;
                }
                Arc::<[f32]>::from(out)
            })
            .collect();
        AudioBuffer { channels, sample_rate: target_rate }
    }
}

/// Encode planar f32 as 16-bit PCM WAV bytes.
pub fn encode_wav(channels: &[Vec<f32>], sample_rate: u32) -> Vec<u8> {
    assert!(!channels.is_empty(), "encode_wav needs at least one channel");
    let frames = channels[0].len();
    let bytes_per_frame = 2 * channels.len();
    let data_bytes = frames * bytes_per_frame;
    let mut out = Vec::with_capacity(44 + data_bytes);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&((36 + data_bytes) as u32).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes()); // PCM
    out.extend_from_slice(&(channels.len() as u16).to_le_bytes());
    out.extend_from_slice(&sample_rate.to_le_bytes());
    out.extend_from_slice(&(sample_rate as u32 * bytes_per_frame as u32).to_le_bytes());
    out.extend_from_slice(&(bytes_per_frame as u16).to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&(data_bytes as u32).to_le_bytes());
    for frame in 0..frames {
        for channel in channels {
            let sample = channel[frame].clamp(-1.0, 1.0);
            out.extend_from_slice(&((sample * 32767.0).round() as i16).to_le_bytes());
        }
    }
    out
}

/// Decode PCM-16/24/32 and float-32 WAV bytes into an `AudioBuffer`.
pub fn decode_wav(bytes: &[u8]) -> Result<AudioBuffer, String> {
    if bytes.len() < 44 {
        return Err("wav too short for a canonical header".to_string());
    }
    let tag = |offset: usize| [bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]];
    if tag(0) != *b"RIFF" || tag(8) != *b"WAVE" {
        return Err("not a RIFF/WAVE file".to_string());
    }
    let u16le = |at: usize| u16::from_le_bytes([bytes[at], bytes[at + 1]]);
    let u32le = |at: usize| u32::from_le_bytes([bytes[at], bytes[at + 1], bytes[at + 2], bytes[at + 3]]);

    let mut format = 0u16;
    let mut channel_count = 0usize;
    let mut sample_rate = 0u32;
    let mut bits = 0u16;
    let mut data_offset = None;
    let mut data_bytes = 0usize;

    let mut cursor = 12;
    while cursor + 8 <= bytes.len() {
        let chunk = tag(cursor);
        let size = u32le(cursor + 4) as usize;
        let body = cursor + 8;
        if body + size > bytes.len() && chunk != *b"data" {
            break;
        }
        match &chunk {
            b"fmt " => {
                format = u16le(body);
                channel_count = u16le(body + 2) as usize;
                sample_rate = u32le(body + 4);
                bits = u16le(body + 14);
                if format == 0xfffe && body + 26 <= bytes.len() {
                    // WAVE_FORMAT_EXTENSIBLE: real format in the sub GUID.
                    format = if bytes[body + 24] == 3 { 3 } else { 1 };
                }
            }
            b"data" => {
                data_offset = Some(body);
                data_bytes = size.min(bytes.len() - body);
            }
            _ => {}
        }
        cursor = body + size + (size % 2); // chunks are word-aligned
    }

    let data_at = data_offset.ok_or_else(|| "wav has no data chunk".to_string())?;
    if sample_rate == 0 || channel_count == 0 {
        return Err("wav has no fmt chunk".to_string());
    }
    if format != 1 && format != 3 {
        return Err(format!("unsupported wav format {format} (only PCM and IEEE float)"));
    }
    let bytes_per_sample = match bits {
        8 => 1,
        16 => 2,
        24 => 3,
        32 => 4,
        64 => 8,
        other => return Err(format!("unsupported bit depth {other}")),
    };
    let stride = channel_count * bytes_per_sample;
    let frames = data_bytes / stride;
    let mut channels: Vec<Vec<f32>> = (0..channel_count).map(|_| vec![0.0f32; frames]).collect();
    for frame in 0..frames {
        for ch in 0..channel_count {
            let at = data_at + frame * stride + ch * bytes_per_sample;
            let sample = read_sample(bytes, format, bytes_per_sample, at);
            channels[ch][frame] = sample;
        }
    }
    Ok(AudioBuffer::new(sample_rate, channels))
}

fn read_sample(bytes: &[u8], format: u16, bytes_per_sample: usize, offset: usize) -> f32 {
    let slice = |at: usize, len: usize| &bytes[at..at + len];
    if format == 3 {
        return match bytes_per_sample {
            4 => f32::from_le_bytes(slice(offset, 4).try_into().unwrap()),
            8 => f64::from_le_bytes(slice(offset, 8).try_into().unwrap()) as f32,
            _ => 0.0,
        };
    }
    match bytes_per_sample {
        1 => (bytes[offset] as i32 - 128) as f32 / 128.0,
        2 => i16::from_le_bytes(slice(offset, 2).try_into().unwrap()) as f32 / 32768.0,
        3 => {
            let raw = (bytes[offset] as i32) | (bytes[offset + 1] as i32) << 8 | (bytes[offset + 2] as i32) << 16;
            (raw << 8) as f32 / 2147483648.0
        }
        4 => i32::from_le_bytes(slice(offset, 4).try_into().unwrap()) as f32 / 4294967296.0,
        _ => 0.0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wav_round_trip_16bit() {
        let sr = 44_100;
        let left: Vec<f32> = (0..1000).map(|i| 0.5 * (i as f32 * 0.01).sin()).collect();
        let right: Vec<f32> = left.iter().map(|s| -s).collect();
        let bytes = encode_wav(&[left.clone(), right.clone()], sr);
        let decoded = decode_wav(&bytes).unwrap();
        assert_eq!(decoded.sample_rate, sr);
        assert_eq!(decoded.channel_count(), 2);
        assert_eq!(decoded.frames(), 1000);
        for i in 0..1000 {
            assert!((decoded.channels[0][i] - left[i]).abs() < 1.0 / 32767.0 * 2.0);
            assert!((decoded.channels[1][i] - right[i]).abs() < 1.0 / 32767.0 * 2.0);
        }
    }

    #[test]
    fn decodes_float32_and_skips_extra_chunks() {
        // Build a float WAV with a LIST chunk between fmt and data.
        let frames = [1.0f32, -0.5, 0.25];
        let mut bytes: Vec<u8> = Vec::new();
        bytes.extend_from_slice(b"RIFF");
        bytes.extend_from_slice(&[0u8; 4]); // size patched below
        bytes.extend_from_slice(b"WAVE");
        let mut fmt: Vec<u8> = Vec::new();
        fmt.extend_from_slice(b"fmt ");
        fmt.extend_from_slice(&16u32.to_le_bytes());
        fmt.extend_from_slice(&3u16.to_le_bytes()); // IEEE float
        fmt.extend_from_slice(&1u16.to_le_bytes()); // mono
        fmt.extend_from_slice(&48_000u32.to_le_bytes());
        fmt.extend_from_slice(&(48_000u32 * 4).to_le_bytes());
        fmt.extend_from_slice(&4u16.to_le_bytes());
        fmt.extend_from_slice(&32u16.to_le_bytes());
        bytes.extend_from_slice(&fmt);
        let list_body = b"INFO";
        bytes.extend_from_slice(b"LIST");
        bytes.extend_from_slice(&(list_body.len() as u32).to_le_bytes());
        bytes.extend_from_slice(list_body);
        bytes.extend_from_slice(b"data");
        bytes.extend_from_slice(&12u32.to_le_bytes());
        for frame in frames {
            bytes.extend_from_slice(&frame.to_le_bytes());
        }
        let total = (bytes.len() - 8) as u32;
        bytes[4..8].copy_from_slice(&total.to_le_bytes());
        // LIST size 8 (4 body + 4 INFO) but written as 8 with padding handled:
        decoded_ok(bytes, frames);
    }

    fn decoded_ok(bytes: Vec<u8>, frames: [f32; 3]) {
        let decoded = decode_wav(&bytes).unwrap();
        assert_eq!(decoded.sample_rate, 48_000);
        assert_eq!(decoded.frames(), 3);
        for (i, frame) in frames.iter().enumerate() {
            assert!((decoded.channels[0][i] - frame).abs() < 1e-6);
        }
    }

    #[test]
    fn rejects_garbage() {
        assert!(decode_wav(b"short").is_err());
        assert!(decode_wav(&[0u8; 64]).is_err()); // no RIFF magic
    }

    #[test]
    fn resample_changes_length_not_shape() {
        let sr: u32 = 44_100;
        let mut samples = vec![0.0f32; (sr / 2) as usize]; // 0.5 s
        for (i, s) in samples.iter_mut().enumerate() {
            *s = (2.0 * std::f32::consts::PI * 1000.0 * i as f32 / sr as f32).sin();
        }
        let buffer = AudioBuffer::mono(samples, sr);
        let up = buffer.resample_to(48_000);
        assert_eq!(up.sample_rate, 48_000);
        let tolerance = (up.frames() as f64 - 24_000.0).abs() / 24_000.0;
        assert!(tolerance < 0.01, "frames {}", up.frames());
        assert!((up.duration() - buffer.duration()).abs() < 0.001);
        // 1 kHz tone stays near 1 kHz
        let tail = &up.channels[0][up.frames() / 2..];
        let mut crossings = 0;
        for window in tail.windows(2) {
            if window[0] <= 0.0 && window[1] > 0.0 {
                crossings += 1;
            }
        }
        let measured = crossings as f64 / (tail.len() as f64 / 48_000.0);
        assert!((measured - 1000.0).abs() < 30.0, "measured {measured} Hz");
    }

    #[test]
    fn read_frame_interpolates_and_clamps() {
        let buffer = AudioBuffer::mono(vec![0.0, 1.0, 0.0], 44_100);
        assert_eq!(buffer.read_frame(0, 1.0), 1.0);
        assert!((buffer.read_frame(0, 0.5) - 0.5).abs() < 1e-6);
        assert_eq!(buffer.read_frame(0, 99.0), 0.0); // past the end
    }
}
