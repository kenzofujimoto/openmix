//! Typed HTTP client for the OpenMix Python analysis worker.
//!
//! See `docs/ARCHITECTURE.md` §3 for the endpoint contract and the degradation
//! rules: `WorkerErrorKind::Unavailable` means "no analysis right now",
//! `StemsUnavailable` means "analysis fine, separation impossible".

pub mod client;
pub mod types;

pub use client::{ReqwestTransport, Transport, WorkerClient, WorkerError, WorkerErrorKind};
pub use types::{
    to_beat_grid, AnalysisResult, Device, KeyAnalysis, KeyCandidate, SeparateRequest,
    SeparateResult, WorkerCapabilities, WorkerHealth,
};
