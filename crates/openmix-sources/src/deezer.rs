//! Deezer public API source (no key required, 30-second previews).
//!
//! Legal status: the metadata endpoints are documented open JSON APIs and the
//! preview URLs are the ones Deezer itself publishes. We never try to obtain
//! full-length audio: `full_length` is false and `is_preview` is set on every
//! track so the UI cannot pretend otherwise. Verified against the live API on
//! 2026-12-31.

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};
use serde_json::Value;

use crate::fetch::{build_url, JsonFetcher};

pub const DEEZER_BASE_URL: &str = "https://api.deezer.com";

fn preview_license() -> LicenseInfo {
    LicenseInfo {
        kind: LicenseKind::Preview,
        name: "Deezer 30s preview".to_string(),
        url: Some("https://developer.deezer.com/doc".to_string()),
        allows_download: false,
        allows_remix: false,
        allows_commercial: Some(false),
    }
}

/// Deezer signs previews as `?hdnea=exp=<epoch>~acl=...~hmac=...`.
/// Returns an ISO-8601 UTC timestamp so the cache knows when to re-resolve.
pub fn parse_signed_expiry(url: Option<&str>) -> Option<String> {
    let url = url?;
    let query_start = url.find('?')?;
    let (_, query) = url.split_at(query_start + 1);
    // strip a possible fragment
    let query = query.split('#').next().unwrap_or(query);
    let claim = query
        .split('&')
        .find(|pair| pair.split('=').next() == Some("hdnea"))
        .and_then(|pair| pair.split_once('='))
        .map(|(_, value)| value)?;
    if claim.is_empty() {
        return None;
    }
    for part in claim.split('~') {
        let Some(rest) = part.strip_prefix("exp=") else { continue };
        let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
        if digits.len() >= 9 {
            let epoch: u64 = digits.parse().ok()?;
            if epoch > 0 {
                return Some(crate::timeutil::epoch_to_rfc3339(epoch));
            }
        }
    }
    None
}

fn str_field(raw: &Value, key: &str) -> Option<String> {
    raw.get(key).and_then(Value::as_str).map(str::to_string)
}

fn f64_field(raw: &Value, key: &str) -> Option<f64> {
    raw.get(key).and_then(Value::as_f64)
}

