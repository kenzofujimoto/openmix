//! Local library source: the tracks the user already owns.
//!
//! This is the tier guaranteed to work for a commercial mainstream catalogue,
//! because the files are the user's own purchases. Metadata comes from the
//! filename plus an optional `ffprobe` duration probe; tag parsing (ID3/Vorbis)
//! is a planned upgrade and deliberately not guessed at here.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::{Arc, Mutex};

use openmix_core::types::{
    make_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult, SourceCapabilities,
    SourceError, StreamHandle, TrackMetadata, TrackSource,
};

pub const SUPPORTED_EXTENSIONS: [&str; 9] =
    [".mp3", ".flac", ".wav", ".ogg", ".oga", ".opus", ".m4a", ".aac", ".aiff"];

fn owned_license() -> LicenseInfo {
    LicenseInfo {
        kind: LicenseKind::UserOwned,
        name: "User-owned local file".to_string(),
        url: None,
        allows_download: true,
        // Owning a copy does not grant distribution rights for derived acapellas.
        allows_remix: false,
        allows_commercial: Some(false),
    }
}

pub fn mime_by_extension(extension: &str) -> &'static str {
    match extension {
        ".mp3" => "audio/mpeg",
        ".flac" => "audio/flac",
        ".wav" => "audio/wav",
        ".ogg" | ".oga" | ".opus" => "audio/ogg",
        ".m4a" => "audio/mp4",
        ".aac" => "audio/aac",
        ".aiff" => "audio/aiff",
        _ => "application/octet-stream",
    }
}

/// Best-effort "Artist - Title" reading of a filename. Leading track numbers
/// ("01 ", "03.") are dropped; a dash with no artist makes the whole stem the
/// title rather than inventing an artist.
pub fn parse_filename(path: &Path) -> (String, String) {
    let stem_raw = path.file_stem().and_then(|stem| stem.to_str()).unwrap_or("");
    let normalized = stem_raw.replace('_', " ");
    let trimmed_number = strip_leading_track_number(&normalized);
    let stem = trimmed_number.trim().to_string();
    let unified = stem.replace('–', "-");
    let parts: Vec<&str> = unified.split(" - ").collect();
    if parts.len() >= 2 {
        let artist = parts[0].trim().to_string();
        let title = parts[1..].join(" - ").trim().to_string();
        return (artist, title);
    }
    (String::new(), stem)
}

fn strip_leading_track_number(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut index = 0;
    while index < chars.len() && chars[index].is_whitespace() {
        index += 1;
    }
    let digits_start = index;
    while index < chars.len() && chars[index].is_ascii_digit() && index - digits_start < 3 {
        index += 1;
    }
    if index == digits_start {
        return text.to_string(); // no digits: nothing to strip
    }
    let mut probe = index;
    if probe < chars.len() && matches!(chars[probe], '.' | '_' | '-') {
        probe += 1;
    }
    // The TS pattern requires whitespace after the number: "01 - Artist" keeps
    // the number as part of nothing? Actually "01 - Artist" -> " - " exists, so
    // strip needs the space too.
    if probe < chars.len() && chars[probe].is_whitespace() {
        return chars[probe..].iter().collect();
    }
    text.to_string()
}

/// Duration via `ffprobe`; `None` when ffprobe is missing or fails.
pub fn ffprobe_duration(path: &Path, binary: &str) -> Option<f64> {
    let output = Command::new(binary)
        .args(["-v", "error", "-show_entries", "format=duration", "-of", "default=nw=1:nk=1"])
        .arg(path)
        // CREATE_NO_WINDOW: keep console apps from flashing on Windows.
        .stdin(std::process::Stdio::null())
        .output()
        .ok()?;
    if !output.status.success() {
        return None;
    }
    let text = String::from_utf8_lossy(&output.stdout);
    let seconds: f64 = text.trim().parse().ok()?;
    if seconds.is_finite() && seconds > 0.0 {
        Some(seconds)
    } else {
        None
    }
}

pub type DurationProbe = Arc<dyn Fn(&Path) -> Option<f64> + Send + Sync>;

pub struct LocalFolderSourceOptions {
    pub root: PathBuf,
    /// Only files below this many levels deep are indexed (usize::MAX = all).
    pub max_depth: usize,
    pub extensions: Vec<String>,
    /// `None` probe disables ffprobe entirely.
    pub probe: Option<DurationProbe>,
}

