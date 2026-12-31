//! OPTIONAL yt-dlp bridge (grey zone — disabled by default).
//!
//! WHY THIS EXISTS: yt-dlp is a widely distributed open-source downloader.
//! This class wraps the binary for a URL the *user* supplies; OpenMix ships no
//! catalog search and no code that bypasses an access control.
//!
//! WHAT IT VIOLATES: downloading audio from a streaming service almost always
//! breaches that service's ToS, and copying a commercially released track is
//! copyright infringement unless a local exception covers it. docs/LEGAL.md §2.
//!
//! WHAT TO USE INSTEAD: own files (LocalFolderSource), JamendoSource (CC),
//! or paid licensed DJ pools.
//!
//! NOT IMPLEMENTED, ON PURPOSE: Spotify-cookie players, SpotDL, Piped —
//! access-control circumvention. (librespot catalogue streaming was added
//! 2026-12-31 as its own double-gated crate, `openmix-spotify`; it is not this
//! module's business.)
//!
//! Enabling requires BOTH `enabled: true` here AND `OPENMIX_ALLOW_YTDLP=1` in
//! the environment, so a stale config file can never switch it on alone.

use std::collections::HashMap;
use std::process::Command;
use std::sync::Arc;

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};
use serde_json::Value;

pub const YTDLP_ENV_FLAG: &str = "OPENMIX_ALLOW_YTDLP";

const DISABLED_MESSAGE: &str = concat!(
    "The yt-dlp bridge is disabled. It downloads third-party catalogue audio, which breaches the source ",
    "service ToS and usually copyright law unless you own the material. Set enabled: true and ",
    "OPENMIX_ALLOW_YTDLP=1 only for content you are licensed to use. See docs/LEGAL.md.",
);

/// Injectable command runner, so tests never spawn a real binary.
pub trait CommandRunner: Send + Sync {
    fn run(&self, binary: &str, args: &[String]) -> Result<String, String>;
}

pub struct ProcessRunner;

impl CommandRunner for ProcessRunner {
    fn run(&self, binary: &str, args: &[String]) -> Result<String, String> {
        let output = Command::new(binary)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .map_err(|error| error.to_string())?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(format!("exit {:?}: {}", output.status.code(), stderr.trim()));
        }
        Ok(String::from_utf8_lossy(&output.stdout).to_string())
    }
}

pub struct YtdlpSourceOptions {
    /// Must be true, and `OPENMIX_ALLOW_YTDLP=1` must also be set.
    pub enabled: bool,
    pub binary: String,
    /// Readable label for the site the URLs come from.
    pub site_label: String,
    /// When true the source only offers clips (overrides is_preview).
    pub previews_only: bool,
    /// Test seam: fake environment; `None` = real process env.
    pub env: Option<HashMap<String, String>>,
    pub runner: Option<Arc<dyn CommandRunner>>,
}

impl Default for YtdlpSourceOptions {
    fn default() -> Self {
        Self {
            enabled: false,
            binary: "yt-dlp".to_string(),
            site_label: "yt-dlp".to_string(),
            previews_only: false,
            env: None,
            runner: None,
        }
    }
}

pub struct YtdlpSource {
    source_id: String,
    display: String,
    binary: String,
    runner: Arc<dyn CommandRunner>,
    previews_only: bool,
    capabilities: SourceCapabilities,
}

impl YtdlpSource {
    pub fn new(options: YtdlpSourceOptions) -> Result<Self, SourceError> {
        let allowed = options
            .env
            .as_ref()
            .and_then(|env| env.get(YTDLP_ENV_FLAG).cloned())
            .or_else(|| std::env::var(YTDLP_ENV_FLAG).ok());
        if !options.enabled || allowed.as_deref() != Some("1") {
            return Err(SourceError::new("ytdlp", DISABLED_MESSAGE));
        }
        let site = options.site_label.trim();
        let site = if site.is_empty() { "yt-dlp" } else { site };
        // Source ids must not contain a colon: parse_track_id splits global ids on it.
        let sanitized: String = site
            .to_ascii_lowercase()
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
            .collect();
        let sanitized = sanitized.trim_matches('-').to_string();
        Ok(Self {
            source_id: format!("ytdlp-{sanitized}"),
            display: format!("{site} (yt-dlp bridge, grey zone)"),
            binary: options.binary,
            runner: options.runner.unwrap_or_else(|| Arc::new(ProcessRunner)),
            previews_only: options.previews_only,
            capabilities: SourceCapabilities {
                // No catalog search: only URLs the user pastes deliberately.
                search: false,
                full_length: !options.previews_only,
                previews_only: options.previews_only,
                offline_download: false,
                requires_credentials: false,
            },
        })
    }

