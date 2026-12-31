//! Core domain types shared by every OpenMix crate.
//!
//! No IO, no async, no runtime dependencies beyond serde: the same
//! definitions are used by the audio engine, the library, the sources and the
//! UI. This mirrors `@openmix/core` from the original TypeScript design.

pub mod beatgrid;
pub mod keys;
pub mod sync;
pub mod types;

pub use beatgrid::{create_beat_grid, BeatGrid, BeatPosition, MAX_BPM, MIN_BPM};
pub use keys::{
    camelot_neighbors, camelot_to_key, energy_boost_code, format_camelot, format_key,
    harmonic_compatibility, key_name_to_camelot, key_to_camelot, parse_camelot, parse_key,
    CamelotKey, HarmonicCompatibility, HarmonicRelation, MusicalKey,
};
pub use sync::{
    compute_phase_offset, compute_tempo_sync, pitch_to_rate, rate_to_pitch_percent,
    DeckPhaseState, PhaseOffset, TempoSyncResult,
};
pub use types::{
    make_track_id, parse_track_id, LicenseInfo, LicenseKind, SearchQuery, SearchResult,
    SourceCapabilities, SourceError, SourceId, StemName, StreamHandle, TrackMetadata, TrackSource,
    STEM_NAMES,
};
