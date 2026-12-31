//! Source registry: multi-provider search aggregation and id resolution.
//!
//! Rules that matter for the rest of the app:
//!  - One provider failing (rate limit, dead instance, slow) never fails the
//!    search: its error is reported alongside the results that came back.
//!  - Sources are consulted in priority order and results keep that order, so
//!    the legal/clean sources win ties. Duplicates collapse by ISRC.
//!  - Global track ids are `"{source}:{source_track_id}"`.

use std::sync::mpsc;
use std::thread;
use std::time::Duration;

use openmix_core::types::{
    parse_track_id, SearchQuery, SourceId, StreamHandle, TrackMetadata, TrackSource,
};

pub const PRIORITY_LOCAL: i32 = 0;
pub const PRIORITY_JAMENDO: i32 = 10;
/// Open metadata API, full-length audio, no key needed.
pub const PRIORITY_ARCHIVE: i32 = 15;
pub const PRIORITY_DEEZER: i32 = 20;
/// Official API but needs a legacy client_id (new signups closed).
pub const PRIORITY_SOUNDCLOUD: i32 = 30;
/// Grey-zone bridges sort last: they are opt-in and unlicensed.
pub const PRIORITY_GREY_ZONE: i32 = 100;

pub struct RegisteredSource {
    pub source: std::sync::Arc<dyn TrackSource>,
    pub priority: i32,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceSearchFailure {
    pub source: SourceId,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq)]
pub struct AggregatedSearchResult {
    pub tracks: Vec<TrackMetadata>,
    pub failures: Vec<SourceSearchFailure>,
}

#[derive(Debug, Clone, Default)]
pub struct SearchAllOptions {
    /// Restrict to these source ids (registry priority order is preserved).
    pub sources: Option<Vec<SourceId>>,
    /// A source that exceeds this is reported as a failure; its thread is left
    /// to finish (reqwest's own timeout bounds it).
    pub per_source_timeout: Option<Duration>,
}

#[derive(Default)]
pub struct SourceRegistry {
    entries: Vec<RegisteredSource>,
}

impl SourceRegistry {
    /// Register a provider. Lower priority is consulted first.
    pub fn register(&mut self, source: std::sync::Arc<dyn TrackSource>, priority: i32) -> Result<(), String> {
        let id = source.id();
        if self.entries.iter().any(|entry| entry.source.id() == id) {
            return Err(format!("Source already registered: {id}"));
        }
        self.entries.push(RegisteredSource { source, priority });
        Ok(())
    }

    pub fn unregister(&mut self, source_id: &str) -> bool {
        let before = self.entries.len();
        self.entries.retain(|entry| entry.source.id() != source_id);
        self.entries.len() != before
    }

    /// Registered sources, lowest priority number first (ties by id).
    pub fn list(&self) -> Vec<&RegisteredSource> {
        let mut sorted: Vec<&RegisteredSource> = self.entries.iter().collect();
        sorted.sort_by(|a, b| a.priority.cmp(&b.priority).then_with(|| a.source.id().cmp(&b.source.id())));
        sorted
    }

    pub fn get(&self, source_id: &str) -> Option<std::sync::Arc<dyn TrackSource>> {
        self.entries.iter().find(|entry| entry.source.id() == source_id).map(|entry| entry.source.clone())
    }

    /// Sources that can search and, optionally, serve full-length audio.
    pub fn searchable_sources(&self, full_length_only: bool) -> Vec<std::sync::Arc<dyn TrackSource>> {
        self.list()
            .into_iter()
            .filter(|entry| {
                entry.source.capabilities().search
                    && (!full_length_only || !entry.source.capabilities().previews_only)
            })
            .map(|entry| entry.source.clone())
            .collect()
    }

