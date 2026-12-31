//! SoundCloud via the official v2 API — full-length streams, no scraping.
//!
//! The catch: SoundCloud stopped accepting *new* API applications in 2023, so
//! this source only works with a legacy `client_id` (env `SOUNDCLOUD_CLIENT_ID`)
//! — it is therefore opt-in and never silently enabled. With one, the API is
//! the sanctioned path: `streamable` tracks serve their full audio from
//! `/tracks/{id}/stream` (the API 302-redirects to the CDN; ffmpeg and reqwest
//! both follow). Tracks the uploader left non-streamable are filtered out, and
//! `downloadable` decides the per-track offline flag. See `docs/LEGAL.md`.

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};
use serde_json::Value;
use std::sync::Arc;

use crate::fetch::{build_url, JsonFetcher};

pub const SOUNDCLOUD_BASE_URL: &str = "https://api.soundcloud.com";
pub const SOUNDCLOUD_ENV_CLIENT_ID: &str = "SOUNDCLOUD_CLIENT_ID";
pub const MAX_LIMIT: usize = 50;

pub struct SoundCloudOptions {
    pub client_id: String,
}

impl Default for SoundCloudOptions {
    fn default() -> Self {
        Self { client_id: String::new() }
    }
}

pub struct SoundCloudSource {
    base_url: String,
    fetcher: Arc<dyn JsonFetcher>,
    options: SoundCloudOptions,
}

impl SoundCloudSource {
    pub fn new(fetcher: Arc<dyn JsonFetcher>, options: SoundCloudOptions) -> Result<Self, SourceError> {
        if options.client_id.trim().is_empty() {
            return Err(SourceError::new(
                "soundcloud",
                "SoundCloudSource requires SOUNDCLOUD_CLIENT_ID (legacy app key; new registrations are closed)",
            ));
        }
        Ok(Self { base_url: SOUNDCLOUD_BASE_URL.to_string(), fetcher, options })
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    fn get(&self, path: &str, params: &[(&str, Option<String>)]) -> Result<Value, SourceError> {
        let mut all: Vec<(&str, Option<String>)> =
            vec![("client_id", Some(self.options.client_id.clone()))];
        all.extend(params.iter().map(|(key, value)| (*key, value.clone())));
        self.fetcher.get_json(&build_url(&self.base_url, path, &all))
    }
}

/// Map a `/tracks` API payload. `None` for non-streamable or malformed items.
pub fn map_soundcloud_track(raw: &Value) -> Option<TrackMetadata> {
    let source_track_id = match raw.get("id") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => return None,
    };
    if !raw.get("streamable").and_then(Value::as_bool).unwrap_or(false) {
        return None;
    }
    let title = raw.get("title").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let title = if title.is_empty() { "Untitled".to_string() } else { title };
    let artist = raw
        .get("user")
        .and_then(|user| user.get("username"))
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim()
        .to_string();
    let downloadable = raw.get("downloadable").and_then(Value::as_bool).unwrap_or(false);
    // SoundCloud is "all rights reserved" unless the uploader states otherwise;
    // the API carries no licence field, so remix/commercial stay closed.
    let license = LicenseInfo {
        kind: LicenseKind::Unknown,
        name: "SoundCloud terms (rights with uploader)".to_string(),
        url: None,
        allows_download: downloadable,
        allows_remix: false,
        allows_commercial: Some(false),
    };
    Some(TrackMetadata {
        id: make_track_id("soundcloud", &source_track_id).ok()?,
        source: "soundcloud".to_string(),
        source_track_id,
        title: title.clone(),
        artist: artist.clone(),
        album: None,
        // duration is milliseconds in the API; full_duration is the true length
        // when the track is cut for embedding.
        duration_sec: raw
            .get("full_duration")
            .and_then(Value::as_f64)
            .or_else(|| raw.get("duration").and_then(Value::as_f64))
            .map(|millis| millis / 1000.0),
        artwork_url: raw.get("artwork_url").and_then(Value::as_str).map(str::to_string),
        isrc: None,
        license,
        is_preview: false,
        source_url: raw.get("permalink_url").and_then(Value::as_str).map(str::to_string),
        attribution: Some(format!(
            "\"{title}\" by {} — SoundCloud",
            if artist.is_empty() { "unknown artist" } else { &artist }
        )),
        explicit: None,
        bpm_hint: None,
        gain_hint_db: None,
    })
}