    fn info(&self, source_track_id: &str) -> Result<Value, SourceError> {
        let lower = source_track_id.to_ascii_lowercase();
        if !lower.starts_with("http://") && !lower.starts_with("https://") {
            return Err(SourceError::new(&self.source_id, format!("Expected an http(s) URL, got: {source_track_id}")));
        }
        // Metadata only: `-J` (dump single JSON) never writes an audio file.
        let stdout = self
            .runner
            .run(&self.binary, &["-J".to_string(), "--no-playlist".to_string(), source_track_id.to_string()])
            .map_err(|message| SourceError::new(&self.source_id, format!("yt-dlp failed: {message}")))?;
        let trimmed = stdout.trim();
        if trimmed.is_empty() {
            return Err(SourceError::new(&self.source_id, "yt-dlp returned no metadata"));
        }
        serde_json::from_str(trimmed)
            .map_err(|_| SourceError::new(&self.source_id, "yt-dlp returned unparseable metadata"))
    }
}

impl TrackSource for YtdlpSource {
    fn id(&self) -> String {
        self.source_id.clone()
    }

    fn display_name(&self) -> String {
        self.display.clone()
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities
    }

    fn search(&self, _query: &SearchQuery) -> Result<SearchResult, SourceError> {
        Err(SourceError::new(
            &self.source_id,
            "The yt-dlp bridge intentionally exposes no catalog search. Pass a specific URL you are allowed to use.",
        ))
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let info = self.info(source_track_id)?;
        let unknown_license = LicenseInfo {
            kind: LicenseKind::Unknown,
            name: "Licence unknown — verify before use".to_string(),
            url: None,
            allows_download: false,
            allows_remix: false,
            allows_commercial: Some(false),
        };
        Ok(TrackMetadata {
            id: make_track_id(&self.source_id, source_track_id)?,
            source: self.source_id.clone(),
            source_track_id: source_track_id.to_string(),
            title: info
                .get("title")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|title| !title.is_empty())
                .unwrap_or("Unknown title")
                .to_string(),
            artist: info
                .get("uploader")
                .and_then(Value::as_str)
                .or_else(|| info.get("channel").and_then(Value::as_str))
                .unwrap_or("")
                .trim()
                .to_string(),
            album: None,
            duration_sec: info.get("duration").and_then(Value::as_f64),
            artwork_url: None,
            isrc: None,
            license: unknown_license,
            is_preview: self.previews_only,
            source_url: Some(
                info.get("webpage_url").and_then(Value::as_str).map(str::to_string).unwrap_or_else(|| source_track_id.to_string()),
            ),
            attribution: Some("Source and licence unverified — check before performing or publishing.".to_string()),
            explicit: None,
            bpm_hint: None,
            gain_hint_db: None,
        })
    }

    /// Resolves the audio stream URL reported by yt-dlp. OpenMix plays it from
    /// the cache tier; it never writes extracted audio into the user's music folder.
    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let info = self.info(source_track_id)?;
        let url = info.get("url").and_then(Value::as_str).filter(|url| !url.is_empty());
        match url {
            Some(url) => {
                let format = info.get("format").and_then(Value::as_str).unwrap_or("").to_ascii_lowercase();
                Ok(StreamHandle {
                    url: url.to_string(),
                    // opus streams ship in an Ogg container (audio/webm for
                    // webm-wrapped opus is rare via -f audioonly).
                    mime_type: if format.contains("ogg") || format.contains("opus") {
                        "audio/ogg"
                    } else {
                        "audio/mpeg"
                    }
                    .to_string(),
                    expires_at: None,
                    is_preview: self.previews_only,
                })
            }
            None => Err(SourceError::new(&self.source_id, "yt-dlp returned no streamable URL")),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    struct FakeRunner {
        stdout: String,
        fail: bool,
    }

    impl CommandRunner for FakeRunner {
        fn run(&self, _binary: &str, _args: &[String]) -> Result<String, String> {
            if self.fail {
                Err("yt-dlp: not found".to_string())
            } else {
                Ok(self.stdout.clone())
            }
        }
    }

    fn options(runner: Arc<dyn CommandRunner>, env: &str) -> YtdlpSourceOptions {
        let mut map = HashMap::new();
        if env == "1" {
            map.insert(YTDLP_ENV_FLAG.to_string(), "1".to_string());
        }
        YtdlpSourceOptions {
            enabled: true,
            env: Some(map),
            runner: Some(runner),
            ..Default::default()
        }
    }

    #[test]
    fn requires_both_switches() {
        let runner = Arc::new(FakeRunner { stdout: "{}".into(), fail: false });
        // env flag missing
        assert!(YtdlpSource::new(options(runner.clone(), "")).is_err());
        // enabled false, env set
        let mut off = options(runner.clone(), "1");
        off.enabled = false;
        assert!(YtdlpSource::new(off).is_err());
        // both on
        assert!(YtdlpSource::new(options(runner, "1")).is_ok());
    }

    #[test]
    fn id_sanitizes_site_label() {
        let runner = Arc::new(FakeRunner { stdout: "{}".into(), fail: false });
        let mut opts = options(runner, "1");
        opts.site_label = "My Site: Mix".into();
        let source = YtdlpSource::new(opts).unwrap();
        assert_eq!(source.id(), "ytdlp-my-site--mix");
        assert!(!source.id().contains(':'));
    }

    #[test]
    fn search_is_refused_and_urls_validated() {
        let runner = Arc::new(FakeRunner { stdout: "{}".into(), fail: false });
        let source = YtdlpSource::new(options(runner, "1")).unwrap();
        assert!(source.search(&SearchQuery { text: "anything".into(), limit: None, offset: None }).is_err());
        assert!(source.get_metadata("ftp://nope").is_err());
    }

    #[test]
    fn maps_metadata_and_stream_from_injected_json() {
        let payload = serde_json::json!({
            "title": " Live Set ",
            "uploader": "DJ X",
            "duration": 120,
            "webpage_url": "https://site/watch/1",
            "url": "https://cdn/audio.mp3",
            "format": "opus"
        });
        let runner = Arc::new(FakeRunner { stdout: payload.to_string(), fail: false });
        let source = YtdlpSource::new(options(runner, "1")).unwrap();
        let meta = source.get_metadata("https://site/watch/1").unwrap();
        assert_eq!(meta.title, "Live Set");
        assert_eq!(meta.artist, "DJ X");
        assert_eq!(meta.license.kind, LicenseKind::Unknown);
        assert_eq!(meta.id, "ytdlp-yt-dlp:https://site/watch/1");
        let stream = source.get_stream_url("https://site/watch/1").unwrap();
        assert_eq!(stream.mime_type, "audio/ogg");
    }

    #[test]
    fn binary_failures_become_errors() {
        let runner = Arc::new(FakeRunner { stdout: String::new(), fail: true });
        let source = YtdlpSource::new(options(runner, "1")).unwrap();
        let error = source.get_metadata("https://site/1").unwrap_err();
        assert!(error.message.contains("yt-dlp failed"), "{error}");

        let garbage = Arc::new(FakeRunner { stdout: "   ".into(), fail: false });
        let source = YtdlpSource::new(options(garbage, "1")).unwrap();
        assert!(source.get_metadata("https://site/1").unwrap_err().message.contains("no metadata"));
    }
}
