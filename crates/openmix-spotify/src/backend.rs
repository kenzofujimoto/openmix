//! The real backend: OAuth (PKCE) login, Web API search/metadata, and
//! librespot-audio decryption to a local cache file.
//!
//! All librespot calls are async; this crate's `TrackSource` is synchronous, so
//! the backend owns one tokio runtime and `block_on`s into it — the same bridge
//! the loader thread already uses for ffmpeg and HTTP.

use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use librespot_audio::AudioFile;
use librespot_core::authentication::Credentials;
use librespot_core::config::SessionConfig;
use librespot_core::session::Session;
use librespot_core::spotify_id::SpotifyId;
use librespot_core::spotify_uri::SpotifyUri;
use librespot_metadata::audio::AudioFileFormat;
use librespot_metadata::{Metadata, Track};
use librespot_oauth::OAuthClientBuilder;
use serde::{Deserialize, Serialize};

use crate::{SpotifyBackend, SpotifyTrackDto, DEFAULT_REDIRECT_URI, MAX_LIMIT};

/// Spotify's OFFICIAL desktop client id (KEYMASTER in librespot; the same one
/// `SessionConfig::default()` uses). Since the 2026-08-10 server-side
/// lockdown (librespot issue #1737) tokens minted by custom developer apps
/// authenticate the Web API but are refused by login5 for playback sessions;
/// the upstream working recipe (librespot PR #1744, examples/get_creds.rs)
/// logs in through this id with its whitelisted loopback redirect. Using it
/// is deliberate client impersonation — one more reason this crate stays
/// opt-in and documented in docs/LEGAL.md.
pub const DESKTOP_REDIRECT_URI: &str = "http://127.0.0.1:8898/login";

const SCOPES: [&str; 1] = ["streaming"];
const WEB_API: &str = "https://api.spotify.com/v1";

/// Persisted token state. `OAuthToken.expires_at` is a monotonic `Instant`, so
/// the remaining lifetime is converted to wall-clock time before saving.
/// `client_id` guards against reusing a token minted for a different app
/// (e.g. the old custom-app default) against the current flow.
#[derive(Serialize, Deserialize)]
struct StoredToken {
    access_token: String,
    refresh_token: String,
    expires_at_ms: u64,
    client_id: String,
}

/// One OAuth login context. Post-2026 we need TWO: the user's own developer
/// app for the (per-token rate-limited) Web API, and the official desktop id
/// for the login5 playback session that Spotify now gates on client id.
pub struct OAuthFlow {
    client_id: String,
    redirect_uri: String,
    token_file: &'static str,
}

pub struct LibrespotBackend {
    /// Web API search/metadata token source (developer app when configured).
    api: OAuthFlow,
    /// Playback session token source (desktop id recipe from librespot #1744).
    playback: OAuthFlow,
    data_dir: PathBuf,
    http: reqwest::blocking::Client,
    runtime: tokio::runtime::Runtime,
    session: Mutex<Option<Session>>,
}

impl LibrespotBackend {
    /// `client_id: None` makes the Web API reuse the desktop-id token (it
    /// works but shares a global rate budget, so 429s are likely). Setting
    /// `SPOTIFY_CLIENT_ID` gives search its own quota; the playback session
    /// ALWAYS uses the desktop id, the only one clearing the 2026 gate.
    pub fn new(client_id: Option<String>, redirect_uri: Option<String>, data_dir: impl Into<PathBuf>) -> Result<Self, String> {
        let data_dir = data_dir.into();
        fs::create_dir_all(&data_dir).map_err(|error| format!("cannot create spotify cache dir: {error}"))?;
        let runtime = tokio::runtime::Runtime::new().map_err(|error| error.to_string())?;
        let desktop_id = SessionConfig::default().client_id.clone();
        let playback = OAuthFlow {
            client_id: desktop_id.clone(),
            redirect_uri: DESKTOP_REDIRECT_URI.to_string(),
            token_file: "token-playback.json",
        };
        let api = match client_id.filter(|id| !id.trim().is_empty()) {
            Some(id) => OAuthFlow {
                client_id: id,
                redirect_uri: redirect_uri.unwrap_or_else(|| DEFAULT_REDIRECT_URI.to_string()),
                token_file: "token-api.json",
            },
            None => OAuthFlow {
                client_id: desktop_id,
                redirect_uri: DESKTOP_REDIRECT_URI.to_string(),
                token_file: "token-playback.json",
            },
        };
        Ok(Self {
            api,
            playback,
            data_dir,
            http: reqwest::blocking::Client::builder()
                .timeout(Duration::from_secs(20))
                .user_agent(concat!("openmix-spotify/", env!("CARGO_PKG_VERSION")))
                .build()
                .map_err(|error| error.to_string())?,
            runtime,
            session: Mutex::new(None),
        })
    }

