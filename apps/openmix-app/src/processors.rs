//! Concrete implementations of the pipeline traits for the desktop app:
//! ffmpeg for audio, reqwest for bytes, the Python worker for analysis.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex};

use openmix_audio::{AudioBuffer, Waveform};
use openmix_core::types::{StreamHandle, TrackMetadata};
use openmix_library::Library;
use openmix_pipeline::{AudioProcessor, Downloader, SourceResolver};
use openmix_sources::SourceRegistry;
use openmix_worker::{SeparateRequest, WorkerClient, WorkerErrorKind};

/// Decode any playable file/URL to an `AudioBuffer` at `sample_rate` using the
/// user's ffmpeg installation (see docs/LEGAL.md §4 for the licensing note).
pub fn load_audio(handle: &StreamHandle, sample_rate: u32) -> Result<AudioBuffer, String> {
    let url = to_local_path(&handle.url);
    let decoded = openmix_audio::decode_with_ffmpeg(&url, ffmpeg_binary(), sample_rate)
        .map_err(|error| error.to_string())?;
    if decoded.sample_rate != sample_rate {
        return Ok(decoded.resample_to(sample_rate));
    }
    Ok(decoded)
}

pub fn to_local_path(url: &str) -> String {
    if let Some(rest) = url.strip_prefix("file://") {
        // /C:/x -> C:/x
        let bytes = rest.as_bytes();
        if bytes.len() > 3 && bytes[0] == b'/' && bytes[2] == b':' {
            return rest[1..].to_string();
        }
        return rest.to_string();
    }
    url.to_string()
}

fn ffmpeg_binary() -> &'static str {
    if std::env::var_os("OPENMIX_FFMPEG").is_some() {
        // env override is read lazily by callers that need it; PATH ffmpeg is
        // the normal case.
    }
    "ffmpeg"
}

pub struct FfmpegAudio;

impl AudioProcessor for FfmpegAudio {
    fn normalize(&self, src: &Path, dst: &Path) -> Result<(), String> {
        // EBU R128-style target used by DJ libraries; linear mode keeps dynamics.
        let status = Command::new(ffmpeg_binary())
            .args([
                "-hide_banner",
                "-loglevel",
                "error",
                "-nostdin",
                "-i",
                &src.to_string_lossy(),
                "-af",
                "loudnorm=I=-14:TP=-1.5:LRA=11:linear=true",
                "-ar",
                "44100",
                "-c:a",
                "pcm_s16le",
            ])
            .arg(dst)
            .stdin(Stdio::null())
            .status()
            .map_err(|error| error.to_string())?;
        if status.success() {
            Ok(())
        } else {
            Err(format!("ffmpeg loudnorm exited {status}"))
        }
    }

    fn waveform(&self, src: &Path, dst_json: &Path, columns: usize) -> Result<u64, String> {
        let buffer = openmix_audio::decode_with_ffmpeg(&src.to_string_lossy(), ffmpeg_binary(), 22_050)
            .map_err(|error| error.to_string())?;
        let waveform = openmix_audio::compute_peaks(&buffer, columns);
        let json = waveform_to_json(&waveform);
        std::fs::write(dst_json, &json).map_err(|error| error.to_string())?;
        Ok(json.len() as u64)
    }
}

pub fn waveform_to_json(waveform: &Waveform) -> String {
    let mut out = String::from("{\"sampleRate\":");
    out.push_str(&waveform.sample_rate.to_string());
    out.push_str(",\"secondsPerColumn\":");
    out.push_str(&format!("{:.9}", waveform.seconds_per_column));
    out.push_str(",\"peaks\":[");
    for (index, column) in waveform.columns.iter().enumerate() {
        if index > 0 {
            out.push(',');
        }
        out.push_str(&format!(
            "[{:.5},{:.5},{:.5}]",
            column.min, column.max, column.rms
        ));
    }
    out.push_str("]}");
    out
}

pub struct HttpCopyDownloader;

