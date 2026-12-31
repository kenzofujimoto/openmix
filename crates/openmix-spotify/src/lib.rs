//! OPTIONAL Spotify Premium source via librespot (grey zone — disabled by
//! default).
//!
//! WHY THIS EXISTS: the project owner decided (2026-12-31) that a Premium-gated
//! Spotify path belongs in this repo behind explicit opt-in flags. librespot is
//! MIT-licensed open-source software; this crate uses it as a *library*: OAuth
//! login (authorization code + PKCE, the user's own browser), the official Web
//! API for search/metadata, and `librespot-audio` to decrypt the stream of a
//! track the logged-in Premium account is licensed to play, into a local cache
//! file the decks can seek/loop/stretch like any other file.
//!
//! WHAT IT VIOLATES: Spotify's Terms of Service prohibit third-party clients.
//! On 2026-08-10 Spotify also closed the private playback endpoints to custom
//! developer app ids (librespot issue #1737): a developer token authenticates
//! the Web API but is refused by login5 for playback. The upstream workaround
//! (PR #1744) logs the playback session in through Spotify's official DESKTOP
//! client id — deliberate client impersonation, done here and flagged in
//! docs/LEGAL.md. Any residual risk, including the key-delivery refusal of
//! issue #1649 and account enforcement, is the user's. See docs/LEGAL.md §1.
//!
//! WHAT IS NOT HERE: no credential harvesting from browsers, no free-account
//! path (librespot itself refuses non-premium sessions), no bulk catalog
//! export, no publishing tools for decrypted files beyond what the engine does
//! for any local track.
//!
//! Enabling requires BOTH: `enabled: true` here and `OPENMIX_ALLOW_SPOTIFY=1`
//! in the environment. `SPOTIFY_CLIENT_ID` (an app registered at
//! https://developer.spotify.com/dashboard with redirect
//! http://127.0.0.1:8847/callback) is strongly recommended so catalog search
//! gets its own rate-limit quota; the playback session always uses the desktop
//! id regardless. Without a developer app, search reuses the shared desktop
//! token and hits HTTP 429 quickly.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};

pub mod backend;

pub use backend::LibrespotBackend;

pub const SPOTIFY_ENV_FLAG: &str = "OPENMIX_ALLOW_SPOTIFY";
pub const SPOTIFY_ENV_CLIENT_ID: &str = "SPOTIFY_CLIENT_ID";
pub const SPOTIFY_ENV_REDIRECT_URI: &str = "SPOTIFY_REDIRECT_URI";
pub const DEFAULT_REDIRECT_URI: &str = "http://127.0.0.1:8847/callback";
pub const MAX_LIMIT: usize = 50;

const DISABLED_MESSAGE: &str = concat!(
    "The Spotify source is disabled. It streams a third-party catalogue through an unofficial ",
    "client, which breaches Spotify's ToS and carries account risk on the logged-in account. Set ",
    "enabled: true and OPENMIX_ALLOW_SPOTIFY=1, plus SPOTIFY_CLIENT_ID, only on an account whose ",
    "owner accepts that. See docs/LEGAL.md.",
);

/// Provider-neutral track payload: what the Web API returns, already flattened.
#[derive(Debug, Clone, PartialEq)]
pub struct SpotifyTrackDto {
    /// base62 track id (the part after `spotify:track:`).
    pub id: String,
    pub uri: String,
    pub title: String,
    pub artist: String,
    pub album: Option<String>,
    pub artwork_url: Option<String>,
    pub duration_sec: Option<f64>,
    pub isrc: Option<String>,
    pub explicit: bool,
}

/// Seam between the `TrackSource` and the network/crypto machinery, so the
/// mapping and gating are unit-tested without a Spotify account (the same
/// pattern `YtdlpSource` uses with `CommandRunner`).
pub trait SpotifyBackend: Send + Sync {
    fn search(&self, query: &str, limit: usize, offset: usize) -> Result<Vec<SpotifyTrackDto>, String>;
    fn metadata(&self, track_id: &str) -> Result<SpotifyTrackDto, String>;
    /// Decrypts (or reuses the cache of) the full track and returns the local
    /// file path. The caller never receives a playable URL — the file is the
    /// hand-off.
    fn audio_file(&self, track_id: &str) -> Result<PathBuf, String>;
}

/// License posture shared by every spotify track: personal use only.
pub fn spotify_license() -> LicenseInfo {
    LicenseInfo {
        kind: LicenseKind::Unknown,
        name: "Spotify Premium stream — private use only".to_string(),
        url: Some("https://www.spotify.com/legal/end-user-agreement/".to_string()),
        allows_download: false,
        allows_remix: false,
        allows_commercial: Some(false),
    }
}

