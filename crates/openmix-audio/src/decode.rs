//! Decode any audio file OpenMix must play into an `AudioBuffer`, through the
//! user-installed `ffmpeg` binary.
//!
//! Why ffmpeg and not a pure-Rust decoder chain: the worker already requires
//! ffmpeg, `loudnorm` (EBU R128) must run through the same filtergraph as the
//! pipeline, and every codec (mp3/aac/flac/ogg/wav) comes for free. ffmpeg is
//! LGPL/GPL, shipped by the user, never bundled by us — see docs/LEGAL.md.

use std::io::Read;
use std::process::{Command, Stdio};

use crate::buffer::AudioBuffer;

#[derive(Debug)]
pub struct DecodeError(pub String);

impl std::fmt::Display for DecodeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "decode failed: {}", self.0)
    }
}

/// Decode `path` (or `file://` url) to planar f32 at `target_sample_rate`.
pub fn decode(path: &str, binary: &str, target_sample_rate: u32) -> Result<AudioBuffer, DecodeError> {
    let path = path.strip_prefix("file://").unwrap_or(path);
    let path = if path.starts_with('/') && path.as_bytes().get(2) == Some(&b':') {
        &path[1..] // /C:/x.mp3 -> C:/x.mp3
    } else {
        path
    };
    let mut command = Command::new(binary);
    command.args([
        "-v",
        "error",
        "-nostdin",
        "-i",
        path,
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-ac",
        "2",
        "-ar",
        &target_sample_rate.to_string(),
    ]);
    let mut child = command
        .arg("-")
        .stdin(Stdio::null())
        .stderr(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|error| DecodeError(format!("spawn {binary}: {error}")))?;
    let mut stdout = child.stdout.take().ok_or_else(|| DecodeError("no stdout pipe".into()))?;
    let mut stderr = child.stderr.take().ok_or_else(|| DecodeError("no stderr pipe".into()))?;
    let mut raw = Vec::new();
    stdout.read_to_end(&mut raw).map_err(|error| DecodeError(error.to_string()))?;
    let status = child.wait().map_err(|error| DecodeError(error.to_string()))?;
    if !status.success() {
        let mut err_text = String::new();
        let _ = stderr.read_to_string(&mut err_text);
        return Err(DecodeError(err_text.trim().chars().take(400).collect()));
    }
    if raw.len() % 8 != 0 {
        return Err(DecodeError(format!("odd f32le stream ({} bytes)", raw.len())));
    }
    let frames = raw.len() / 8;
    let mut left = Vec::with_capacity(frames);
    let mut right = Vec::with_capacity(frames);
    for chunk in raw.chunks_exact(8) {
        left.push(f32::from_le_bytes(chunk[0..4].try_into().expect("4 bytes")));
        right.push(f32::from_le_bytes(chunk[4..8].try_into().expect("4 bytes")));
    }
    Ok(AudioBuffer::new(target_sample_rate, vec![left, right]))
}

/// True when a usable `--version` responds (binary on PATH or given path).
pub fn ffmpeg_available(binary: &str) -> bool {
    Command::new(binary)
        .arg("-version")
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .stdin(Stdio::null())
        .status()
        .is_ok_and(|status| status.success())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn missing_binary_reports_failure_not_panic() {
        let error = decode("whatever.mp3", "definitely-not-ffmpeg-xyz", 44_100).unwrap_err();
        assert!(error.to_string().contains("decode failed"));
        assert!(!ffmpeg_available("definitely-not-ffmpeg-xyz"));
    }

    #[test]
    fn real_ffmpeg_round_trip_when_present() {
        // Writes a WAV with our codec, decodes it back through ffmpeg if the
        // binary exists (skips silently otherwise, like the TS suite).
        if !ffmpeg_available("ffmpeg") {
            return;
        }
        let dir = std::env::temp_dir().join(format!("openmix-decode-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let sr = 44_100;
        let tone: Vec<f32> = (0..sr)
            .map(|i| 0.5 * (2.0 * std::f32::consts::PI * 440.0 * i as f32 / sr as f32).sin())
            .collect();
        let file = dir.join("tone.wav");
        std::fs::write(&file, encode_wav_local(&[tone.clone()], sr)).unwrap();
        let decoded = decode(file.to_str().unwrap(), "ffmpeg", sr).unwrap();
        assert_eq!(decoded.channel_count(), 2);
        assert!((decoded.duration() - 1.0).abs() < 0.02, "duration {}", decoded.duration());
        // 440 Hz survived the trip, and mono became duplicated stereo
        let l = &decoded.channels[0];
        let mut crossings = 0;
        for window in l[sr as usize / 4..].windows(2) {
            if window[0] <= 0.0 && window[1] > 0.0 {
                crossings += 1;
            }
        }
        let hz = crossings as f64 * sr as f64 / (l.len() as f64 - sr as f64 / 4.0);
        assert!((hz - 440.0).abs() < 5.0, "measured {hz} Hz");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn encode_wav_local(channels: &[Vec<f32>], sample_rate: u32) -> Vec<u8> {
        crate::buffer::encode_wav(channels, sample_rate)
    }
}