impl Downloader for HttpCopyDownloader {
    fn fetch(&self, url: &str, dst: &Path) -> Result<(), String> {
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let local = url.strip_prefix("file://").map(|u| {
            let bytes = u.as_bytes();
            if bytes.len() > 3 && bytes[0] == b'/' && bytes[2] == b':' {
                u[1..].to_string()
            } else {
                u.to_string()
            }
        });
        if let Some(source) = local {
            std::fs::copy(source, dst).map_err(|error| error.to_string())?;
            return Ok(());
        }
        let mut response = reqwest::blocking::get(url).map_err(|error| error.to_string())?;
        if !response.status().is_success() {
            return Err(format!("HTTP {}", response.status()));
        }
        let mut file = std::fs::File::create(dst).map_err(|error| error.to_string())?;
        let mut buffer = Vec::new();
        response.read_to_end(&mut buffer).map_err(|error| error.to_string())?;
        std::io::Write::write_all(&mut file, &buffer).map_err(|error| error.to_string())
    }
}

pub struct RegistryResolverBridge {
    pub registry: Arc<SourceRegistry>,
    pub library: Arc<Mutex<Library>>,
}

impl SourceResolver for RegistryResolverBridge {
    fn resolve(&self, track_id: &str) -> Result<(StreamHandle, TrackMetadata), String> {
        let handle = self
            .registry
            .get_stream_url(track_id)
            .map_err(|error| error.to_string())?;
        let metadata = self
            .library
            .lock()
            .map_err(|_| "library poisoned".to_string())?
            .track(track_id)
            .map_err(|error| error.to_string())?
            .ok_or_else(|| format!("track {track_id} is not in the library"))?;
        Ok((handle, metadata))
    }
}

pub struct WorkerAnalyzer {
    pub client: Arc<WorkerClient>,
}

impl openmix_pipeline::Analyzer for WorkerAnalyzer {
    fn analyze(&self, path: &Path) -> Result<openmix_worker::AnalysisResult, String> {
        self.client
            .analyze(&path.to_string_lossy(), None, None)
            .map_err(|error| error.message)
    }

    fn separate(
        &self,
        path: &Path,
        out_dir: &Path,
    ) -> Result<Option<openmix_worker::SeparateResult>, String> {
        match self.client.separate(&SeparateRequest {
            path: path.to_string_lossy().to_string(),
            out_dir: out_dir.to_string_lossy().to_string(),
            model: None,
            vocal_only: None,
        }) {
            Ok(result) => Ok(Some(result)),
            Err(error) if error.kind == WorkerErrorKind::StemsUnavailable => Ok(None),
            Err(error) => Err(error.message),
        }
    }
}

/// Spawn the Python analysis worker when the project venv is present.
/// Returns None in degraded mode (no python => full-mix playback still works).
pub fn spawn_python_worker() -> Option<Child> {
    let manifest_dir = PathBuf::from(env!("CARGO_MANIFEST_DIR"));
    let service_dir = manifest_dir.join("../../services/python-worker").canonicalize().ok()?;
    let python = ["Scripts/python.exe", "bin/python"]
        .iter()
        .map(|rel| service_dir.join(".venv").join(rel))
        .find(|candidate| candidate.exists())?;
    Command::new(python)
        .args([
            "-m",
            "uvicorn",
            "openmix_worker.api:app",
            "--host",
            "127.0.0.1",
            "--port",
            "8765",
            "--log-level",
            "warning",
        ])
        .current_dir(service_dir)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_urls_map_to_windows_paths() {
        assert_eq!(to_local_path("file:///C:/Music/a.mp3"), "C:/Music/a.mp3");
        assert_eq!(to_local_path("file:///home/u/a.mp3"), "/home/u/a.mp3");
        assert_eq!(to_local_path("https://x/a.mp3"), "https://x/a.mp3");
    }

    #[test]
    fn waveform_json_round_trips() {
        let buffer = AudioBuffer::mono(vec![0.4; 1000], 1000);
        let waveform = openmix_audio::compute_peaks(&buffer, 4);
        let json = waveform_to_json(&waveform);
        let parsed: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed["sampleRate"], 1000);
        assert_eq!(parsed["peaks"].as_array().unwrap().len(), 4);
    }
}
