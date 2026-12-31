//! Internet Archive source: archive.org's open search and metadata APIs.
//!
//! `advancedsearch.php` is a public Solr endpoint (no key, no quota card) that
//! returns item identifiers; `metadata/{id}` lists every file with its format
//! and length, and files download straight from `archive.org/download/…`.
//! Items are user-uploaded, so the licence is per-item: `licenseurl` is parsed
//! when present (CC / public domain), and anything unlicensed degrades to
//! `Unknown` with remix off — the UI shows that badge before a user publishes
//! an edit. See `docs/LEGAL.md`.

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};
use serde_json::Value;
use std::sync::Arc;

use crate::fetch::{build_url, JsonFetcher};
use crate::jamendo::parse_cc_license;

pub const ARCHIVE_SEARCH_URL: &str = "https://archive.org/advancedsearch.php";
pub const ARCHIVE_METADATA_URL: &str = "https://archive.org/metadata";
pub const ARCHIVE_DOWNLOAD_URL: &str = "https://archive.org/download";

/// File extensions the archive exposes as decodable audio.
pub const AUDIO_EXTENSIONS: [&str; 7] = ["mp3", "ogg", "oga", "flac", "wav", "m4a", "aac"];

/// Options for [`InternetArchiveSource`].
pub struct InternetArchiveOptions {
    /// Restrict hits to one collection, e.g. `"netlabel"` for CC releases.
    pub collection: Option<String>,
    /// How many *items* (albums/sets) one search expands at once. Each item
    /// costs one metadata request, so keep this small.
    pub items_per_search: usize,
    /// Hard cap on tracks returned per search page.
    pub max_tracks: usize,
}

impl Default for InternetArchiveOptions {
    fn default() -> Self {
        Self { collection: None, items_per_search: 4, max_tracks: 40 }
    }
}

pub struct InternetArchiveSource {
    fetcher: Arc<dyn JsonFetcher>,
    options: InternetArchiveOptions,
    search_url: String,
    metadata_url: String,
    download_url: String,
}

impl InternetArchiveSource {
    pub fn new(fetcher: Arc<dyn JsonFetcher>, options: InternetArchiveOptions) -> Self {
        Self {
            fetcher,
            options,
            search_url: ARCHIVE_SEARCH_URL.to_string(),
            metadata_url: ARCHIVE_METADATA_URL.to_string(),
            download_url: ARCHIVE_DOWNLOAD_URL.to_string(),
        }
    }

    /// Override endpoints for tests (mirrors `JamendoSource::with_base_url`).
    pub fn with_urls(mut self, search: &str, metadata: &str, download: &str) -> Self {
        self.search_url = search.to_string();
        self.metadata_url = metadata.to_string();
        self.download_url = download.to_string();
        self
    }

    fn item_metadata(&self, identifier: &str) -> Result<Value, SourceError> {
        // metadata/{id} has no query string; build_url handles the path join.
        self.fetcher.get_json(&format!("{}/{identifier}", self.metadata_url))
    }
}

/// True when a metadata `files[]` entry is playable audio.
pub fn is_audio_file(name: &str, format: &str) -> bool {
    let extension = name.rsplit('.').next().unwrap_or("").to_ascii_lowercase();
    if AUDIO_EXTENSIONS.iter().any(|ext| *ext == extension) {
        return true;
    }
    let format = format.to_ascii_lowercase();
    format.contains("mp3") || format.contains("flac") || format.contains("vorbis") || format.contains("ogg")
}

/// Archive `length` values are either seconds ("359.94") or "MM:SS".
pub fn parse_archive_length(raw: &Value) -> Option<f64> {
    let text = match raw {
        Value::String(text) => text.clone(),
        Value::Number(number) => number.to_string(),
        _ => return None,
    };
    if text.contains(':') {
        let mut total = 0.0f64;
        for part in text.split(':') {
            total = total * 60.0 + part.trim().parse::<f64>().ok()?;
        }
        Some(total)
    } else {
        text.trim().parse::<f64>().ok()
    }
}