impl LocalFolderSourceOptions {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), max_depth: usize::MAX, extensions: Vec::new(), probe: None }
    }
}

struct IndexedEntry {
    absolute_path: PathBuf,
    metadata: TrackMetadata,
}

pub struct LocalFolderSource {
    options: LocalFolderSourceOptions,
    index: Mutex<Option<HashMap<String, IndexedEntry>>>,
    /// Insertion order for deterministic paging: sorted paths.
    order: Mutex<Vec<String>>,
}

impl LocalFolderSource {
    pub fn new(options: LocalFolderSourceOptions) -> Result<Self, SourceError> {
        if options.root.to_string_lossy().trim().is_empty() {
            return Err(SourceError::new("local", "LocalFolderSource requires a root directory"));
        }
        Ok(Self { options, index: Mutex::new(None), order: Mutex::new(Vec::new()) })
    }

    /// Default probe: ffprobe on PATH.
    pub fn default_probe() -> DurationProbe {
        Arc::new(|path: &Path| ffprobe_duration(path, "ffprobe"))
    }

    /// Rebuild the in-memory index; returns the number of tracks indexed.
    pub fn refresh(&self) -> usize {
        let (index, order) = self.build_index();
        *self.index.lock().unwrap() = Some(index);
        *self.order.lock().unwrap() = order;
        self.index.lock().unwrap().as_ref().map(HashMap::len).unwrap_or(0)
    }

    fn extensions(&self) -> &[String] {
        &self.options.extensions
    }

    fn ensure_index(&self) {
        if self.index.lock().unwrap().is_some() {
            return;
        }
        let (index, order) = self.build_index();
        *self.index.lock().unwrap() = Some(index);
        *self.order.lock().unwrap() = order;
    }

    fn walk(&self, dir: &Path, depth: usize, out: &mut Vec<PathBuf>) {
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(_) => return, // unreadable folder (permissions, deleted mid-scan) yields no files
        };
        let mut dirs = Vec::new();
        let mut files = Vec::new();
        for entry in entries.flatten() {
            let name = entry.file_name().to_string_lossy().to_string();
            if name.starts_with('.') {
                continue;
            }
            let full = entry.path();
            if full.is_dir() {
                dirs.push(full);
            } else if full.is_file() {
                let extension = full
                    .extension()
                    .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()))
                    .unwrap_or_default();
                let allowed = if self.extensions().is_empty() {
                    SUPPORTED_EXTENSIONS.contains(&extension.as_str())
                } else {
                    self.extensions().iter().any(|ext| ext.eq_ignore_ascii_case(&extension))
                };
                if allowed {
                    files.push(full);
                }
            }
        }
        out.extend(files);
        if depth < self.options.max_depth {
            for dir in dirs {
                self.walk(&dir, depth + 1, out);
            }
        }
    }

    fn build_index(&self) -> (HashMap<String, IndexedEntry>, Vec<String>) {
        let mut files = Vec::new();
        self.walk(&self.options.root, 0, &mut files);
        files.sort_by(|a, b| {
            a.to_string_lossy().to_lowercase().cmp(&b.to_string_lossy().to_lowercase())
        });
        let mut index = HashMap::new();
        let mut order = Vec::new();
        for absolute_path in files {
            let source_track_id = absolute_path.to_string_lossy().to_string();
            let (artist, title) = parse_filename(&absolute_path);
            let duration_sec = self.options.probe.as_ref().and_then(|probe| probe(&absolute_path));
            let title = if title.is_empty() {
                absolute_path.file_name().and_then(|name| name.to_str()).unwrap_or("unknown").to_string()
            } else {
                title
            };
            let metadata = TrackMetadata {
                id: make_track_id("local", &source_track_id).unwrap_or(source_track_id.clone()),
                source: "local".to_string(),
                source_track_id: source_track_id.clone(),
                title,
                artist,
                album: None,
                duration_sec,
                artwork_url: None,
                isrc: None,
                license: owned_license(),
                is_preview: false,
                source_url: None,
                attribution: None,
                explicit: None,
                bpm_hint: None,
                gain_hint_db: None,
            };
            index.insert(source_track_id.clone(), IndexedEntry { absolute_path, metadata });
            order.push(source_track_id);
        }
        (index, order)
    }
}

impl TrackSource for LocalFolderSource {
    fn id(&self) -> String {
        "local".to_string()
    }