    fn token_path(&self, flow: &OAuthFlow) -> PathBuf {
        self.data_dir.join(flow.token_file)
    }

    fn stored_token(&self, flow: &OAuthFlow) -> Option<StoredToken> {
        let text = fs::read_to_string(self.token_path(flow)).ok()?;
        let stored: StoredToken = serde_json::from_str(&text).ok()?;
        (stored.client_id == flow.client_id).then_some(stored)
    }

    fn save_token(&self, flow: &OAuthFlow, token: &librespot_oauth::OAuthToken) -> Result<(), String> {
        let remaining = token.expires_at.saturating_duration_since(Instant::now()).as_secs();
        let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?.as_millis() as u64;
        let stored = StoredToken {
            access_token: token.access_token.clone(),
            refresh_token: token.refresh_token.clone(),
            expires_at_ms: now_ms + remaining * 1000,
            client_id: flow.client_id.clone(),
        };
        let json = serde_json::to_string_pretty(&stored).map_err(|error| error.to_string())?;
        fs::write(self.token_path(flow), json).map_err(|error| error.to_string())
    }

    fn oauth_client(&self, flow: &OAuthFlow) -> Result<librespot_oauth::OAuthClient, String> {
        OAuthClientBuilder::new(&flow.client_id, &flow.redirect_uri, SCOPES.to_vec())
            .open_in_browser()
            .build()
            .map_err(|error| format!("oauth client setup failed: {error}"))
    }

    /// Valid access token for one flow, refreshing or logging in as needed.
    /// The first login opens the browser and blocks until the user approves.
    fn access_token(&self, flow: &OAuthFlow) -> Result<String, String> {
        let client = self.oauth_client(flow)?;
        if let Some(stored) = self.stored_token(flow) {
            let now_ms = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|error| error.to_string())?.as_millis() as u64;
            if stored.expires_at_ms > now_ms + 60_000 {
                return Ok(stored.access_token);
            }
            match client.refresh_token(&stored.refresh_token) {
                Ok(token) => {
                    self.save_token(flow, &token)?;
                    return Ok(token.access_token);
                }
                Err(error) => {
                    // refresh tokens are single-use on rotation failures; fall
                    // through to a fresh browser login rather than dead-ending.
                    eprintln!("spotify token refresh failed ({error}); signing in again");
                }
            }
        }
        let token = client
            .get_access_token()
            .map_err(|error| format!(
                "spotify login failed: {error} (add {} to the app's redirect URIs if this is a custom client)",
                flow.redirect_uri
            ))?;
        self.save_token(flow, &token)?;
        Ok(token.access_token)
    }

    /// Connected librespot session (cached; re-login on demand).
    fn session(&self) -> Result<Session, String> {
        if let Some(session) = self.session.lock().map_err(|_| "session lock poisoned")?.clone() {
            return Ok(session);
        }
        let token = self.access_token(&self.playback)?;
        // Session::new grabs tokio::runtime::Handle::current() (session.rs:159),
        // so it must run inside this backend's runtime context.
        let session = {
            let _guard = self.runtime.enter();
            Session::new(SessionConfig::default(), None)
        };
        self.runtime
            .block_on(session.connect(Credentials::with_access_token(token), false))
            .map_err(|error| describe_session_error(&error.to_string()))?;
        let connected = session.clone();
        *self.session.lock().map_err(|_| "session lock poisoned")? = Some(connected.clone());
        Ok(connected)
    }

    fn drop_session(&self) {
        if let Ok(mut guard) = self.session.lock() {
            *guard = None;
        }
    }

    fn get_json(&self, url: &str) -> Result<serde_json::Value, String> {
        let token = self.access_token(&self.api)?;
        let response = self
            .http
            .get(url)
            .header(reqwest::header::AUTHORIZATION, format!("Bearer {token}"))
            .send()
            .map_err(|error| error.to_string())?;
        if response.status() == reqwest::StatusCode::TOO_MANY_REQUESTS {
            return Err(
                "spotify Web API rate limit (HTTP 429): wait a minute and retry, or set SPOTIFY_CLIENT_ID to a registered app for a dedicated quota"
                    .to_string(),
            );
        }
        if response.status() == reqwest::StatusCode::UNAUTHORIZED {
            // token revoked server-side; force a refresh/re-login next call
            self.drop_session();
            fs::remove_file(self.token_path(&self.api)).ok();
            return Err("spotify rejected the access token — run the search again to re-login".to_string());
        }
        if !response.status().is_success() {
            return Err(format!("spotify web api HTTP {}", response.status()));
        }
        response.json().map_err(|error| error.to_string())
    }
}