/// Map a Deezer track payload into OpenMix metadata. Exported for tests.
pub fn map_deezer_track(raw: &Value) -> Result<TrackMetadata, SourceError> {
    let source_track_id = match raw.get("id") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => return Err(SourceError::new("deezer", "track payload has no id")),
    };
    let artist = raw
        .get("artist")
        .and_then(|artist| artist.get("name"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let title = str_field(raw, "title").map(|title| title.trim().to_string()).unwrap_or_default();
    let album = raw.get("album");
    Ok(TrackMetadata {
        id: make_track_id("deezer", &source_track_id)?,
        source: "deezer".to_string(),
        isrc: str_field(raw, "isrc").filter(|isrc| !isrc.is_empty()),
        title: if title.is_empty() { "Unknown title".to_string() } else { title },
        artist,
        album: album.and_then(|album| str_field(album, "title")),
        duration_sec: f64_field(raw, "duration"),
        artwork_url: album
            .and_then(|album| str_field(album, "cover_xl").or_else(|| str_field(album, "cover_medium"))),
        license: preview_license(),
        is_preview: true,
        source_url: str_field(raw, "link"),
        attribution: None,
        explicit: raw.get("explicit_lyrics").and_then(Value::as_bool),
        bpm_hint: f64_field(raw, "bpm").filter(|bpm| *bpm > 0.0),
        gain_hint_db: f64_field(raw, "gain"),
        source_track_id,
    })
}

pub struct DeezerSource {
    base_url: String,
    fetcher: std::sync::Arc<dyn JsonFetcher>,
}

impl DeezerSource {
    pub fn new(fetcher: std::sync::Arc<dyn JsonFetcher>) -> Self {
        Self { base_url: DEEZER_BASE_URL.to_string(), fetcher }
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    fn track_url(&self, source_track_id: &str) -> String {
        build_url(&self.base_url, &format!("/track/{}", crate::fetch::urlencode(source_track_id)), &[])
    }
}

impl TrackSource for DeezerSource {
    fn id(&self) -> String {
        "deezer".to_string()
    }

    fn display_name(&self) -> String {
        "Deezer (30s previews)".to_string()
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            search: true,
            full_length: false,
            previews_only: true,
            offline_download: false,
            requires_credentials: false,
        }
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(SearchResult { tracks: vec![], total: None, next_offset: None });
        }
        let offset = query.offset.unwrap_or(0).max(0);
        let limit = query.limit.unwrap_or(25).clamp(1, 50);
        let url = build_url(
            &self.base_url,
            "/search",
            &[("q", Some(text.to_string())), ("limit", Some(limit.to_string())), ("index", Some(offset.to_string()))],
        );
        let raw = self.fetcher.get_json(&url)?;
        let data: Vec<Value> = raw.get("data").and_then(Value::as_array).cloned().unwrap_or_default();
        let tracks = data
            .iter()
            .filter(|track| {
                track.get("preview").and_then(Value::as_str).is_some_and(|preview| !preview.is_empty())
                    && track.get("readable").and_then(Value::as_bool) != Some(false)
            })
            .filter_map(|track| map_deezer_track(track).ok())
            .collect();
        let fetched = data.len();
        // Deezer only pages when it hands back a `next` url, and its pagination
        // is index-based: the next request starts at index + limit regardless
        // of how many rows survived the preview filter.
        let next_offset = if raw.get("next").and_then(Value::as_str).is_some() && fetched > 0 {
            Some(offset + limit)
        } else {
            None
        };
        Ok(SearchResult { tracks, total: raw.get("total").and_then(Value::as_u64).map(|v| v as usize), next_offset })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let raw = self.fetcher.get_json(&self.track_url(source_track_id))?;
        let missing = match raw.get("id") {
            None | Some(Value::Null) => true,
            Some(Value::Number(number)) => number.as_u64().unwrap_or(1) == 0,
            Some(Value::String(text)) => text.is_empty(),
            Some(_) => false,
        };
        if missing {
            return Err(SourceError::new("deezer", format!("Deezer track {source_track_id} not found")));
        }
        map_deezer_track(&raw)
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let raw = self.fetcher.get_json(&self.track_url(source_track_id))?;
        let preview = raw.get("preview").and_then(Value::as_str).filter(|url| !url.is_empty());
        match preview {
            Some(url) => Ok(StreamHandle {
                url: url.to_string(),
                mime_type: "audio/mpeg".to_string(),
                expires_at: parse_signed_expiry(Some(url)),
                is_preview: true,
            }),
            None => Err(SourceError::new("deezer", format!("Deezer track {source_track_id} exposes no playable preview"))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashMap;
    use std::sync::{Arc, Mutex};

    struct Canned {
        responses: Mutex<HashMap<String, Result<Value, String>>>,
        seen: Mutex<Vec<String>>,
    }

    impl Canned {
        fn new() -> Arc<Self> {
            Arc::new(Self { responses: Mutex::new(HashMap::new()), seen: Mutex::new(Vec::new()) })
        }
        fn serve(&self, url_contains: &str, value: Value) {
            self.responses.lock().unwrap().insert(url_contains.to_string(), Ok(value));
        }
    }

    impl JsonFetcher for Canned {
        fn get_json(&self, url: &str) -> Result<Value, SourceError> {
            self.seen.lock().unwrap().push(url.to_string());
            let responses = self.responses.lock().unwrap();
            for (needle, result) in responses.iter() {
                if url.contains(needle) {
                    return result.clone().map_err(|message| SourceError::new("deezer", message));
                }
            }
            Err(SourceError::new("deezer", format!("no canned response for {url}")))
        }
    }

    fn sample_track(id: u64) -> Value {
        serde_json::json!({
            "id": id,
            "title": "  Midnight Groove  ",
            "isrc": "USX1X1234567",
            "link": "https://www.deezer.com/track/1",
            "duration": 212,
            "preview": "https://cdn-preview.dz.com/1.mp3?hdnea=exp=1780000000~acl=/1.mp3*~data=xx~hmac=deadbeef",
            "readable": true,
            "explicit_lyrics": false,
            "bpm": 124.3,
            "gain": -6.2,
            "artist": { "name": "  Test Artist " },
            "album": { "title": "After Hours", "cover_xl": "https://covers/1.jpg" }
        })
    }

    #[test]
    fn maps_payload() {
        let track = map_deezer_track(&sample_track(42)).unwrap();
        assert_eq!(track.id, "deezer:42");
        assert_eq!(track.title, "Midnight Groove");
        assert_eq!(track.artist, "Test Artist");
        assert_eq!(track.duration_sec, Some(212.0));
        assert_eq!(track.bpm_hint, Some(124.3));
        assert!(track.is_preview);
        assert_eq!(track.license.kind, LicenseKind::Preview);
        assert!(!track.license.allows_download);
        assert_eq!(track.isrc.as_deref(), Some("USX1X1234567"));
    }

    #[test]
    fn parses_signed_expiry() {
        let expiry = parse_signed_expiry(Some(
            "https://cdn/1.mp3?hdnea=exp=1780000000~acl=/1.mp3*~data=xx~hmac=ab",
        ))
        .unwrap();
        assert!(expiry.starts_with("2026-"), "got {expiry}");
        assert!(expiry.ends_with('Z'));
        assert_eq!(parse_signed_expiry(Some("https://cdn/1.mp3")), None);
        assert_eq!(parse_signed_expiry(Some("https://cdn/1.mp3?other=1")), None);
        assert_eq!(parse_signed_expiry(None), None);
        assert_eq!(parse_signed_expiry(Some("https://cdn/x.mp3?hdnea=exp=abc~data")), None);
    }

    #[test]
    fn search_filters_unplayable_tracks() {
        let canned = Canned::new();
        canned.serve(
            "/search",
            serde_json::json!({
                "data": [
                    sample_track(1),
                    { "id": 2, "title": "No Preview" },
                    { "id": 3, "title": "Unreadable", "preview": "https://x/3.mp3", "readable": false }
                ],
                "total": 100,
                "next": "https://api.deezer.com/search?index=25"
            }),
        );
        let source = DeezerSource::new(canned.clone()).with_base_url("https://api.deezer.com");
        let result = source.search(&SearchQuery { text: "groove".into(), limit: Some(25), offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.tracks[0].source_track_id, "1");
        assert_eq!(result.total, Some(100));
        assert_eq!(result.next_offset, Some(25));
    }

    #[test]
    fn empty_query_short_circuits() {
        let canned = Canned::new();
        let source = DeezerSource::new(canned.clone());
        let result = source.search(&SearchQuery { text: "   ".into(), limit: None, offset: None }).unwrap();
        assert!(result.tracks.is_empty());
        assert!(canned.seen.lock().unwrap().is_empty(), "no request should be made");
    }

    #[test]
    fn metadata_and_stream_urls() {
        let canned = Canned::new();
        canned.serve("/track/42", sample_track(42));
        canned.serve("/track/0", serde_json::json!({ "id": 0 }));
        canned.serve("/track/7", serde_json::json!({ "id": 7, "title": "x" }));
        let source = DeezerSource::new(canned);
        assert_eq!(source.get_metadata("42").unwrap().id, "deezer:42");
        assert!(source.get_metadata("0").is_err());
        let stream = source.get_stream_url("42").unwrap();
        assert_eq!(stream.mime_type, "audio/mpeg");
        assert!(stream.is_preview);
        assert!(stream.expires_at.is_some());
        assert!(source.get_stream_url("7").is_err());
    }
}