pub fn map_spotify_track(dto: &SpotifyTrackDto) -> Result<TrackMetadata, SourceError> {
    if dto.id.is_empty() {
        return Err(SourceError::new("spotify", "track payload has no id"));
    }
    Ok(TrackMetadata {
        id: make_track_id("spotify", &dto.id)?,
        source: "spotify".to_string(),
        source_track_id: dto.id.clone(),
        title: dto.title.clone(),
        artist: dto.artist.clone(),
        album: dto.album.clone(),
        duration_sec: dto.duration_sec,
        artwork_url: dto.artwork_url.clone(),
        isrc: dto.isrc.clone(),
        license: spotify_license(),
        is_preview: false,
        source_url: Some(format!("https://open.spotify.com/track/{}", dto.id)),
        attribution: Some(
            "Spotify (Premium) — personal use only; publishing edits or re-streaming breaches Spotify ToS."
                .to_string(),
        ),
        explicit: Some(dto.explicit),
        bpm_hint: None,
        gain_hint_db: None,
    })
}

/// Windows-safe `file://` URL (the app's `to_local_path` reverses it).
pub fn path_to_file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let looks_like_drive = text.len() >= 2 && text.as_bytes()[1] == b':' && text.as_bytes()[0].is_ascii_alphabetic();
    if looks_like_drive {
        format!("file:///{text}")
    } else if text.starts_with('/') {
        format!("file://{text}")
    } else {
        format!("file:///{}", text.trim_start_matches('/'))
    }
}

pub struct SpotifySourceOptions {
    /// Must be true, and `OPENMIX_ALLOW_SPOTIFY=1` must also be set.
    pub enabled: bool,
    /// Test seam: fake environment; `None` = real process env.
    pub env: Option<HashMap<String, String>>,
    /// Injected backend; `None` builds a [`LibrespotBackend`] from the env.
    pub backend: Option<Arc<dyn SpotifyBackend>>,
    /// Where decrypted files + the OAuth token live.
    pub data_dir: Option<PathBuf>,
}

impl Default for SpotifySourceOptions {
    fn default() -> Self {
        Self { enabled: false, env: None, backend: None, data_dir: None }
    }
}

pub struct SpotifySource {
    backend: Arc<dyn SpotifyBackend>,
    capabilities: SourceCapabilities,
}

impl SpotifySource {
    pub fn new(options: SpotifySourceOptions) -> Result<Self, SourceError> {
        let env_value = |key: &str| -> Option<String> {
            options
                .env
                .as_ref()
                .and_then(|env| env.get(key).cloned())
                .or_else(|| std::env::var(key).ok())
        };
        let allowed = env_value(SPOTIFY_ENV_FLAG);
        if !options.enabled || allowed.as_deref() != Some("1") {
            return Err(SourceError::new("spotify", DISABLED_MESSAGE));
        }
        let backend = match options.backend {
            Some(backend) => backend,
            None => {
                // A custom client id is now OPT-IN: leaving it unset uses the
                // upstream desktop-id recipe, the only one that clears
                // Spotify's 2026-08 playback gate. If a custom id is supplied,
                // we keep the old custom-app redirect behaviour.
                let client_id = env_value(SPOTIFY_ENV_CLIENT_ID).filter(|id| !id.trim().is_empty());
                let redirect_uri = env_value(SPOTIFY_ENV_REDIRECT_URI).filter(|id| !id.trim().is_empty());
                let data_dir = options
                    .data_dir
                    .or_else(|| {
                        std::env::var_os("USERPROFILE")
                            .or_else(|| std::env::var_os("HOME"))
                            .map(|h| PathBuf::from(h).join(".openmix").join("spotify"))
                    })
                    .unwrap_or_else(|| PathBuf::from("spotify-cache"));
                Arc::new(
                    LibrespotBackend::new(client_id, redirect_uri, data_dir)
                        .map_err(|error| SourceError::new("spotify", error))?,
                )
            }
        };
        Ok(Self {
            backend,
            capabilities: SourceCapabilities {
                search: true,
                full_length: true,
                previews_only: false,
                // The decrypted file is a playback cache, not a licence to keep
                // and redistribute copies.
                offline_download: false,
                requires_credentials: true,
            },
        })
    }
}

impl TrackSource for SpotifySource {
    fn id(&self) -> String {
        "spotify".to_string()
    }

    fn display_name(&self) -> String {
        "Spotify (Premium, grey zone)".to_string()
    }