fn describe_session_error(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("premium") || lower.contains("not available in this") {
        return format!("spotify refused the session: {message} (this path requires a Premium account)");
    }
    message.to_string()
}

/// Prefer the highest bitrate the account/format map offers; returns the file
/// id, its bytes-per-second for the fetcher, and the container extension.
/// The bps value is the ASSUMED PLAYBACK RATE used for the read-ahead window
/// (`length + read_ahead_secs * bytes_per_second` in fetch/mod.rs), not the
/// wire bitrate — we download the whole file, so we ask for a 10× window and
/// let the network be the only throttle instead of track-length waits.
fn pick_format(files: &librespot_metadata::audio::AudioFiles) -> Option<(librespot_core::FileId, usize, &'static str)> {
    let candidates: [(AudioFileFormat, usize, &str); 7] = [
        (AudioFileFormat::OGG_VORBIS_320, 400_000, "ogg"),
        (AudioFileFormat::MP3_320, 400_000, "mp3"),
        (AudioFileFormat::MP3_256, 320_000, "mp3"),
        (AudioFileFormat::OGG_VORBIS_160, 200_000, "ogg"),
        (AudioFileFormat::MP3_160, 200_000, "mp3"),
        (AudioFileFormat::OGG_VORBIS_96, 120_000, "ogg"),
        (AudioFileFormat::MP3_96, 120_000, "mp3"),
    ];
    candidates.into_iter().find_map(|(format, bps, ext)| files.get(&format).map(|file| (*file, bps, ext)))
}