    /// Search every capable provider in parallel and merge the outcome.
    pub fn search_all(&self, query: &SearchQuery, options: &SearchAllOptions) -> AggregatedSearchResult {
        let targets: Vec<_> = self
            .list()
            .into_iter()
            .filter(|entry| entry.source.capabilities().search)
            .filter(|entry| options.sources.as_ref().is_none_or(|wanted| wanted.contains(&entry.source.id())))
            .map(|entry| entry.source.clone())
            .collect();

        // search_one never fails the whole call: provider errors become reports.
        let mut receivers = Vec::new();
        for source in targets.iter() {
            let source = source.clone();
            let query = SearchQuery {
                text: query.text.clone(),
                limit: None, // every source answers its full page; the limit applies after merge
                offset: query.offset,
            };
            let (tx, rx) = mpsc::channel();
            thread::spawn(move || {
                let result = source.search(&query);
                let _ = tx.send(result);
            });
            receivers.push(rx);
        }

        let mut tracks = Vec::new();
        let mut failures = Vec::new();
        let mut seen_isrc: Vec<String> = Vec::new();
        let timeout = options.per_source_timeout.unwrap_or(Duration::from_secs(30));

        for (index, rx) in receivers.iter().enumerate() {
            let source_id = targets[index].id();
            let outcome = match rx.recv_timeout(timeout) {
                Ok(result) => result,
                Err(_) => {
                    failures.push(SourceSearchFailure {
                        source: source_id,
                        message: format!("timed out after {}ms", timeout.as_millis()),
                    });
                    continue;
                }
            };
            match outcome {
                Ok(result) => {
                    for track in result.tracks {
                        if let Some(isrc) = track.isrc.clone() {
                            if seen_isrc.iter().any(|seen| seen.eq_ignore_ascii_case(&isrc)) {
                                continue;
                            }
                            seen_isrc.push(isrc);
                        }
                        tracks.push(track);
                    }
                }
                Err(error) => failures.push(SourceSearchFailure { source: source_id, message: error.message }),
            }
        }

        if let Some(limit) = query.limit {
            tracks.truncate(limit.max(0) as usize);
        }
        AggregatedSearchResult { tracks, failures }
    }

    /// Split a global id and return the owning source.
    pub fn resolve(&self, track_id: &str) -> Result<(std::sync::Arc<dyn TrackSource>, String), String> {
        let (source, source_track_id) = parse_track_id(track_id).map_err(|error| error.message)?;
        let registered = self
            .get(&source)
            .ok_or_else(|| format!("No registered source for track id: {track_id}"))?;
        Ok((registered, source_track_id))
    }

    pub fn get_metadata(&self, track_id: &str) -> Result<TrackMetadata, openmix_core::types::SourceError> {
        let (source, source_track_id) = self.resolve(track_id).map_err(|message| {
            openmix_core::types::SourceError::new("registry", message)
        })?;
        source.get_metadata(&source_track_id)
    }

    pub fn get_stream_url(&self, track_id: &str) -> Result<StreamHandle, openmix_core::types::SourceError> {
        let (source, source_track_id) = self.resolve(track_id).map_err(|message| {
            openmix_core::types::SourceError::new("registry", message)
        })?;
        source.get_stream_url(&source_track_id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmix_core::types::{SearchResult, SourceCapabilities, SourceError};

    struct Stub {
        id: String,
        tracks: Vec<TrackMetadata>,
        fail: bool,
        delay: Option<Duration>,
        previews_only: bool,
    }

    impl Stub {
        fn new(id: &str, titles: &[&str]) -> Self {
            Self {
                id: id.to_string(),
                tracks: titles
                    .iter()
                    .map(|title| TrackMetadata {
                        id: format!("{id}:{title}"),
                        source: id.to_string(),
                        source_track_id: title.to_string(),
                        title: title.to_string(),
                        artist: String::new(),
                        album: None,
                        duration_sec: None,
                        artwork_url: None,
                        isrc: None,
                        license: openmix_core::types::LicenseInfo {
                            kind: openmix_core::types::LicenseKind::Cc,
                            name: "stub".into(),
                            url: None,
                            allows_download: true,
                            allows_remix: true,
                            allows_commercial: None,
                        },
                        is_preview: false,
                        source_url: None,
                        attribution: None,
                        explicit: None,
                        bpm_hint: None,
                        gain_hint_db: None,
                    })
                    .collect(),
                fail: false,
                delay: None,
                previews_only: false,
            }
        }
        fn with_isrc(mut self, title: &str, isrc: &str) -> Self {
            for track in self.tracks.iter_mut().filter(|track| track.title == title) {
                track.isrc = Some(isrc.to_string());
            }
            self
        }
    }

    impl TrackSource for Stub {
        fn id(&self) -> String {
            self.id.clone()
        }
        fn display_name(&self) -> String {
            self.id.clone()
        }
        fn capabilities(&self) -> SourceCapabilities {
            SourceCapabilities {
                search: true,
                full_length: !self.previews_only,
                previews_only: self.previews_only,
                offline_download: false,
                requires_credentials: false,
            }
        }
        fn search(&self, _query: &SearchQuery) -> Result<SearchResult, SourceError> {
            if let Some(delay) = self.delay {
                thread::sleep(delay);
            }
            if self.fail {
                return Err(SourceError::new(&self.id, "boom"));
            }
            Ok(SearchResult { tracks: self.tracks.clone(), total: None, next_offset: None })
        }
        fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
            self.tracks
                .iter()
                .find(|track| track.source_track_id == source_track_id)
                .cloned()
                .ok_or_else(|| SourceError::new(&self.id, "missing"))
        }
        fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
            Ok(StreamHandle {
                url: format!("https://x/{source_track_id}"),
                mime_type: "audio/mpeg".into(),
                expires_at: None,
                is_preview: false,
            })
        }
    }