    fn capabilities(&self) -> SourceCapabilities {
        self.capabilities
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(SearchResult { tracks: vec![], total: None, next_offset: None });
        }
        let offset = query.offset.unwrap_or(0).max(0);
        let limit = query.limit.unwrap_or(20).clamp(1, MAX_LIMIT);
        let items = self
            .backend
            .search(text, limit, offset)
            .map_err(|message| SourceError::new("spotify", message))?;
        let next = offset + items.len();
        let tracks = items.iter().filter_map(|dto| map_spotify_track(dto).ok()).collect();
        Ok(SearchResult { tracks, total: None, next_offset: Some(next) })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let dto = self
            .backend
            .metadata(source_track_id)
            .map_err(|message| SourceError::new("spotify", message))?;
        map_spotify_track(&dto)
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let path = self
            .backend
            .audio_file(source_track_id)
            .map_err(|message| SourceError::new("spotify", message))?;
        let extension = path
            .extension()
            .and_then(|e| e.to_str())
            .unwrap_or("ogg")
            .to_ascii_lowercase();
        let mime = match extension.as_str() {
            "mp3" => "audio/mpeg",
            "flac" => "audio/flac",
            _ => "audio/ogg",
        };
        Ok(StreamHandle {
            url: path_to_file_url(&path),
            mime_type: mime.to_string(),
            // The cache file outlives the session; the account gate is the
            // login, not an expiring URL.
            expires_at: None,
            is_preview: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    struct StubBackend {
        dto: SpotifyTrackDto,
        audio: PathBuf,
    }

    impl SpotifyBackend for StubBackend {
        fn search(&self, query: &str, _limit: usize, _offset: usize) -> Result<Vec<SpotifyTrackDto>, String> {
            if query == "boom" {
                return Err("web api 403".to_string());
            }
            Ok(vec![self.dto.clone()])
        }
        fn metadata(&self, _track_id: &str) -> Result<SpotifyTrackDto, String> {
            Ok(self.dto.clone())
        }
        fn audio_file(&self, _track_id: &str) -> Result<PathBuf, String> {
            Ok(self.audio.clone())
        }
    }

    fn dto() -> SpotifyTrackDto {
        SpotifyTrackDto {
            id: "0tgypKEEEnarR2Vr5bTsQ3".into(),
            uri: "spotify:track:0tgypKEEEnarR2Vr5bTsQ3".into(),
            title: "Strobe".into(),
            artist: "Deadmau5".into(),
            album: Some("For Lack of a Better Name".into()),
            artwork_url: Some("https://i/album.jpg".into()),
            duration_sec: Some(634.0),
            isrc: Some("CAA681000083".into()),
            explicit: false,
        }
    }

    fn options(backend: Arc<dyn SpotifyBackend>, flag: &str) -> SpotifySourceOptions {
        let mut env = HashMap::new();
        if flag == "1" {
            env.insert(SPOTIFY_ENV_FLAG.to_string(), "1".to_string());
        }
        SpotifySourceOptions { enabled: true, env: Some(env), backend: Some(backend), data_dir: None }
    }

    #[test]
    fn requires_both_switches() {
        let backend = Arc::new(StubBackend { dto: dto(), audio: PathBuf::from("x.ogg") });
        assert!(SpotifySource::new(options(backend.clone(), "")).is_err());
        let mut off = options(backend.clone(), "1");
        off.enabled = false;
        assert!(SpotifySource::new(off).is_err());
        assert!(SpotifySource::new(options(backend, "1")).is_ok());
    }

    #[test]
    fn real_backend_needs_client_id() {
        let mut env = HashMap::new();
        env.insert(SPOTIFY_ENV_FLAG.to_string(), "1".to_string());
        // no SPOTIFY_CLIENT_ID anywhere in this test env
        env.insert(SPOTIFY_ENV_CLIENT_ID.to_string(), String::new());
        let source = SpotifySource::new(SpotifySourceOptions {
            enabled: true,
            env: Some(env),
            backend: None,
            data_dir: Some(std::env::temp_dir()),
        });
        // a real backend now builds WITHOUT a client id: empty/absent falls
        // back to the upstream desktop-id recipe (no network at construction).
        assert!(source.is_ok());
    }

    #[test]
    fn maps_track_with_conservative_license() {
        let track = map_spotify_track(&dto()).unwrap();
        assert_eq!(track.id, "spotify:0tgypKEEEnarR2Vr5bTsQ3");
        assert_eq!(track.isrc.as_deref(), Some("CAA681000083"));
        assert_eq!(track.duration_sec, Some(634.0));
        assert!(!track.license.allows_download);
        assert!(!track.license.allows_remix);
        assert_eq!(track.license.allows_commercial, Some(false));
        assert_eq!(track.source_url.unwrap(), "https://open.spotify.com/track/0tgypKEEEnarR2Vr5bTsQ3");
        assert!(map_spotify_track(&SpotifyTrackDto { id: String::new(), ..dto() }).is_err());
    }

    #[test]
    fn search_and_stream_via_backend() {
        let backend = Arc::new(StubBackend { dto: dto(), audio: PathBuf::from(r"C:\cache\0tgyp.ogg") });
        let source = SpotifySource::new(options(backend, "1")).unwrap();
        let result = source.search(&SearchQuery { text: "deadmau5".into(), limit: Some(5), offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.next_offset, Some(1));
        let boom = source.search(&SearchQuery { text: "boom".into(), limit: None, offset: None });
        assert!(boom.unwrap_err().message.contains("403"));
        let handle = source.get_stream_url("0tgyp").unwrap();
        assert_eq!(handle.url, "file:///C:/cache/0tgyp.ogg");
        assert_eq!(handle.mime_type, "audio/ogg");
    }

    #[test]
    fn file_urls_are_windows_safe() {
        assert_eq!(path_to_file_url(Path::new(r"C:\Users\u\.openmix\spotify\a.mp3")), "file:///C:/Users/u/.openmix/spotify/a.mp3");
        assert_eq!(path_to_file_url(Path::new("/home/u/a.flac")), "file:///home/u/a.flac");
    }

    #[test]
    fn web_api_payload_shape_is_parsed_by_backend() {
        // guard the exact field paths LibrespotBackend reads
        let payload = json!({
            "tracks": { "items": [ {
                "id": "abc", "uri": "spotify:track:abc", "name": "One",
                "artists": [{ "name": "X" }],
                "album": { "name": "A", "images": [{ "url": "https://i/a.jpg" }] },
                "duration_ms": 210000, "explicit": false,
                "external_ids": { "isrc": "USX1" }
            } ] }
        });
        let item = &payload["tracks"]["items"][0];
        assert_eq!(item["id"].as_str().unwrap(), "abc");
        assert_eq!(item["artists"][0]["name"].as_str().unwrap(), "X");
        assert_eq!(item["album"]["images"][0]["url"].as_str().unwrap(), "https://i/a.jpg");
        assert_eq!(item["duration_ms"].as_f64().unwrap() / 1000.0, 210.0);
        assert_eq!(item["external_ids"]["isrc"].as_str().unwrap(), "USX1");
    }

    /// Real login + search + decrypt path, end to end. Run with:
    ///   `$env:OPENMIX_ALLOW_SPOTIFY='1'; $env:SPOTIFY_CLIENT_ID='<id>';`
    ///   `cargo test -p openmix-spotify live_login -- --ignored --nocapture`
    /// The first call opens the browser; approve with the Premium account.
    #[test]
    #[ignore = "requires a real Spotify login + Premium account"]
    fn live_login_search_and_decrypt() {
        use std::time::Instant;
        std::env::set_var(SPOTIFY_ENV_FLAG, "1");
        let source = SpotifySource::new(SpotifySourceOptions { enabled: true, ..Default::default() })
            .expect("SPOTIFY_CLIENT_ID must be set for the live test");
        let started = Instant::now();
        let results = source
            .search(&SearchQuery { text: "deadmau5 strobe".into(), limit: Some(5), offset: None })
            .expect("live search failed (approve the browser login if it opened)");
        assert!(!results.tracks.is_empty(), "no tracks returned");
        let track = &results.tracks[0];
        println!(
            "search ok in {:?}: {} - {} ({} s)",
            started.elapsed(),
            track.artist,
            track.title,
            track.duration_sec.unwrap_or_default()
        );
        let decrypt_started = Instant::now();
        let handle = source
            .get_stream_url(&track.source_track_id)
            .expect("decrypt failed - audio key refusal (librespot #1649) or session issue");
        let rest = handle.url.strip_prefix("file://").unwrap_or(&handle.url);
        let windows_drive_form = rest.starts_with('/') && rest.chars().nth(1) == Some(':');
        let path = PathBuf::from(if windows_drive_form { &rest[1..] } else { rest });
        let size = std::fs::metadata(&path).expect("decrypted file missing").len();
        println!("decrypted {} bytes of {} in {:?}", size, path.display(), decrypt_started.elapsed());
        assert!(handle.url.starts_with("file://"));
        assert!(size > 1_000_000, "suspiciously small decrypt");
    }
}