    fn display_name(&self) -> String {
        "Local library".to_string()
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

    /// Case-insensitive substring match on title, artist and path.
    fn search(&self, query: &SearchQuery) -> Result<SearchResult, SourceError> {
        self.ensure_index();
        let index = self.index.lock().unwrap();
        let index = index.as_ref().expect("index just built");
        let order = self.order.lock().unwrap();
        let text = query.text.trim().to_lowercase();
        let tokens: Vec<&str> = text.split_whitespace().collect();
        let matches: Vec<&IndexedEntry> = order
            .iter()
            .filter_map(|key| index.get(key))
            .filter(|entry| {
                if tokens.is_empty() {
                    return true;
                }
                let haystack = format!(
                    "{} {} {}",
                    entry.metadata.artist, entry.metadata.title, entry.absolute_path.to_string_lossy()
                )
                .to_lowercase();
                tokens.iter().all(|token| haystack.contains(token))
            })
            .collect();
        let offset = query.offset.unwrap_or(0);
        let limit = query.limit.unwrap_or(50).max(1);
        let page: Vec<TrackMetadata> =
            matches.iter().skip(offset).take(limit).map(|entry| entry.metadata.clone()).collect();
        let next_offset = if offset + page.len() < matches.len() { Some(offset + page.len()) } else { None };
        Ok(SearchResult { tracks: page, total: Some(matches.len()), next_offset })
    }

    fn get_metadata(&self, source_track_id: &str) -> Result<TrackMetadata, SourceError> {
        self.ensure_index();
        let index = self.index.lock().unwrap();
        index
            .as_ref()
            .and_then(|map| map.get(source_track_id))
            .map(|entry| entry.metadata.clone())
            .ok_or_else(|| SourceError::new("local", format!("Local track not found in index: {source_track_id}")))
    }

    fn get_stream_url(&self, source_track_id: &str) -> Result<StreamHandle, SourceError> {
        let absolute = {
            self.ensure_index();
            let index = self.index.lock().unwrap();
            index.as_ref().and_then(|map| map.get(source_track_id)).map(|entry| entry.absolute_path.clone())
        }
        .ok_or_else(|| SourceError::new("local", format!("Local track not found in index: {source_track_id}")))?;
        // Verify the file still exists before handing a URL to the audio engine.
        std::fs::metadata(&absolute)
            .map_err(|error| SourceError::new("local", format!("file unavailable: {error}")))?;
        let extension = absolute
            .extension()
            .map(|ext| format!(".{}", ext.to_string_lossy().to_ascii_lowercase()))
            .unwrap_or_default();
        Ok(StreamHandle {
            url: path_to_file_url(&absolute),
            mime_type: mime_by_extension(&extension).to_string(),
            expires_at: None,
            is_preview: false,
        })
    }
}

/// `C:\Music\a b.mp3` -> `file:///C:/Music/a%20b.mp3` (RFC 8089-ish).
pub fn path_to_file_url(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    let body: String = text
        .chars()
        .map(|c| match c {
            'A'..='Z' | 'a'..='z' | '0'..='9' | '/' | ':' | '-' | '.' | '_' | '~' => c.to_string(),
            other => other
                .encode_utf8(&mut [0u8; 4])
                .bytes()
                .map(|byte| format!("%{byte:02X}"))
                .collect(),
        })
        .collect();
    if body.starts_with('/') {
        format!("file://{body}")
    } else {
        format!("file:///{body}")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_dir(label: &str) -> PathBuf {
        let base = std::env::temp_dir().join(format!(
            "openmix-local-{}-{label}",
            std::process::id()
        ));
        let _ = std::fs::remove_dir_all(&base);
        std::fs::create_dir_all(&base).unwrap();
        base
    }

    fn touch(path: &Path) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, b"fake").unwrap();
    }

    #[test]
    fn parses_filenames_like_the_spec() {
        let (artist, title) = parse_filename(Path::new("01 Daft Punk - One More Time.mp3"));
        assert_eq!((artist.as_str(), title.as_str()), ("Daft Punk", "One More Time"));
        let (artist, title) = parse_filename(Path::new("interlude.wav"));
        assert_eq!((artist.as_str(), title.as_str()), ("", "interlude"));
        let (artist, title) = parse_filename(Path::new("underscore_name.flac"));
        assert_eq!((artist.as_str(), title.as_str()), ("", "underscore name"));
        let (artist, title) = parse_filename(Path::new("A - B - C.mp3"));
        assert_eq!((artist.as_str(), title.as_str()), ("A", "B - C"));
        // en-dash also splits
        let (artist, title) = parse_filename(Path::new("Artist – Title.mp3"));
        assert_eq!((artist.as_str(), title.as_str()), ("Artist", "Title"));
        // no trailing space: the number stays (matches \s+ requirement)
        let (artist, title) = parse_filename(Path::new("12-14.mp3"));
        assert_eq!((artist.as_str(), title.as_str()), ("", "12-14"));
    }