fn map_web_track(item: &serde_json::Value) -> Option<SpotifyTrackDto> {
    let id = item.get("id").and_then(serde_json::Value::as_str).filter(|id| !id.is_empty())?.to_string();
    let title = item.get("name").and_then(serde_json::Value::as_str).unwrap_or("Untitled").to_string();
    let artist = item
        .get("artists")
        .and_then(serde_json::Value::as_array)
        .map(|artists| {
            artists
                .iter()
                .filter_map(|artist| artist.get("name").and_then(serde_json::Value::as_str))
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default();
    let album = item.get("album").and_then(|album| album.get("name")).and_then(serde_json::Value::as_str).map(str::to_string);
    let artwork_url = item
        .get("album")
        .and_then(|album| album.get("images"))
        .and_then(serde_json::Value::as_array)
        .and_then(|images| images.first())
        .and_then(|image| image.get("url"))
        .and_then(serde_json::Value::as_str)
        .map(str::to_string);
    let duration_sec = item.get("duration_ms").and_then(serde_json::Value::as_f64).map(|ms| ms / 1000.0);
    let isrc = item
        .get("external_ids")
        .and_then(|ids| ids.get("isrc"))
        .and_then(serde_json::Value::as_str)
        .filter(|isrc| !isrc.is_empty())
        .map(str::to_string);
    Some(SpotifyTrackDto {
        id,
        uri: item.get("uri").and_then(serde_json::Value::as_str).unwrap_or("").to_string(),
        title,
        artist,
        album,
        artwork_url,
        duration_sec,
        isrc,
        explicit: item.get("explicit").and_then(serde_json::Value::as_bool).unwrap_or(false),
    })
}

impl SpotifyBackend for LibrespotBackend {
    fn search(&self, query: &str, limit: usize, offset: usize) -> Result<Vec<SpotifyTrackDto>, String> {
        let url = format!(
            "{WEB_API}/search?type=track&q={}&limit={}&offset={}&market=from_token",
            urlencode(query),
            limit.clamp(1, MAX_LIMIT),
            offset
        );
        let body = self.get_json(&url)?;
        Ok(body
            .get("tracks")
            .and_then(|tracks| tracks.get("items"))
            .and_then(serde_json::Value::as_array)
            .cloned()
            .unwrap_or_default()
            .iter()
            .filter_map(map_web_track)
            .collect())
    }

    fn metadata(&self, track_id: &str) -> Result<SpotifyTrackDto, String> {
        let body = self.get_json(&format!("{WEB_API}/tracks/{track_id}"))?;
        map_web_track(&body).ok_or_else(|| format!("spotify track {track_id} returned no id"))
    }

    fn audio_file(&self, track_id: &str) -> Result<PathBuf, String> {
        for ext in ["ogg", "mp3"] {
            let cached = self.data_dir.join(format!("{track_id}.{ext}"));
            if cached.exists() && cached.metadata().map(|m| m.len()).unwrap_or(0) > 1024 {
                return Ok(cached);
            }
        }
        let session = self.session()?;
        let id = SpotifyId::from_base62(track_id).map_err(|error| format!("bad spotify track id {track_id}: {error}"))?;
        let uri = SpotifyUri::Track { id };
        let outcome = self.runtime.block_on(async {
            let track = <Track as Metadata>::get(&session, &uri).await.map_err(|error| error.to_string())?;
            let (file_id, bytes_per_second, extension) =
                pick_format(&track.files).ok_or_else(|| "no playable format offered for this track".to_string())?;
            let mut audio = AudioFile::open(&session, file_id, bytes_per_second)
                .await
                .map_err(describe_audio_error)?;
            let mut buffer = Vec::new();
            audio.read_to_end(&mut buffer).map_err(|error| error.to_string())?;
            Ok::<_, String>((buffer, extension))
        });
        let (bytes, extension) = match outcome {
            Ok(value) => value,
            Err(error) => {
                // a revoked session token surfaces here too; force re-login next
                // attempt so one failure does not poison the cached session.
                self.drop_session();
                return Err(error);
            }
        };
        let path = self.data_dir.join(format!("{track_id}.{extension}"));
        write_atomic(&path, &bytes)?;
        Ok(path)
    }
}

/// librespot's `audio key error 0 1` is Spotify refusing key delivery; the
/// message here must tell the user that, not stack-trace it.
fn describe_audio_error(error: librespot_core::Error) -> String {
    let message = error.to_string();
    if message.to_ascii_lowercase().contains("audio key") || message.to_ascii_lowercase().contains("key request") {
        return format!(
            "spotify refused the audio key ({message}). This is Spotify's server-side rollout failure \
             (librespot issue #1649): some Premium accounts can no longer obtain keys. Nothing in \
             OpenMix can fix that; see docs/LEGAL.md."
        );
    }
    format!("spotify audio fetch failed: {message}")
}

fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    let temp = path.with_extension("part");
    fs::write(&temp, bytes).map_err(|error| format!("cannot write {}: {error}", temp.display()))?;
    fs::rename(&temp, path).map_err(|error| format!("cannot move into {}: {error}", path.display()))?;
    Ok(())
}

fn urlencode(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for byte in value.as_bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => out.push(*byte as char),
            other => out.push_str(&format!("%{other:02X}")),
        }
    }
    out
}
