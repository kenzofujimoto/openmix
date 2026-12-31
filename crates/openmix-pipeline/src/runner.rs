//! Stage orchestration around the queue. Everything IO-heavy sits behind four
//! small traits so the state machine is fully unit-testable without ffmpeg,
//! network or the Python worker.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

use openmix_core::types::{StreamHandle, TrackMetadata};
use openmix_library::Library;
use openmix_worker::types::{AnalysisResult, SeparateResult};

use crate::queue::{JobState, QueuePort};

// --- cache layout -------------------------------------------------------------

pub struct Home {
    pub root: PathBuf,
}

impl Home {
    /// `$OPENMIX_HOME`, else `~/.openmix`. `prepare()` creates the tree.
    pub fn detect() -> Self {
        let root = std::env::var_os("OPENMIX_HOME").map(PathBuf::from).unwrap_or_else(|| {
            let home = std::env::var_os("USERPROFILE")
                .or_else(|| std::env::var_os("HOME"))
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("."));
            home.join(".openmix")
        });
        Self { root }
    }

    pub fn with_root(root: impl Into<PathBuf>) -> std::io::Result<Self> {
        let home = Self { root: root.into() };
        std::fs::create_dir_all(home.cache_dir())?;
        std::fs::create_dir_all(home.waveform_dir())?;
        Ok(home)
    }

    pub fn cache_dir(&self) -> PathBuf {
        self.root.join("cache")
    }

    pub fn waveform_dir(&self) -> PathBuf {
        self.root.join("waveforms")
    }

    pub fn track_dir(&self, track_id: &str) -> PathBuf {
        self.cache_dir().join(slugify(track_id))
    }

    pub fn waveform_path(&self, track_id: &str) -> PathBuf {
        self.waveform_dir().join(format!("{}.json", slugify(track_id)))
    }
}

/// Track ids contain `:` and path separators — file names must not.
pub fn slugify(track_id: &str) -> String {
    track_id
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' { c } else { '_' })
        .collect()
}

// --- injected capabilities ------------------------------------------------------

pub trait SourceResolver: Send + Sync {
    /// Resolve the playable location + metadata for a global track id.
    fn resolve(&self, track_id: &str) -> Result<(StreamHandle, TrackMetadata), String>;
}

pub trait Downloader: Send + Sync {
    /// Copy/download `url` into `dst`. `file:` and plain paths must be accepted.
    fn fetch(&self, url: &str, dst: &Path) -> Result<(), String>;
}

pub trait Analyzer: Send + Sync {
    fn analyze(&self, path: &Path) -> Result<AnalysisResult, String>;
    /// Ok(None) = the worker has no stem backend (job should be skipped).
    fn separate(&self, path: &Path, out_dir: &Path) -> Result<Option<SeparateResult>, String>;
}

pub trait AudioProcessor: Send + Sync {
    /// EBU R128 loudness-normalized copy (ffmpeg `loudnorm`).
    fn normalize(&self, src: &Path, dst: &Path) -> Result<(), String>;
    /// Write peak JSON, return the file size in bytes.
    fn waveform(&self, src: &Path, dst_json: &Path, columns: usize) -> Result<u64, String>;
}

// --- events ----------------------------------------------------------------

#[derive(Debug, Clone, PartialEq)]
pub struct JobEvent {
    pub job_id: i64,
    pub track_id: String,
    pub kind: String,
    pub state: JobState,
    pub progress: f64,
    pub message: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
pub struct Outcome {
    pub job_id: i64,
    pub events: Vec<JobEvent>,
    pub final_state: JobState,
}

// --- the pipeline --------------------------------------------------------------

pub const JOB_PREPARE: &str = "prepare";
pub const JOB_SEPARATE: &str = "separate";
pub const JOB_WAVEFORM: &str = "waveform";

pub struct Pipeline<Q: QueuePort> {
    pub queue: Q,
    pub library: Arc<Mutex<Library>>,
    pub resolver: Arc<dyn SourceResolver>,
    pub downloader: Arc<dyn Downloader>,
    pub analyzer: Arc<dyn Analyzer>,
    pub audio: Arc<dyn AudioProcessor>,
    pub home: Home,
    pub stale_running_ms: i64,
    pub waveform_columns: usize,
}

impl<Q: QueuePort> Pipeline<Q> {
    /// Kick off the full chain for one track. Idempotent (see enqueue).
    pub fn prepare_track(&self, track_id: &str, priority: i64) -> Result<i64, rusqlite::Error> {
        self.queue.enqueue(track_id, JOB_PREPARE, priority, None)
    }

