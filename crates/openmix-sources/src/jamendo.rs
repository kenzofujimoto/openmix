//! Jamendo API source: full-length Creative Commons tracks (the legal tier).
//!
//! Jamendo requires a `client_id` from https://devportal.jamendo.com/ and its
//! API terms require crediting the artist and Jamendo with a link to the track
//! page, so every mapped track carries `attribution` and `source_url` and the
//! UI must show them. CC-BY / CC-BY-SA allow derivative works, the ND variants
//! do not — `license.allows_remix` drives whether publishing an extracted
//! acapella is ok.

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};
use serde_json::Value;
use std::sync::Arc;

use crate::fetch::{build_url, JsonFetcher};

pub const JAMENDO_BASE_URL: &str = "https://api.jamendo.com/v3.0";
pub const MAX_LIMIT: usize = 200;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JamendoAudioFormat {
    Mp31,
    Mp32,
    Ogg,
    Flac,
}

impl JamendoAudioFormat {
    pub fn as_api_str(self) -> &'static str {
        match self {
            JamendoAudioFormat::Mp31 => "mp31",
            JamendoAudioFormat::Mp32 => "mp32",
            JamendoAudioFormat::Ogg => "ogg",
            JamendoAudioFormat::Flac => "flac",
        }
    }

    pub fn mime_type(self) -> &'static str {
        match self {
            JamendoAudioFormat::Mp31 | JamendoAudioFormat::Mp32 => "audio/mpeg",
            JamendoAudioFormat::Ogg => "audio/ogg",
            JamendoAudioFormat::Flac => "audio/flac",
        }
    }
}

/// Turn a Creative Commons deed URL into license flags. Unknown or missing
/// URLs degrade to the most restrictive reading.
pub fn parse_cc_license(url: Option<&str>, fallback_name: &str) -> LicenseInfo {
    let text = url.unwrap_or("");
    let marker = match text.find("creativecommons.org/licenses/") {
        Some(at) => at + "creativecommons.org/licenses/".len(),
        None => {
            return LicenseInfo {
                kind: LicenseKind::Cc,
                name: fallback_name.to_string(),
                url: url.map(str::to_string),
                allows_download: false,
                allows_remix: false,
                allows_commercial: Some(false),
            }
        }
    };
    let tail = &text[marker..];
    let mut parts = tail.split('/');
    let tag_segment = parts.next().unwrap_or("");
    let version = parts.next().unwrap_or("");
    let tags: Vec<&str> = tag_segment.split('-').filter(|tag| !tag.is_empty()).collect();
    let version_ok = !version.is_empty() && version.chars().all(|c| c.is_ascii_digit() || c == '.');
    if tags.is_empty() || !version_ok {
        return LicenseInfo {
            kind: LicenseKind::Cc,
            name: fallback_name.to_string(),
            url: url.map(str::to_string),
            allows_download: false,
            allows_remix: false,
            allows_commercial: Some(false),
        };
    }
    let name = format!(
        "CC {} {}",
        tags.iter().map(|tag| tag.to_ascii_uppercase()).collect::<Vec<_>>().join("-"),
        version
    );
    LicenseInfo {
        kind: LicenseKind::Cc,
        name,
        url: url.map(str::to_string),
        allows_download: true,
        // ND (no derivatives) forbids publishing an acapella/stem edit.
        allows_remix: !tags.iter().any(|tag| *tag == "nd"),
        allows_commercial: Some(!tags.iter().any(|tag| *tag == "nc")),
    }
}

fn duration_seconds(raw: &Value) -> Option<f64> {
    match raw.get("duration") {
        Some(Value::Number(number)) => number.as_f64(),
        Some(Value::String(text)) => text.parse::<f64>().ok(),
        _ => None,
    }
}