impl TrackSource for SoundCloudSource {
    fn id(&self) -> String {
        "soundcloud".to_string()
    }

    fn display_name(&self) -> String {
        "SoundCloud".to_string()
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            search: true,
            full_length: true,
            previews_only: false,
            offline_download: false, // per-track: see license.allows_download
            requires_credentials: true,
        }
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(SearchResult { tracks: vec![], total: None, next_offset: None });
        }
        let offset = query.offset.unwrap_or(0).max(0);
        let limit = query.limit.unwrap_or(20).clamp(1, MAX_LIMIT);
        let body = self.get(
            "/tracks",
            &[("q", Some(text.to_string())), ("limit", Some(limit.to_string())), ("offset", Some(offset.to_string()))],
        )?;
        let items = body.as_array().cloned().unwrap_or_default();
        let tracks: Vec<TrackMetadata> = items.iter().filter_map(map_soundcloud_track).collect();
        Ok(SearchResult {
            tracks,
            total: None,
            next_offset: if items.len() == limit { Some(offset + limit) } else { None },
        })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let body = self.get(&format!("/tracks/{source_track_id}"), &[])?;
        map_soundcloud_track(&body)
            .ok_or_else(|| SourceError::new("soundcloud", format!("track {source_track_id} is not streamable")))
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        Ok(StreamHandle {
            url: format!(
                "{}/tracks/{source_track_id}/stream?client_id={}",
                self.base_url, self.options.client_id
            ),
            mime_type: "audio/mpeg".to_string(),
            expires_at: None,
            is_preview: false,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn canned(payload: Value) -> Arc<dyn JsonFetcher> {
        struct Fixed(Value);
        impl JsonFetcher for Fixed {
            fn get_json(&self, _url: &str) -> Result<Value, SourceError> {
                Ok(self.0.clone())
            }
        }
        Arc::new(Fixed(payload))
    }

    #[test]
    fn requires_client_id() {
        assert!(SoundCloudSource::new(canned(json!([])), SoundCloudOptions::default()).is_err());
    }

    #[test]
    fn maps_streamable_track_ms_duration() {
        let raw = json!({
            "id": 1234,
            "title": "Deep Cut",
            "user": { "username": "Aero" },
            "duration": 194500,
            "full_duration": 194500,
            "streamable": true,
            "downloadable": true,
            "artwork_url": "https://i/1.jpg",
            "permalink_url": "https://soundcloud.com/aero/deep-cut"
        });
        let track = map_soundcloud_track(&raw).unwrap();
        assert_eq!(track.id, "soundcloud:1234");
        assert_eq!(track.duration_sec, Some(194.5));
        assert!(track.license.allows_download); // downloadable=true
        assert!(!track.license.allows_remix); // rights stay with the uploader
        assert_eq!(track.attribution.unwrap(), "\"Deep Cut\" by Aero — SoundCloud");
    }

    #[test]
    fn non_streamable_tracks_are_dropped() {
        let raw = json!({ "id": 1, "title": "x", "streamable": false });
        assert!(map_soundcloud_track(&raw).is_none());
        assert!(map_soundcloud_track(&json!({ "title": "no id" })).is_none());
    }

    #[test]
    fn search_filters_and_paginates() {
        let source = SoundCloudSource::new(
            canned(json!([
                { "id": 1, "title": "One", "streamable": true, "duration": 60000 },
                { "id": 2, "title": "Two", "streamable": false }
            ])),
            SoundCloudOptions { client_id: "cid".into(), ..Default::default() },
        )
        .unwrap();
        let result = source.search(&SearchQuery { text: "one".into(), limit: Some(2), offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.next_offset, Some(2));
    }

    #[test]
    fn stream_url_points_at_the_official_endpoint() {
        let source = SoundCloudSource::new(
            canned(json!([])),
            SoundCloudOptions { client_id: "cid".into(), ..Default::default() },
        )
        .unwrap();
        let handle = source.get_stream_url("1234").unwrap();
        assert_eq!(handle.url, "https://api.soundcloud.com/tracks/1234/stream?client_id=cid");
        assert_eq!(handle.mime_type, "audio/mpeg");
        assert!(!handle.is_preview);
    }
}
