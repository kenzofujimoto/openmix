//! Pluggable music providers for OpenMix.
//!
//! Every provider implements `openmix_core::types::TrackSource`. The registry
//! fans searches out in priority order, isolates failures, de-duplicates by
//! ISRC and resolves global `"{source}:{id}"` track ids.

pub mod archive;
pub mod deezer;
pub mod fetch;
pub mod jamendo;
pub mod local;
pub mod registry;
pub mod soundcloud;
pub mod timeutil;
pub mod ytdlp;

pub use archive::{
    archive_license, decode_entities, is_audio_file, map_archive_track, parse_archive_length,
    percent_decode, InternetArchiveOptions, InternetArchiveSource,
};
pub use deezer::{map_deezer_track, parse_signed_expiry, DeezerSource};
pub use fetch::{build_url, JsonFetcher, ReqwestFetcher};
pub use jamendo::{map_jamendo_track, parse_cc_license, JamendoAudioFormat, JamendoOptions, JamendoSource};
pub use local::{ffprobe_duration, mime_by_extension, parse_filename, LocalFolderSource, LocalFolderSourceOptions, SUPPORTED_EXTENSIONS};
pub use registry::{
    AggregatedSearchResult, SearchAllOptions, SourceRegistry, SourceSearchFailure,
    PRIORITY_ARCHIVE, PRIORITY_DEEZER, PRIORITY_GREY_ZONE, PRIORITY_JAMENDO, PRIORITY_LOCAL,
    PRIORITY_SOUNDCLOUD,
};
pub use soundcloud::{map_soundcloud_track, SoundCloudOptions, SoundCloudSource, SOUNDCLOUD_ENV_CLIENT_ID};
pub use timeutil::epoch_to_rfc3339;
pub use ytdlp::{CommandRunner, ProcessRunner, YtdlpSource, YtdlpSourceOptions, YTDLP_ENV_FLAG};