/// `creator`/`artist` fields are sometimes a string, sometimes a list.
fn join_people(raw: Option<&Value>) -> Option<String> {
    match raw? {
        Value::String(text) if !text.trim().is_empty() => Some(text.trim().to_string()),
        Value::Array(items) => {
            let names: Vec<String> = items
                .iter()
                .filter_map(|item| item.as_str())
                .map(str::trim)
                .filter(|name| !name.is_empty())
                .map(str::to_string)
                .collect();
            if names.is_empty() {
                None
            } else {
                Some(names.join(", "))
            }
        }
        _ => None,
    }
}

/// Item-level licence → LicenseInfo. Unknown/unlicensed items still allow the
/// offline copy (that is the whole point of the archive) but never remix.
pub fn archive_license(metadata: &Value) -> LicenseInfo {
    let licenseurl = metadata.get("licenseurl").and_then(Value::as_str).filter(|url| !url.is_empty());
    if let Some(url) = licenseurl {
        if url.contains("publicdomain") {
            return LicenseInfo {
                kind: LicenseKind::PublicDomain,
                name: "Public Domain".to_string(),
                url: Some(url.to_string()),
                allows_download: true,
                allows_remix: true,
                allows_commercial: Some(true),
            };
        }
        if url.contains("creativecommons.org/licenses/") {
            let mut info = parse_cc_license(Some(url), "Creative Commons");
            info.allows_download = true;
            return info;
        }
    }
    LicenseInfo {
        kind: LicenseKind::Unknown,
        name: "Rights not stated (archive item)".to_string(),
        url: licenseurl.map(str::to_string),
        allows_download: true,
        allows_remix: false,
        allows_commercial: None,
    }
}

/// Map one `files[]` entry of item `identifier` to a track. `None` for
/// non-audio files. `source_track_id` is `"{identifier}/{name}"`.
pub fn map_archive_track(identifier: &str, item: &Value, file: &Value) -> Option<TrackMetadata> {
    let name = file.get("name").and_then(Value::as_str)?;
    let format = file.get("format").and_then(Value::as_str).unwrap_or("");
    if !is_audio_file(name, format) {
        return None;
    }
    let metadata = item.get("metadata").cloned().unwrap_or(Value::Null);
    let stem = name.rsplit_once('.').map(|(stem, _)| stem).unwrap_or(name);
    let decoded = percent_decode(stem);
    let file_title = file
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(decode_entities);
    let item_title = metadata
        .get("title")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|title| !title.is_empty())
        .map(decode_entities);
    let title = file_title
        .or(item_title.clone())
        .unwrap_or_else(|| decode_entities(&decoded));
    let artist = join_people(file.get("artist").or(metadata.get("artist")))
        .or_else(|| join_people(metadata.get("creator")))
        .map(|artist| decode_entities(&artist))
        .unwrap_or_default();
    let track_number = file
        .get("track")
        .and_then(Value::as_str)
        .and_then(|track| track.trim().parse::<u32>().ok());
    let album = item_title;
    Some(TrackMetadata {
        id: make_track_id("archive", &format!("{identifier}/{name}")).ok()?,
        source: "archive".to_string(),
        source_track_id: format!("{identifier}/{name}"),
        title: title.clone(),
        artist: artist.clone(),
        album,
        duration_sec: parse_archive_length(file.get("length").unwrap_or(&Value::Null)),
        artwork_url: Some(format!("{ARCHIVE_DOWNLOAD_URL}/{identifier}/__ia_thumb.jpg")),
        isrc: None,
        license: archive_license(&metadata),
        is_preview: false,
        source_url: Some(format!("https://archive.org/details/{identifier}")),
        attribution: Some(format!(
            "\"{title}\"{} — Internet Archive item {identifier}{}",
            if artist.is_empty() { String::new() } else { format!(" by {artist}") },
            track_number.map(|n| format!(" (track {n})")).unwrap_or_default()
        )),
        explicit: None,
        bpm_hint: None,
        gain_hint_db: None,
    })
}

