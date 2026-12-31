//! OpenMix audio engine: deck graph, mixer maths, WSOLA key-lock, waveform
//! peaks and the cpal adapter. All DSP here is pure Rust and unit-tested by
//! rendering synthetic fixtures through the same code path the device uses.

pub mod biquad;
pub mod buffer;
pub mod decode;
pub mod deck;
pub mod dsp;
pub mod engine;
pub mod player;
pub mod stretch;
pub mod waveform;

pub use buffer::{decode_wav, encode_wav, AudioBuffer};
pub use decode::{decode as decode_with_ffmpeg, ffmpeg_available, DecodeError};
pub use deck::{Deck, DeckLoaded, EqBand, HotCueAction, IsolationMode, LoopState, HOT_CUE_SLOTS, LOOP_BEATS_OPTIONS};
pub use dsp::{
    clamp, clamp01, crossfader_gains, db_to_gain, eq_knob_to_db, gain_to_db, peak, rms, soft_clip,
    soft_clip_curve, tone_energy, CrossfaderCurve, LimiterSettings, DEFAULT_LIMITER,
    EQ_BOOST_DB, EQ_KILL_DB, PITCH_MAX_PERCENT,
};
pub use engine::{AudioEngine, SyncReport, DEFAULT_DECKS};
pub use player::OutputStream;
pub use stretch::Wsola;
pub use waveform::{column_amplitude, compute_peaks, Waveform, WaveformColumn};