    #[test]
    fn rejects_duplicate_ids() {
        let mut registry = SourceRegistry::default();
        registry.register(std::sync::Arc::new(Stub::new("a", &[])), 0).unwrap();
        assert!(registry.register(std::sync::Arc::new(Stub::new("a", &[])), 10).is_err());
        assert_eq!(registry.list().len(), 1);
        assert!(registry.unregister("a"));
        assert!(!registry.unregister("a"));
    }

    #[test]
    fn orders_by_priority_and_dedupes_by_isrc() {
        let mut registry = SourceRegistry::default();
        registry
            .register(
                std::sync::Arc::new(Stub::new("deezer", &["shared"]).with_isrc("shared", "USX1")),
                PRIORITY_DEEZER,
            )
            .unwrap();
        registry
            .register(std::sync::Arc::new(Stub::new("local", &["mine"])), PRIORITY_LOCAL)
            .unwrap();
        registry
            .register(
                std::sync::Arc::new(Stub::new("jamendo", &["shared", "cc"]).with_isrc("shared", "USX1")),
                PRIORITY_JAMENDO,
            )
            .unwrap();
        let merged = registry.search_all(&SearchQuery { text: "q".into(), limit: None, offset: None }, &SearchAllOptions::default());
        let titles: Vec<&str> = merged.tracks.iter().map(|track| track.title.as_str()).collect();
        // local first, jamendo wins the shared ISRC (lower priority number), deezer copy dropped
        assert_eq!(titles, vec!["mine", "shared", "cc"]);
        assert!(merged.failures.is_empty());
    }

    #[test]
    fn failures_are_reported_not_raised() {
        let mut failing = Stub::new("broken", &[]);
        failing.fail = true;
        let mut registry = SourceRegistry::default();
        registry.register(std::sync::Arc::new(failing), 0).unwrap();
        registry.register(std::sync::Arc::new(Stub::new("ok", &["good"])), 10).unwrap();
        let merged = registry.search_all(&SearchQuery { text: "q".into(), limit: None, offset: None }, &SearchAllOptions::default());
        assert_eq!(merged.tracks.len(), 1);
        assert_eq!(merged.failures.len(), 1);
        assert_eq!(merged.failures[0].source, "broken");
        assert_eq!(merged.failures[0].message, "boom");
    }

    #[test]
    fn slow_source_times_out_as_failure() {
        let mut slow = Stub::new("slow", &["late"]);
        slow.delay = Some(Duration::from_millis(300));
        let mut registry = SourceRegistry::default();
        registry.register(std::sync::Arc::new(slow), 0).unwrap();
        let merged = registry.search_all(
            &SearchQuery { text: "q".into(), limit: None, offset: None },
            &SearchAllOptions { per_source_timeout: Some(Duration::from_millis(50)), ..Default::default() },
        );
        assert!(merged.tracks.is_empty());
        assert!(merged.failures[0].message.contains("timed out"));
    }

    #[test]
    fn respects_source_filter_and_limit() {
        let mut registry = SourceRegistry::default();
        registry.register(std::sync::Arc::new(Stub::new("a", &["1", "2"])), 0).unwrap();
        registry.register(std::sync::Arc::new(Stub::new("b", &["3"])), 10).unwrap();
        let only_a = registry
            .search_all(
                &SearchQuery { text: "q".into(), limit: None, offset: None },
                &SearchAllOptions { sources: Some(vec!["a".to_string()]), ..Default::default() },
            )
            .tracks;
        assert_eq!(only_a.len(), 2);
        let limited = registry.search_all(&SearchQuery { text: "q".into(), limit: Some(1), offset: None }, &SearchAllOptions::default());
        assert_eq!(limited.tracks.len(), 1);
    }

    #[test]
    fn searchable_filter_and_resolution() {
        let mut stub = Stub::new("preview", &["p"]);
        stub.previews_only = true;
        let mut registry = SourceRegistry::default();
        registry.register(std::sync::Arc::new(stub), PRIORITY_DEEZER).unwrap();
        registry.register(std::sync::Arc::new(Stub::new("full", &["f"])), PRIORITY_LOCAL).unwrap();
        assert_eq!(registry.searchable_sources(false).len(), 2);
        assert_eq!(registry.searchable_sources(true).len(), 1);
        let (source, local_id) = registry.resolve("full:f").unwrap();
        assert_eq!(source.id(), "full");
        assert_eq!(local_id, "f");
        assert!(registry.resolve("ghost:x").is_err());
        assert!(registry.resolve("nocolon").is_err());
        assert_eq!(registry.get_stream_url("full:f").unwrap().url, "https://x/f");
        assert_eq!(registry.get_metadata("full:f").unwrap().title, "f");
        assert!(registry.get_metadata("full:zzz").is_err());
    }
}
