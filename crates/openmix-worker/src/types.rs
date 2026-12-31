//! Contract between the Rust side and the Python analysis worker.
//!
//! Mirrors `services/python-worker/openmix_worker/api.py` (pydantic models with
//! camelCase aliases). Changing a field here means changing that file in the
//! same commit; the pytest suite and these client tests both assert the shape.

use openmix_core::beatgrid::BeatGrid;
use openmix_core::keys::Mode;
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerHealth {
    pub status: String,
    pub version: String,
    #[serde(rename = "analysisVersion")]
    pub analysis_version: String,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Device {
    Cuda,
    Cpu,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorkerCapabilities {
    pub ffmpeg: bool,
    pub ffprobe: bool,
    pub numpy: bool,
    pub torch: bool,
    pub demucs: bool,
    /// None when torch is absent.
    pub device: Option<Device>,
    /// True when offline stem separation can actually run.
    pub stems: bool,
    /// True when the streaming/realtime tier is available.
    pub realtime: bool,
    /// Why stems/realtime are unavailable, human-readable.
    pub reasons: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyCandidate {
    pub tonic: String,
    pub mode: Mode,
    pub camelot: String,
    pub strength: f64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct KeyAnalysis {
    #[serde(flatten)]
    pub best: KeyCandidate,
    /// e.g. "A minor".
    pub organic: String,
    pub alternatives: Vec<KeyCandidate>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AnalysisResult {
    pub duration_sec: f64,
    pub sample_rate: u32,
    pub bpm: f64,
    pub anchor_sec: f64,
    pub beats_per_bar: u32,
    pub tempo_confidence: f64,
    pub beat_times: Vec<f64>,
    pub key: KeyAnalysis,
    pub stems: WorkerCapabilities,
    pub analysis_version: String,
    pub elapsed_ms: f64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Default)]
#[serde(rename_all = "camelCase")]
pub struct SeparateRequest {
    pub path: String,
    pub out_dir: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Demucs two-stems mode: vocals + no_vocals, the fast acapella path.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub vocal_only: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SeparateResult {
    pub model: String,
    pub device: Option<Device>,
    /// Absolute paths keyed by stem name. Two-stems mode returns vocals/no_vocals.
    pub stems: std::collections::HashMap<String, String>,
}

/// Convert an analysis into the core beat grid the UI consumes.
pub fn to_beat_grid(result: &AnalysisResult) -> Option<BeatGrid> {
    if !(result.bpm > 0.0) || !result.anchor_sec.is_finite() || result.anchor_sec < 0.0 {
        return None;
    }
    BeatGrid {
        bpm: result.bpm,
        anchor_sec: result.anchor_sec,
        beats_per_bar: result.beats_per_bar,
        confidence: Some(result.tempo_confidence),
    }
    .validate()
    .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn payload() -> serde_json::Value {
        serde_json::json!({
            "durationSec": 212.4,
            "sampleRate": 22050,
            "bpm": 123.9,
            "anchorSec": 1.234,
            "beatsPerBar": 4,
            "tempoConfidence": 0.86,
            "beatTimes": [1.234, 1.72, 2.2],
            "key": {
                "tonic": "A",
                "mode": "minor",
                "camelot": "8A",
                "strength": 0.71,
                "organic": "A minor",
                "alternatives": []
            },
            "stems": {
                "ffmpeg": true, "ffprobe": true, "numpy": true, "torch": false,
                "demucs": false, "device": null, "stems": false, "realtime": false,
                "reasons": ["torch not installed"]
            },
            "analysisVersion": "openmix-analysis-1",
            "elapsedMs": 940.2
        })
    }

    #[test]
    fn parses_the_camel_case_contract() {
        let result: AnalysisResult = serde_json::from_value(payload()).unwrap();
        assert_eq!(result.duration_sec, 212.4);
        assert_eq!(result.sample_rate, 22050);
        assert_eq!(result.key.best.camelot, "8A");
        assert_eq!(result.key.best.mode, Mode::Minor);
        assert_eq!(result.key.organic, "A minor");
        assert!(!result.stems.stems);
        assert_eq!(result.stems.device, None);
        assert_eq!(result.stems.reasons, vec!["torch not installed"]);
        let grid = to_beat_grid(&result).unwrap();
        assert!((grid.bpm - 123.9).abs() < 1e-9);
        assert_eq!(grid.beats_per_bar, 4);
    }

    #[test]
    fn rejects_unusable_grids() {
        let mut result: AnalysisResult = serde_json::from_value(payload()).unwrap();
        result.bpm = 0.0;
        assert!(to_beat_grid(&result).is_none());
        result.bpm = 123.9;
        result.anchor_sec = -1.0;
        assert!(to_beat_grid(&result).is_none());
        result.anchor_sec = 1.0;
        result.beats_per_bar = 0; // out of range -> None, not panic
        assert!(to_beat_grid(&result).is_none());
    }

    #[test]
    fn separate_request_serializes_optionally() {
        let request = SeparateRequest {
            path: "C:\\m.mp3".into(),
            out_dir: "C:\\out".into(),
            model: None,
            vocal_only: Some(true),
        };
        let json = serde_json::to_value(&request).unwrap();
        assert_eq!(json["path"], "C:\\m.mp3");
        assert_eq!(json["outDir"], "C:\\out");
        assert_eq!(json["vocalOnly"], true);
        assert!(json.get("model").is_none());
    }

    #[test]
    fn separate_result_round_trip() {
        let raw = serde_json::json!({
            "model": "htdemucs", "device": "cuda",
            "stems": { "vocals": "/tmp/v.flac", "drums": "/tmp/d.flac", "bass": "/tmp/b.flac", "other": "/tmp/o.flac" }
        });
        let parsed: SeparateResult = serde_json::from_value(raw).unwrap();
        assert_eq!(parsed.device, Some(Device::Cuda));
        assert_eq!(parsed.stems["vocals"], "/tmp/v.flac");
    }
}