    /// The anticipatory layer: called when a deck loads, before the DJ needs it.
    pub fn prefetch_stems(&self, track_id: &str) -> Result<i64, rusqlite::Error> {
        self.queue.enqueue(track_id, JOB_SEPARATE, 5, None)
    }

    pub fn queue_waveform(&self, track_id: &str) -> Result<i64, rusqlite::Error> {
        self.queue.enqueue(track_id, JOB_WAVEFORM, 20, None)
    }

    pub fn run_next(&mut self) -> Result<Option<Outcome>, rusqlite::Error> {
        let Some(job) = self.queue.claim_next(self.stale_running_ms)? else {
            return Ok(None);
        };
        let mut events = Vec::new();
        let emit = |events: &mut Vec<JobEvent>, state: JobState, progress: f64, message: Option<String>| {
            events.push(JobEvent {
                job_id: job.id,
                track_id: job.track_id.clone(),
                kind: job.kind.clone(),
                state,
                progress,
                message,
            });
        };
        let final_state = match job.kind.as_str() {
            JOB_PREPARE => self.run_prepare(&job, &mut events),
            JOB_SEPARATE => self.run_separate(&job, &mut events),
            JOB_WAVEFORM => self.run_waveform(&job, &mut events),
            unknown => Err(format!("unknown job kind: {unknown}")),
        };
        let state = match final_state {
            Ok(done) => {
                emit(&mut events, done, 1.0, None);
                done
            }
            Err(error) => {
                self.queue.fail(job.id, &error)?;
                emit(&mut events, JobState::Failed, 0.0, Some(error.clone()));
                tracing_or_none(&error);
                JobState::Failed
            }
        };
        Ok(Some(Outcome { job_id: job.id, events, final_state: state }))
    }

    fn run_prepare(&mut self, job: &crate::queue::Job, events: &mut Vec<JobEvent>) -> Result<JobState, String> {
        let (handle, _meta) = self.resolver.resolve(&job.track_id)?;
        let dir = self.home.track_dir(&job.track_id);
        std::fs::create_dir_all(&dir).map_err(|error| error.to_string())?;
        let original = dir.join(format!("original{}", extension_for(&handle.mime_type, &handle.url)));
        if !original.exists() {
            self.downloader.fetch(&handle.url, &original)?;
        }
        self.queue.set_progress(job.id, 0.35).map_err(|error| error.to_string())?;
        events.push(JobEvent {
            job_id: job.id,
            track_id: job.track_id.clone(),
            kind: JOB_PREPARE.into(),
            state: JobState::Running,
            progress: 0.35,
            message: Some("downloaded".into()),
        });

        // Normalize is an enhancement: failure degrades to the original file.
        let normalized = dir.join("normalized.wav");
        let playback_source = if normalized.exists() {
            normalized
        } else {
            match self.audio.normalize(&original, &normalized) {
                Ok(()) => normalized,
                Err(error) => {
                    events.push(JobEvent {
                        job_id: job.id,
                        track_id: job.track_id.clone(),
                        kind: JOB_PREPARE.into(),
                        state: JobState::Running,
                        progress: 0.5,
                        message: Some(format!("loudnorm skipped: {error}")),
                    });
                    original.clone()
                }
            }
        };
        self.queue.set_progress(job.id, 0.55).map_err(|error| error.to_string())?;

        // Analysis: offline worker must not kill the prepare job — the track is
        // already playable and stored.
        match self.analyzer.analyze(&playback_source) {
            Ok(analysis) => {
                let library = self.library.lock().map_err(|_| "library poisoned".to_string())?;
                let grid = openmix_worker::to_beat_grid(&analysis)
                    .ok_or_else(|| "analysis produced an invalid beat grid".to_string())?;
                library
                    .save_analysis(
                        &job.track_id,
                        &grid,
                        &analysis.key.best.camelot,
                        &analysis.key.organic,
                        Some(analysis.key.best.strength),
                        &analysis.analysis_version,
                        None,
                    )
                    .map_err(|error| error.to_string())?;
                drop(library);
                self.queue.set_progress(job.id, 0.85).map_err(|error| error.to_string())?;
            }
            Err(error) => {
                events.push(JobEvent {
                    job_id: job.id,
                    track_id: job.track_id.clone(),
                    kind: JOB_PREPARE.into(),
                    state: JobState::Running,
                    progress: 0.85,
                    message: Some(format!("analysis deferred: {error}")),
                });
            }
        }

        // Follow-up stages: stems last, waveform before them.
        self.queue
            .enqueue(&job.track_id, JOB_WAVEFORM, 20, None)
            .map_err(|error| error.to_string())?;
        self.queue
            .enqueue(&job.track_id, JOB_SEPARATE, 5, None)
            .map_err(|error| error.to_string())?;
        let payload = serde_json::json!({
            "original": original.to_string_lossy(),
            "playback": playback_source.to_string_lossy(),
        });
        self.queue.complete(job.id, Some(&payload.to_string())).map_err(|error| error.to_string())?;
        Ok(JobState::Done)
    }