/// Exported for tests and for the import pipeline.
pub fn map_jamendo_track(raw: &Value) -> Result<TrackMetadata, SourceError> {
    let source_track_id = match raw.get("id") {
        Some(Value::Number(number)) => number.to_string(),
        Some(Value::String(text)) => text.clone(),
        _ => return Err(SourceError::new("jamendo", "track payload has no id")),
    };
    let artist = raw.get("artist_name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let title = raw.get("name").and_then(Value::as_str).unwrap_or("").trim().to_string();
    let title = if title.is_empty() { "Unknown title".to_string() } else { title };
    let license = parse_cc_license(
        raw.get("license_ccurl").and_then(Value::as_str),
        "Creative Commons (licence not stated)",
    );
    let source_url = raw
        .get("shareurl")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://www.jamendo.com/track/{source_track_id}"));
    let has_download_url = raw.get("audiodownload").and_then(Value::as_str).is_some_and(|url| !url.is_empty());
    Ok(TrackMetadata {
        id: make_track_id("jamendo", &source_track_id)?,
        source: "jamendo".to_string(),
        source_track_id,
        album: raw.get("album_name").and_then(Value::as_str).map(str::to_string),
        title: title.clone(),
        artist: artist.clone(),
        duration_sec: duration_seconds(raw),
        artwork_url: raw
            .get("album_image")
            .and_then(Value::as_str)
            .or_else(|| raw.get("image").and_then(Value::as_str))
            .map(str::to_string),
        isrc: None,
        license: LicenseInfo { allows_download: has_download_url || license.allows_download, ..license.clone() },
        is_preview: false,
        source_url: Some(source_url),
        attribution: Some(format!(
            "\"{title}\" by {} — Jamendo, {}",
            if artist.is_empty() { "unknown artist" } else { &artist },
            license.name
        )),
        explicit: None,
        bpm_hint: None,
        gain_hint_db: None,
    })
}

pub struct JamendoOptions {
    pub client_id: String,
    pub audio_format: JamendoAudioFormat,
    /// Filter out NC/ND licences so results are safe for a paid/streamed set.
    pub commercial_safe_only: bool,
    pub instrumental_only: bool,
}

impl Default for JamendoOptions {
    fn default() -> Self {
        Self {
            client_id: String::new(),
            audio_format: JamendoAudioFormat::Mp32,
            commercial_safe_only: false,
            instrumental_only: false,
        }
    }
}

pub struct JamendoSource {
    base_url: String,
    fetcher: Arc<dyn JsonFetcher>,
    options: JamendoOptions,
}

impl JamendoSource {
    pub fn new(fetcher: Arc<dyn JsonFetcher>, options: JamendoOptions) -> Result<Self, SourceError> {
        if options.client_id.trim().is_empty() {
            return Err(SourceError::new(
                "jamendo",
                "JamendoSource requires a client_id. Create one at https://devportal.jamendo.com/",
            ));
        }
        Ok(Self { base_url: JAMENDO_BASE_URL.to_string(), fetcher, options })
    }

    pub fn with_base_url(mut self, base_url: impl Into<String>) -> Self {
        self.base_url = base_url.into();
        self
    }

    fn request(&self, path: &str, params: &[(&str, Option<String>)]) -> Result<Value, SourceError> {
        let mut all: Vec<(&str, Option<String>)> = vec![
            ("client_id", Some(self.options.client_id.clone())),
            ("format", Some("json".to_string())),
            ("audioformat", Some(self.options.audio_format.as_api_str().to_string())),
            ("audiodlformat", Some(self.options.audio_format.as_api_str().to_string())),
            ("include", Some("musicinfo licenses".to_string())),
        ];
        if self.options.commercial_safe_only {
            all.push(("ccnc", Some("false".to_string())));
            all.push(("ccnd", Some("false".to_string())));
        }
        if self.options.instrumental_only {
            all.push(("vocalinstrumental", Some("instrumental".to_string())));
        }
        all.extend(params.iter().map(|(key, value)| (*key, value.clone())));
        let body = self.fetcher.get_json(&build_url(&self.base_url, path, &all))?;
        let status = body.get("headers").and_then(|headers| headers.get("status")).and_then(Value::as_str);
        if let Some(status) = status.filter(|status| *status != "success") {
            let message = body
                .get("headers")
                .and_then(|headers| headers.get("error_message"))
                .and_then(Value::as_str)
                .unwrap_or(status);
            return Err(SourceError::new("jamendo", format!("Jamendo error: {message}")));
        }
        Ok(body)
    }

    fn results(&self, path: &str, params: &[(&str, Option<String>)]) -> Result<Vec<Value>, SourceError> {
        let body = self.request(path, params)?;
        Ok(body.get("results").and_then(Value::as_array).cloned().unwrap_or_default())
    }
}

impl TrackSource for JamendoSource {
    fn id(&self) -> String {
        "jamendo".to_string()
    }

    fn display_name(&self) -> String {
        "Jamendo (Creative Commons)".to_string()
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            search: true,
            full_length: true,
            previews_only: false,
            offline_download: true,
            requires_credentials: true,
        }
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(SearchResult { tracks: vec![], total: None, next_offset: None });
        }
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(20).clamp(1, MAX_LIMIT);
        let results = self.results(
            "/tracks/",
            &[
                ("search", Some(text.to_string())),
                ("limit", Some(limit.to_string())),
                ("offset", Some(offset.to_string())),
                ("boost", Some("popularity_total".to_string())),
            ],
        )?;
        let full_count = results.len();
        let tracks = results
            .into_iter()
            .filter(|track| track.get("audio").and_then(Value::as_str).is_some_and(|audio| !audio.is_empty()))
            .filter_map(|track| map_jamendo_track(&track).ok())
            .collect();
        Ok(SearchResult {
            tracks,
            total: None,
            next_offset: if full_count == limit { Some(offset + limit) } else { None },
        })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let track = self.track(source_track_id)?;
        map_jamendo_track(&track)
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let track = self.track(source_track_id)?;
        let audio = track.get("audio").and_then(Value::as_str).filter(|audio| !audio.is_empty());
        match audio {
            Some(url) => Ok(StreamHandle {
                url: url.to_string(),
                mime_type: self.options.audio_format.mime_type().to_string(),
                expires_at: None,
                is_preview: false,
            }),
            None => Err(SourceError::new("jamendo", format!("Jamendo track {source_track_id} returned no stream URL"))),
        }
    }
}

