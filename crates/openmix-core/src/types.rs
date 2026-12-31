use serde::{Deserialize, Serialize};

pub type SourceId = String;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum LicenseKind {
    Cc,
    PublicDomain,
    Preview,
    UserOwned,
    Unknown,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LicenseInfo {
    pub kind: LicenseKind,
    pub name: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The license permits keeping an offline copy for playback/analysis.
    pub allows_download: bool,
    /// The license permits publishing derivative works (remixes, acapellas).
    pub allows_remix: bool,
    /// The license permits commercial use. `None` means unknown.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub allows_commercial: Option<bool>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct TrackMetadata {
    /// Globally unique id, formatted as `"{source}:{sourceTrackId}"`.
    pub id: String,
    pub source: SourceId,
    /// Provider-local id. For the local source this is the absolute file path.
    pub source_track_id: String,
    pub title: String,
    /// Empty string means the provider did not name an artist.
    pub artist: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// Full track duration. Preview-only sources still report the full length.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duration_sec: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub artwork_url: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub isrc: Option<String>,
    pub license: LicenseInfo,
    /// True when the provider only exposes a short preview clip (e.g. Deezer 30s).
    pub is_preview: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub source_url: Option<String>,
    /// Attribution line the provider terms require us to display.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub attribution: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub explicit: Option<bool>,
    /// Tempo published by the provider. Only a prior for the analyzer.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bpm_hint: Option<f64>,
    /// Loudness adjustment published by the provider, in dB.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gain_hint_db: Option<f64>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SearchQuery {
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub limit: Option<usize>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SearchResult {
    pub tracks: Vec<TrackMetadata>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub total: Option<usize>,
    /// Offset to pass to the next search call when more matches exist.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub next_offset: Option<usize>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StreamHandle {
    /// Direct URL consumable by the audio engine or downloader.
    pub url: String,
    pub mime_type: String,
    /// ISO-8601 timestamp after which `url` stops working (signed URLs).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub expires_at: Option<String>,
    pub is_preview: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct SourceCapabilities {
    pub search: bool,
    pub full_length: bool,
    pub previews_only: bool,
    /// Provider terms and license allow keeping a local copy for playback.
    pub offline_download: bool,
    pub requires_credentials: bool,
}

/// Failure from one provider: message plus which source produced it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourceError {
    pub source: SourceId,
    pub message: String,
}

impl SourceError {
    pub fn new(source: impl Into<SourceId>, message: impl Into<String>) -> Self {
        Self { source: source.into(), message: message.into() }
    }
}

impl std::fmt::Display for SourceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}: {}", self.source, self.message)
    }
}

impl std::error::Error for SourceError {}

/// The single abstraction every music provider implements.
///
/// `get_metadata`/`get_stream_url` receive the provider-local id, never the
/// global `TrackMetadata::id`. The registry resolves global ids.
/// Blocking by design: the desktop app runs searches on worker threads.
pub trait TrackSource: Send + Sync {
    fn id(&self) -> SourceId;
    fn display_name(&self) -> String;
    fn capabilities(&self) -> SourceCapabilities;
    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError>;
    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError>;
    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StemName {
    Vocals,
    Drums,
    Bass,
    Other,
}

pub const STEM_NAMES: [StemName; 4] =
    [StemName::Vocals, StemName::Drums, StemName::Bass, StemName::Other];

impl StemName {
    pub fn as_str(self) -> &'static str {
        match self {
            StemName::Vocals => "vocals",
            StemName::Drums => "drums",
            StemName::Bass => "bass",
            StemName::Other => "other",
        }
    }

    pub fn parse(value: &str) -> Option<StemName> {
        STEM_NAMES.into_iter().find(|stem| stem.as_str() == value)
    }
}

impl std::fmt::Display for StemName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BeatQuantize {
    Beat,
    Bar,
}

/// Build the globally unique track id. `source` must not contain a colon.
pub fn make_track_id(source: &str, source_track_id: &str) -> Result<String, SourceError> {
    if source.is_empty() || source.contains(':') {
        return Err(SourceError::new("core", format!("Invalid source id: \"{source}\"")));
    }
    if source_track_id.is_empty() {
        return Err(SourceError::new("core", "sourceTrackId must not be empty"));
    }
    Ok(format!("{source}:{source_track_id}"))
}

/// Split a global track id at the first colon (source ids never contain colons).
/// Windows drive letters in local paths survive because only the first colon splits.
pub fn parse_track_id(track_id: &str) -> Result<(SourceId, String), SourceError> {
    let sep = track_id.find(':').filter(|pos| *pos > 0 && *pos + 1 < track_id.len());
    match sep {
        Some(at) => Ok((track_id[..at].to_string(), track_id[at + 1..].to_string())),
        None => Err(SourceError::new("core", format!("Invalid track id: \"{track_id}\""))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn make_and_round_trip() {
        let id = make_track_id("deezer", "12345").unwrap();
        assert_eq!(id, "deezer:12345");
        assert_eq!(parse_track_id(&id).unwrap(), ("deezer".to_string(), "12345".to_string()));
    }

    #[test]
    fn local_windows_path_keeps_drive_colon() {
        let id = make_track_id("local", "C:\\Music\\track.mp3").unwrap();
        let (source, local) = parse_track_id(&id).unwrap();
        assert_eq!(source, "local");
        assert_eq!(local, "C:\\Music\\track.mp3");
    }

    #[test]
    fn rejects_bad_inputs() {
        assert!(make_track_id("bad:source", "x").is_err());
        assert!(make_track_id("", "x").is_err());
        assert!(make_track_id("local", "").is_err());
        assert!(parse_track_id("nocolon").is_err());
        assert!(parse_track_id(":missing-source").is_err());
        assert!(parse_track_id("local:").is_err());
    }

    #[test]
    fn stems_round_trip() {
        for stem in STEM_NAMES {
            assert_eq!(StemName::parse(stem.as_str()), Some(stem));
        }
        assert_eq!(StemName::parse("guitar"), None);
    }
}