    fn run_separate(&mut self, job: &crate::queue::Job, events: &mut Vec<JobEvent>) -> Result<JobState, String> {
        let source = self.find_audio_for(&job.track_id)?;
        let out_dir = self.home.track_dir(&job.track_id).join("stems");
        std::fs::create_dir_all(&out_dir).map_err(|error| error.to_string())?;
        match self.analyzer.separate(&source, &out_dir)? {
            None => {
                self.queue
                    .skip(job.id, "stem separation unavailable on this machine")
                    .map_err(|error| error.to_string())?;
                events.push(JobEvent {
                    job_id: job.id,
                    track_id: job.track_id.clone(),
                    kind: JOB_SEPARATE.into(),
                    state: JobState::Skipped,
                    progress: 1.0,
                    message: Some("stems unavailable; full mix only".into()),
                });
                Ok(JobState::Skipped)
            }
            Some(result) => {
                let stems: Vec<(String, String, f64)> = result
                    .stems
                    .iter()
                    .map(|(name, path)| (name.clone(), path.clone(), 0.0))
                    .collect();
                let library = self.library.lock().map_err(|_| "library poisoned".to_string())?;
                library
                    .register_stem_set(&job.track_id, &result.model, 44_100, &stems, true)
                    .map_err(|error| error.to_string())?;
                self.queue.complete(job.id, None).map_err(|error| error.to_string())?;
                Ok(JobState::Done)
            }
        }
    }

    fn run_waveform(&mut self, job: &crate::queue::Job, _events: &mut Vec<JobEvent>) -> Result<JobState, String> {
        let source = self.find_audio_for(&job.track_id)?;
        let json = self.home.waveform_path(&job.track_id);
        if let Some(parent) = json.parent() {
            std::fs::create_dir_all(parent).map_err(|error| error.to_string())?;
        }
        let bytes = self.audio.waveform(&source, &json, self.waveform_columns)?;
        let library = self.library.lock().map_err(|_| "library poisoned".to_string())?;
        library
            .register_waveform(&job.track_id, &json.to_string_lossy(), self.waveform_columns, bytes)
            .map_err(|error| error.to_string())?;
        self.queue.complete(job.id, Some(&json.to_string_lossy())).map_err(|error| error.to_string())?;
        Ok(JobState::Done)
    }

    /// Prefer the prepared file from a done `prepare` job; else resolve live.
    fn find_audio_for(&self, track_id: &str) -> Result<PathBuf, String> {
        for job in self.queue.list(Some(JobState::Done), 50).map_err(|error| error.to_string())? {
            if job.track_id != track_id || job.kind != JOB_PREPARE {
                continue;
            }
            if let Some(payload) = job.payload.as_deref() {
                if let Ok(value) = serde_json::from_str::<serde_json::Value>(payload) {
                    if let Some(path) = value.get("playback").and_then(|v| v.as_str()) {
                        let path = PathBuf::from(path);
                        if path.exists() {
                            return Ok(path);
                        }
                    }
                }
            }
        }
        let (handle, _) = self.resolver.resolve(track_id)?;
        let dir = self.home.track_dir(track_id);
        let original = dir.join(format!("original{}", extension_for(&handle.mime_type, &handle.url)));
        if original.exists() {
            return Ok(original);
        }
        Err(format!("no cached audio for track {track_id}"))
    }
}

fn extension_for(mime: &str, url: &str) -> &'static str {
    match mime {
        "audio/flac" => ".flac",
        "audio/ogg" => ".ogg",
        "audio/wav" => ".wav",
        "audio/mp4" | "audio/aac" => ".m4a",
        _ => {
            if url.to_ascii_lowercase().ends_with(".flac") {
                ".flac"
            } else if url.to_ascii_lowercase().ends_with(".wav") {
                ".wav"
            } else {
                ".mp3"
            }
        }
    }
}