impl JamendoSource {
    fn track(&self, source_track_id: &str) -> Result<Value, SourceError> {
        let results = self.results("/tracks/", &[("id", Some(source_track_id.to_string()))])?;
        results.into_iter().next().ok_or_else(|| SourceError::new("jamendo", format!("Jamendo track {source_track_id} not found")))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let source = JamendoSource::new(canned(serde_json::json!({})), JamendoOptions::default());
        assert!(source.is_err());
    }

    #[test]
    fn parses_cc_license_variants() {
        let by_sa = parse_cc_license(Some("https://creativecommons.org/licenses/by-sa/4.0/deed.en"), "fb");
        assert_eq!(by_sa.name, "CC BY-SA 4.0");
        assert!(by_sa.allows_remix);
        assert_eq!(by_sa.allows_commercial, Some(true));

        let nc_nd = parse_cc_license(Some("http://creativecommons.org/licenses/by-nc-nd/3.0"), "fb");
        assert_eq!(nc_nd.name, "CC BY-NC-ND 3.0");
        assert!(!nc_nd.allows_remix);
        assert_eq!(nc_nd.allows_commercial, Some(false));

        let unknown = parse_cc_license(None, "not stated");
        assert_eq!(unknown.name, "not stated");
        assert!(!unknown.allows_download);

        let malformed = parse_cc_license(Some("https://creativecommons.org/licenses/by"), "fb");
        assert_eq!(malformed.name, "fb");
    }

    #[test]
    fn maps_track_with_attribution() {
        let raw = serde_json::json!({
            "id": 991287,
            "name": "Sunrise",
            "artist_name": "Aero",
            "album_name": "Bloom",
            "duration": "194",
            "audio": "https://datamusic001.jamendo.com/991287.mp3",
            "audiodownload": "https://data.jamendo.com/991287.mp3",
            "license_ccurl": "https://creativecommons.org/licenses/by-nc/4.0/",
            "shareurl": "https://www.jamendo.com/track/991287/sunrise",
            "album_image": "https://img/991287.jpg"
        });
        let track = map_jamendo_track(&raw).unwrap();
        assert_eq!(track.id, "jamendo:991287");
        assert_eq!(track.duration_sec, Some(194.0));
        assert!(track.license.allows_download);
        // BY-NC permits derivatives (remix) but not commercially
        assert!(track.license.allows_remix);
        assert_eq!(track.license.allows_commercial, Some(false));
        assert_eq!(track.attribution.unwrap(), "\"Sunrise\" by Aero — Jamendo, CC BY-NC 4.0");
    }

    #[test]
    fn search_skips_audioless_and_paginates() {
        let source = JamendoSource::new(
            canned(serde_json::json!({
                "headers": { "status": "success" },
                "results": [
                    { "id": 1, "name": "One", "audio": "https://x/1.mp3" },
                    { "id": 2, "name": "Two" }
                ]
            })),
            JamendoOptions { client_id: "cid".into(), ..Default::default() },
        )
        .unwrap()
        .with_base_url("https://api.jamendo.com/v3.0");
        let result = source.search(&SearchQuery { text: "one".into(), limit: Some(2), offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 1);
        assert_eq!(result.next_offset, Some(2));
    }

    #[test]
    fn api_error_status_becomes_source_error() {
        let source = JamendoSource::new(
            canned(serde_json::json!({ "headers": { "status": "error", "error_message": "rate limit" } })),
            JamendoOptions { client_id: "cid".into(), ..Default::default() },
        )
        .unwrap();
        let error = source.get_metadata("7").unwrap_err();
        assert!(error.message.contains("rate limit"), "{error}");
    }
}