/// Minimal percent-decoding for display names (metadata `name` fields are
/// already URL-encoded, so we keep them verbatim in URLs and decode here).
pub fn percent_decode(value: &str) -> String {
    let bytes = value.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let Ok(byte) = u8::from_str_radix(&value[i + 1..i + 3], 16) {
                out.push(byte);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Archive titles/creators are XML-scraped, so `&amp;` and friends leak in.
pub fn decode_entities(value: &str) -> String {
    value
        .replace("&amp;", "&")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&nbsp;", " ")
}

/// Quote the free text so it is one Solr phrase, stripping embedded quotes.
fn solr_phrase(text: &str) -> String {
    format!("\"{}\"", text.replace(['"', '\''], ""))
}

impl TrackSource for InternetArchiveSource {
    fn id(&self) -> String {
        "archive".to_string()
    }

    fn display_name(&self) -> String {
        "Internet Archive".to_string()
    }

    fn capabilities(&self) -> SourceCapabilities {
        SourceCapabilities {
            search: true,
            full_length: true,
            previews_only: false,
            offline_download: true,
            requires_credentials: false,
        }
    }

    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        let text = query.text.trim();
        if text.is_empty() {
            return Ok(SearchResult { tracks: vec![], total: None, next_offset: None });
        }
        let offset = query.offset.unwrap_or(0).max(0);
        let rows = self.options.items_per_search.max(1);
        let mut params: Vec<(&str, Option<String>)> = vec![
            ("q", Some(format!("{text} AND mediatype:audio", text = solr_phrase(text)))),
            ("fl[]", Some("identifier".to_string())),
            ("rows", Some(rows.to_string())),
            ("page", Some((offset / rows + 1).to_string())),
            ("output", Some("json".to_string())),
        ];
        if let Some(collection) = &self.options.collection {
            // Solr filter query: restricts hits without touching the user phrase.
            params.push(("fq", Some(format!("collection:{collection}"))));
        }
        let body = self.fetcher.get_json(&build_url(&self.search_url, "", &params))?;
        let docs = body
            .get("response")
            .and_then(|response| response.get("docs"))
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut tracks: Vec<TrackMetadata> = Vec::new();
        for doc in &docs {
            let Some(identifier) = doc.get("identifier").and_then(Value::as_str) else { continue };
            // One item failing (deleted, huge) must not sink the search.
            let Ok(item) = self.item_metadata(identifier) else { continue };
            let Some(files) = item.get("files").and_then(Value::as_array) else { continue };
            for file in files {
                if let Some(track) = map_archive_track(identifier, &item, file) {
                    tracks.push(track);
                    if tracks.len() >= self.options.max_tracks {
                        break;
                    }
                }
            }
            if tracks.len() >= self.options.max_tracks {
                break;
            }
        }
        Ok(SearchResult {
            tracks,
            total: body.get("response").and_then(|r| r.get("numFound")).and_then(Value::as_u64).map(|n| n as usize),
            next_offset: if docs.len() == rows { Some(offset + rows) } else { None },
        })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        let (identifier, name) = split_track_id(source_track_id)?;
        let item = self.item_metadata(&identifier)?;
        let files = item.get("files").and_then(Value::as_array).cloned().unwrap_or_default();
        files
            .iter()
            .find_map(|file| {
                let file_name = file.get("name").and_then(Value::as_str)?;
                (file_name == name).then(|| map_archive_track(&identifier, &item, file)).flatten()
            })
            .ok_or_else(|| SourceError::new("archive", format!("file {name} not found in item {identifier}")))
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let (identifier, name) = split_track_id(source_track_id)?;
        let extension = name.rsplit('.').next().unwrap_or("mp3").to_ascii_lowercase();
        let mime = match extension.as_str() {
            "mp3" => "audio/mpeg",
            "flac" => "audio/flac",
            "wav" => "audio/wav",
            "m4a" | "aac" => "audio/mp4",
            _ => "audio/ogg",
        };
        Ok(StreamHandle {
            // metadata `name` values arrive percent-encoded; keep them verbatim.
            url: format!("{}/{identifier}/{name}", self.download_url),
            mime_type: mime.to_string(),
            expires_at: None,
            is_preview: false,
        })
    }
}

fn split_track_id(source_track_id: &str) -> Result<(String, String), SourceError> {
    let (identifier, name) = source_track_id
        .split_once('/')
        .filter(|(identifier, name)| !identifier.is_empty() && !name.is_empty())
        .ok_or_else(|| SourceError::new("archive", format!("bad archive track id: \"{source_track_id}\"")))?;
    Ok((identifier.to_string(), name.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// Routes canned payloads by URL substring so search + metadata calls each
    /// get their own fixture.
    fn routing(payloads: Vec<(&str, Value)>) -> Arc<dyn JsonFetcher> {
        struct Routed(Vec<(String, Value)>);
        impl JsonFetcher for Routed {
            fn get_json(&self, url: &str) -> Result<Value, SourceError> {
                self.0
                    .iter()
                    .find(|(needle, _)| url.contains(needle))
                    .map(|(_, value)| value.clone())
                    .ok_or_else(|| SourceError::new("archive", format!("unrouted url: {url}")))
            }
        }
        Arc::new(Routed(payloads.into_iter().map(|(n, v)| (n.to_string(), v)).collect()))
    }

    fn item_payload() -> Value {
        json!({
            "metadata": {
                "title": "Netlabel Comp",
                "creator": ["Aero", "Nova"],
                "licenseurl": "https://creativecommons.org/licenses/by-nc/4.0/"
            },
            "files": [
                { "name": "cover.jpg", "format": "JPEG" },
                { "name": "01%20Sunrise.mp3", "format": "V0 MP3", "length": "194.5", "track": "1",
                  "title": "Sunrise", "artist": "Aero" },
                { "name": "02.set.flac", "format": "FLAC", "length": "12:34", "title": "Set" }
            ]
        })
    }

    #[test]
    fn maps_files_and_skips_non_audio() {
        let item = item_payload();
        let tracks: Vec<_> = item["files"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|file| map_archive_track("comp1", &item, file))
            .collect();
        assert_eq!(tracks.len(), 2);
        let mp3 = &tracks[0];
        assert_eq!(mp3.id, "archive:comp1/01%20Sunrise.mp3");
        assert_eq!(mp3.duration_sec, Some(194.5));
        assert_eq!(mp3.artist, "Aero");
        assert_eq!(mp3.album.as_deref(), Some("Netlabel Comp"));
        assert_eq!(mp3.license.kind, LicenseKind::Cc);
        assert!(mp3.license.allows_remix); // BY-NC still permits derivatives
        assert_eq!(mp3.license.allows_commercial, Some(false));
        // MM:SS parses to seconds
        assert_eq!(tracks[1].duration_sec, Some(754.0)); // 12:34
        // creator array falls back when the file has no artist
        assert_eq!(tracks[1].artist, "Aero, Nova");
    }

    #[test]
    fn unlicensed_items_stay_conservative() {
        let item = json!({ "metadata": { "title": "Radio Rip" }, "files": [ { "name": "a.mp3" } ] });
        let track = map_archive_track("rip", &item, &item["files"][0]).unwrap();
        assert_eq!(track.license.kind, LicenseKind::Unknown);
        assert!(track.license.allows_download);
        assert!(!track.license.allows_remix);
        assert_eq!(track.title, "Radio Rip");
    }

    #[test]
    fn public_domain_allows_everything() {
        let item = json!({
            "metadata": { "title": "1940 Show", "licenseurl": "https://creativecommons.org/publicdomain/mark/1.0/" },
            "files": [ { "name": "s.mp3", "length": "60" } ]
        });
        let track = map_archive_track("pd", &item, &item["files"][0]).unwrap();
        assert_eq!(track.license.kind, LicenseKind::PublicDomain);
        assert!(track.license.allows_remix);
        assert_eq!(track.license.allows_commercial, Some(true));
    }

    #[test]
    fn search_expands_items_and_paginates() {
        let source = InternetArchiveSource::new(
            routing(vec![
                (
                    "advancedsearch",
                    json!({ "response": { "numFound": 9, "docs": [{ "identifier": "comp1" }, { "identifier": "comp2" }] } }),
                ),
                ("/metadata/", item_payload()),
            ]),
            InternetArchiveOptions { items_per_search: 2, ..Default::default() },
        );
        let result = source.search(&SearchQuery { text: "deep house".into(), limit: None, offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 4); // two audio files from each item
        assert_eq!(result.total, Some(9));
        assert_eq!(result.next_offset, Some(2));
    }

    #[test]
    fn dead_item_does_not_fail_search() {
        let source = InternetArchiveSource::new(
            routing(vec![
                ("advancedsearch", json!({ "response": { "docs": [{ "identifier": "gone" }, { "identifier": "comp1" }] } })),
                ("/metadata/gone", json!({ "error": "not found" })),
                ("/metadata/comp1", item_payload()),
            ]),
            InternetArchiveOptions::default(),
        );
        let result = source.search(&SearchQuery { text: "x".into(), limit: None, offset: None }).unwrap();
        assert_eq!(result.tracks.len(), 2);
    }

    #[test]
    fn stream_url_keeps_encoded_name() {
        let source = InternetArchiveSource::new(routing(vec![]), InternetArchiveOptions::default());
        let handle = source.get_stream_url("comp1/01%20Sunrise.mp3").unwrap();
        assert_eq!(handle.url, "https://archive.org/download/comp1/01%20Sunrise.mp3");
        assert_eq!(handle.mime_type, "audio/mpeg");
        assert!(!handle.is_preview);
        assert!(source.get_stream_url("nopath").is_err());
    }

    #[test]
    fn get_metadata_finds_the_file() {
        let source = InternetArchiveSource::new(routing(vec![("/metadata/comp1", item_payload())]), InternetArchiveOptions::default());
        let track = source.get_metadata("comp1/02.set.flac").unwrap();
        assert_eq!(track.title, "Set");
        assert_eq!(track.license.kind, LicenseKind::Cc);
        assert!(source.get_metadata("comp1/nope.mp3").is_err());
    }

    #[test]
    #[ignore = "hits archive.org live"]
    fn live_search_resolves_playable_tracks() {
        let source = InternetArchiveSource::new(
            Arc::new(crate::fetch::ReqwestFetcher::new("archive")),
            InternetArchiveOptions { items_per_search: 2, ..Default::default() },
        );
        let result = source
            .search(&SearchQuery { text: "deep house".into(), limit: Some(5), offset: None })
            .expect("live search");
        assert!(!result.tracks.is_empty(), "archive returned no audio");
        let first = &result.tracks[0];
        let handle = source.get_stream_url(&first.source_track_id).unwrap();
        assert!(handle.url.starts_with("https://archive.org/download/"), "{}", handle.url);
        println!(
            "live: {} by {} [{:.0}s] -> {}",
            first.title,
            first.artist,
            first.duration_sec.unwrap_or_default(),
            handle.url
        );
    }

    #[test]
    fn parses_lengths_and_filters_audio() {
        assert_eq!(parse_archive_length(&json!("359.94")), Some(359.94));
        assert_eq!(parse_archive_length(&json!("3:02")), Some(182.0));
        assert_eq!(parse_archive_length(&json!("1")), Some(1.0));
        assert_eq!(parse_archive_length(&json!("")), None);
        assert!(is_audio_file("a.MP3", ""));
        assert!(is_audio_file("noext", "V0 MP3"));
        assert!(!is_audio_file("art.png", "PNG"));
        assert_eq!(percent_decode("DJ%20Vogan%20-%20Bass.mp3"), "DJ Vogan - Bass.mp3");
        assert_eq!(decode_entities("A &amp; B &#39;live&#39;"), "A & B 'live'");
    }
}