fn tracing_or_none(_error: &str) {
    // The app subscribes to JobEvents; nothing to log here by design.
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::queue::SqliteQueue;
    use openmix_core::types::{LicenseInfo, LicenseKind};
    use rusqlite::Connection;

    struct StubResolver;
    impl SourceResolver for StubResolver {
        fn resolve(&self, track_id: &str) -> Result<(StreamHandle, TrackMetadata), String> {
            Ok((
                StreamHandle { url: format!("file:///music/{track_id}.mp3"), mime_type: "audio/mpeg".into(), expires_at: None, is_preview: false },
                TrackMetadata {
                    id: track_id.into(),
                    source: "local".into(),
                    source_track_id: track_id.into(),
                    title: "t".into(),
                    artist: "a".into(),
                    album: None,
                    duration_sec: None,
                    artwork_url: None,
                    isrc: None,
                    license: LicenseInfo {
                        kind: LicenseKind::UserOwned,
                        name: "owned".into(),
                        url: None,
                        allows_download: true,
                        allows_remix: false,
                        allows_commercial: None,
                    },
                    is_preview: false,
                    source_url: None,
                    attribution: None,
                    explicit: None,
                    bpm_hint: None,
                    gain_hint_db: None,
                },
            ))
        }
    }

    struct StubDownloader;
    impl Downloader for StubDownloader {
        fn fetch(&self, _url: &str, dst: &Path) -> Result<(), String> {
            std::fs::write(dst, b"fake-audio").map_err(|error| error.to_string())
        }
    }

    struct StubAnalyzer {
        offline: bool,
        stems_possible: bool,
    }
    impl Analyzer for StubAnalyzer {
        fn analyze(&self, _path: &Path) -> Result<AnalysisResult, String> {
            if self.offline {
                return Err("analysis worker unreachable".into());
            }
            serde_json::from_value::<AnalysisResult>(serde_json::json!({
                "durationSec": 10.0, "sampleRate": 44100, "bpm": 124.0, "anchorSec": 1.0,
                "beatsPerBar": 4, "tempoConfidence": 0.8, "beatTimes": [1.0, 1.48],
                "key": {"tonic": "A", "mode": "minor", "camelot": "8A", "strength": 0.7,
                        "organic": "A minor", "alternatives": []},
                "stems": {"ffmpeg": true, "ffprobe": true, "numpy": true, "torch": true,
                          "demucs": true, "device": "cpu", "stems": true, "realtime": false, "reasons": []},
                "analysisVersion": "openmix-analysis-1", "elapsedMs": 100.0
            }))
            .map_err(|error: serde_json::Error| error.to_string())
        }
        fn separate(&self, _path: &Path, _out_dir: &Path) -> Result<Option<SeparateResult>, String> {
            if !self.stems_possible {
                return Ok(None);
            }
            Ok(Some(SeparateResult {
                model: "htdemucs".into(),
                device: Some(openmix_worker::types::Device::Cpu),
                stems: [("vocals".to_string(), "C:/stems/vocals.flac".to_string())].into(),
            }))
        }
    }

    struct StubAudio;
    impl AudioProcessor for StubAudio {
        fn normalize(&self, _src: &Path, dst: &Path) -> Result<(), String> {
            std::fs::write(dst, b"loudnorm").map_err(|error| error.to_string())
        }
        fn waveform(&self, _src: &Path, dst: &Path, columns: usize) -> Result<u64, String> {
            let body = format!("{{\"columns\":{columns}}}");
            std::fs::write(dst, &body).map_err(|error| error.to_string())?;
            Ok(body.len() as u64)
        }
    }

    fn harness(analyzer: StubAnalyzer) -> (Pipeline<SqliteQueue>, tempfile_dir::Guard) {
        let home = tempfile_dir::Guard::new("pipeline");
        let db = home.root.join("library.sqlite");
        let library = Arc::new(Mutex::new(Library::open(&db).unwrap()));
        let queue = SqliteQueue::new(Connection::open(&db).unwrap());
        let pipeline = Pipeline {
            queue,
            library,
            resolver: Arc::new(StubResolver),
            downloader: Arc::new(StubDownloader),
            analyzer: Arc::new(analyzer),
            audio: Arc::new(StubAudio),
            home: Home::with_root(home.root.join("openmix")).unwrap(),
            stale_running_ms: 60_000,
            waveform_columns: 800,
        };
        (pipeline, home)
    }

    /// The app upserts the track when a deck loads it (main.rs::load_into);
    /// the FKs in analyses/stems/waveforms require that row before any job runs.
    fn seed_track(pipeline: &Pipeline<SqliteQueue>, track_id: &str) {
        let (_, meta) = StubResolver.resolve(track_id).unwrap();
        pipeline.library.lock().unwrap().upsert_track(&meta).unwrap();
    }

    mod tempfile_dir {
        use std::path::PathBuf;

        pub struct Guard {
            pub root: PathBuf,
        }

        impl Guard {
            pub fn new(label: &str) -> Self {
                let root = std::env::temp_dir().join(format!(
                    "openmix-pipeline-{}-{label}-{}",
                    std::process::id(),
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .unwrap()
                        .as_nanos()
                ));
                std::fs::create_dir_all(&root).unwrap();
                Self { root }
            }
        }

        impl Drop for Guard {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.root);
            }
        }
    }

    #[test]
    fn prepare_drives_the_whole_chain() {
        let (mut pipeline, guard) = harness(StubAnalyzer { offline: false, stems_possible: true });
        seed_track(&pipeline, "local:song");
        pipeline.prepare_track("local:song", 1).unwrap();

        let outcome = pipeline.run_next().unwrap().expect("prepare job");
        assert_eq!(outcome.final_state, JobState::Done);
        let dir = pipeline.home.track_dir("local:song");
        assert!(dir.join("original.mp3").exists());
        assert!(dir.join("normalized.wav").exists());
        let analysis = pipeline
            .library
            .lock()
            .unwrap()
            .analysis("local:song")
            .unwrap()
            .expect("analysis stored");
        assert_eq!(analysis.key_camelot, "8A");

        // follow-up stages queued in the documented order (waveform first)
        let queued = pipeline.queue.list(Some(JobState::Queued), 10).unwrap();
        let kinds: Vec<&str> = queued.iter().map(|job| job.kind.as_str()).collect();
        assert!(kinds.contains(&"separate") && kinds.contains(&"waveform"), "{kinds:?}");
        // priority: separate (5) runs before waveform (20)
        let outcome = pipeline.run_next().unwrap().expect("separate job");
        assert_eq!(outcome.final_state, JobState::Done);
        let stem_set = pipeline.library.lock().unwrap().stem_set("local:song").unwrap();
        assert!(stem_set.is_some());

        let outcome = pipeline.run_next().unwrap().expect("waveform job");
        assert_eq!(outcome.final_state, JobState::Done);
        assert!(pipeline.queue.list(Some(JobState::Queued), 10).unwrap().is_empty());
        drop(guard);
    }

    #[test]
    fn offline_worker_still_produces_a_playable_track() {
        let (mut pipeline, _guard) = harness(StubAnalyzer { offline: true, stems_possible: false });
        seed_track(&pipeline, "local:late");
        pipeline.prepare_track("local:late", 1).unwrap();
        let outcome = pipeline.run_next().unwrap().unwrap();
        assert_eq!(outcome.final_state, JobState::Done); // playable regardless
        assert!(outcome.events.iter().any(|event| event.message.as_deref().unwrap_or("").starts_with("analysis deferred")));
        // separate job then skips with a reason instead of failing
        let outcome = pipeline.run_next().unwrap().unwrap();
        assert_eq!(outcome.final_state, JobState::Skipped);
        assert!(outcome
            .events
            .iter()
            .any(|event| event.message.as_deref() == Some("stems unavailable; full mix only")));
        assert!(pipeline.library.lock().unwrap().analysis("local:late").unwrap().is_none());
    }

    #[test]
    fn crashed_running_jobs_resume_automatically() {
        let (mut pipeline, _guard) = harness(StubAnalyzer { offline: false, stems_possible: true });
        seed_track(&pipeline, "local:crash");
        let id = pipeline.prepare_track("local:crash", 1).unwrap();
        // simulate the app dying mid-job: state stuck at 'running', long stale
        // (the manual force_state skips the increment a real claim would add,
        // so the recovery claim is attempt #1)
        pipeline.queue.force_state(id, "running", 120_000).unwrap();
        let outcome = pipeline.run_next().unwrap().unwrap();
        assert_eq!(outcome.final_state, JobState::Done);
        let job = pipeline.queue.get(id).unwrap().unwrap();
        assert_eq!(job.attempts, 1);
        assert_eq!(job.state, JobState::Done);
    }

    #[test]
    fn enqueue_is_idempotent_while_pending() {
        let (pipeline, _guard) = harness(StubAnalyzer { offline: false, stems_possible: true });
        let first = pipeline.prepare_track("local:solo", 1).unwrap();
        let second = pipeline.prepare_track("local:solo", 1).unwrap();
        assert_eq!(first, second);
        assert_eq!(pipeline.queue.list(Some(JobState::Queued), 10).unwrap().len(), 1);
    }

    #[test]
    fn slugs_survive_windows_ids() {
        assert_eq!(slugify("local:C:\\Music\\a:b.mp3"), "local_C__Music_a_b_mp3");
        assert_eq!(slugify("deezer:12345"), "deezer_12345");
    }
}