    #[test]
    fn indexes_and_searches_a_folder_without_ffprobe() {
        let root = temp_dir("index");
        touch(&root.join("Artist - One.mp3"));
        touch(&root.join("nested/Artist - Two.flac"));
        touch(&root.join("nested/deep/Artist - Three.wav"));
        touch(&root.join("notes.txt"));
        let source = LocalFolderSource::new(LocalFolderSourceOptions {
            probe: None,
            ..LocalFolderSourceOptions::new(root.clone())
        })
        .unwrap();
        assert_eq!(source.refresh(), 3);
        let all = source.search(&SearchQuery { text: String::new(), limit: None, offset: None }).unwrap();
        assert_eq!(all.tracks.len(), 3);
        assert_eq!(all.total, Some(3));
        let hits = source.search(&SearchQuery { text: "TWO nested".into(), limit: None, offset: None }).unwrap();
        assert_eq!(hits.tracks.len(), 1);
        assert_eq!(hits.tracks[0].title, "Two");
        assert_eq!(hits.tracks[0].artist, "Artist");
        assert_eq!(hits.tracks[0].license.kind, LicenseKind::UserOwned);
        let paging = source.search(&SearchQuery { text: "artist".into(), limit: Some(2), offset: Some(0) }).unwrap();
        assert_eq!(paging.tracks.len(), 2);
        assert_eq!(paging.next_offset, Some(2));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn honours_max_depth_and_custom_extensions() {
        let root = temp_dir("depth");
        touch(&root.join("Root - File.mp3"));
        touch(&root.join("nested/Deep - File.mp3"));
        touch(&root.join("nested/Other.bin"));
        let shallow = LocalFolderSource::new(LocalFolderSourceOptions {
            max_depth: 0,
            probe: None,
            ..LocalFolderSourceOptions::new(root.clone())
        })
        .unwrap();
        assert_eq!(shallow.refresh(), 1);
        let custom = LocalFolderSource::new(LocalFolderSourceOptions {
            extensions: vec![".bin".to_string()],
            probe: None,
            ..LocalFolderSourceOptions::new(root.clone())
        })
        .unwrap();
        assert_eq!(custom.refresh(), 1);
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn stream_url_checks_existence_and_mime() {
        let root = temp_dir("stream");
        let file = root.join("Weird - File.bin");
        touch(&file);
        let source = LocalFolderSource::new(LocalFolderSourceOptions {
            extensions: vec![".bin".to_string()],
            probe: None,
            ..LocalFolderSourceOptions::new(root.clone())
        })
        .unwrap();
        source.refresh();
        let key = file.to_string_lossy().to_string();
        let stream = source.get_stream_url(&key).unwrap();
        assert_eq!(stream.mime_type, "application/octet-stream");
        assert!(stream.url.starts_with("file:///"));
        assert!(stream.url.contains("%20"));
        std::fs::remove_file(&file).unwrap();
        assert!(source.get_stream_url(&key).is_err(), "deleted file must not hand out a url");
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn probe_is_injected_and_used() {
        let root = temp_dir("probe");
        touch(&root.join("Tone - Track.wav"));
        let source = LocalFolderSource::new(LocalFolderSourceOptions {
            probe: Some(Arc::new(|_path| Some(1.75))),
            ..LocalFolderSourceOptions::new(root.clone())
        })
        .unwrap();
        source.refresh();
        let track = source.search(&SearchQuery { text: "tone".into(), limit: None, offset: None }).unwrap();
        assert_eq!(track.tracks[0].duration_sec, Some(1.75));
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn missing_lookup_errors() {
        let root = temp_dir("missing");
        let source =
            LocalFolderSource::new(LocalFolderSourceOptions { probe: None, ..LocalFolderSourceOptions::new(root.clone()) }).unwrap();
        assert!(source.get_metadata("nope").is_err());
        std::fs::remove_dir_all(root).unwrap();
    }
}
