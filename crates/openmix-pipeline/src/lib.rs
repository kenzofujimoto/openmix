//! Job pipeline: fetch -> normalize -> analyze -> separate (roadmap step 8).
//!
//! Design rules that the UI depends on:
//!  - Playback never waits for this. A track is playable once `prepare` reaches
//!    its download step; analysis/stems/waveform keep updating through events.
//!  - Every degradation is recorded, not thrown: worker offline / no model =>
//!    job `skipped` with a reason; the deck keeps working on the full mix.
//!  - The queue is resumable: a killed app leaves `running` rows that
//!    [queue::QueuePort::claim_next] re-queues after the stale window.

pub mod queue;
pub mod runner;

pub use queue::{Job, JobState, QueuePort, SqliteQueue};
pub use runner::{
    Analyzer, AudioProcessor, Downloader, Home, JobEvent, Outcome, Pipeline, SourceResolver,
};
