//! Beat sync math: tempo matching (BPM sync) and beat-phase alignment.
//!
//! Playback model: a deck plays its source file at `rate` (1 = original
//! tempo). `rate = 1 + pitch_percent / 100`; key-lock is handled by the
//! time-stretch engine, so changing rate does not change the audible key.

use serde::{Deserialize, Serialize};

use crate::beatgrid::GridError;
use crate::types::BeatQuantize;

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct TempoSyncResult {
    /// Playback rate to apply to the follower deck.
    pub target_rate: f64,
    /// Same value as a pitch-fader percentage.
    pub pitch_percent: f64,
    /// The exact ratio needed to match the leader.
    pub desired_rate: f64,
    /// True when the exact match exceeds the pitch range and was clamped.
    pub clamped: bool,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct DeckPhaseState {
    pub anchor_sec: f64,
    pub bpm: f64,
    /// Current playhead position in source-timeline seconds.
    pub position_sec: f64,
    pub beats_per_bar: Option<u32>,
}

#[derive(Debug, Clone, Copy, PartialEq, Serialize, Deserialize)]
pub struct PhaseOffset {
    /// Signed beats the follower must advance (positive) or delay (negative).
    pub offset_beats: f64,
    /// Same shift in follower source-timeline seconds.
    pub offset_sec: f64,
    pub direction: PhaseDirection,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PhaseDirection {
    Advance,
    Retard,
    Aligned,
}

fn assert_positive(value: f64, name: &'static str) -> Result<(), GridError> {
    if !value.is_finite() || value <= 0.0 {
        return Err(GridError::NotFinite(name));
    }
    Ok(())
}

pub fn pitch_to_rate(pitch_percent: f64) -> f64 {
    1.0 + pitch_percent / 100.0
}

pub fn rate_to_pitch_percent(rate: f64) -> f64 {
    (rate - 1.0) * 100.0
}

/// Tempo actually heard when a track of `original_bpm` plays at `rate`.
pub fn effective_bpm(original_bpm: f64, rate: f64) -> Result<f64, GridError> {
    assert_positive(original_bpm, "originalBpm")?;
    assert_positive(rate, "rate")?;
    Ok(original_bpm * rate)
}

/// Tempo sync: the follower playback rate that matches the leader's audible
/// BPM, clamped to the follower's pitch-fader range.
pub fn compute_tempo_sync(
    leader_effective_bpm: f64,
    follower_original_bpm: f64,
    max_pitch_percent: f64,
) -> Result<TempoSyncResult, GridError> {
    assert_positive(leader_effective_bpm, "leaderEffectiveBpm")?;
    assert_positive(follower_original_bpm, "followerOriginalBpm")?;
    if !max_pitch_percent.is_finite() || max_pitch_percent <= 0.0 || max_pitch_percent > 100.0 {
        return Err(GridError::NotFinite("maxPitchPercent"));
    }
    let desired_rate = leader_effective_bpm / follower_original_bpm;
    let min_rate = 1.0 - max_pitch_percent / 100.0;
    let max_rate = 1.0 + max_pitch_percent / 100.0;
    let target_rate = desired_rate.clamp(min_rate, max_rate);
    Ok(TempoSyncResult {
        target_rate,
        pitch_percent: rate_to_pitch_percent(target_rate),
        desired_rate,
        clamped: target_rate != desired_rate,
    })
}

/// Beat phase within [0, 1): 0 = on a beat line, 0.5 = halfway.
pub fn beat_phase(anchor_sec: f64, bpm: f64, position_sec: f64) -> Result<f64, GridError> {
    assert_positive(bpm, "bpm")?;
    if !anchor_sec.is_finite() || !position_sec.is_finite() {
        return Err(GridError::NotFinite("anchorSec/positionSec"));
    }
    let beats = (position_sec - anchor_sec) / (60.0 / bpm);
    Ok(beats - beats.floor())
}

/// Seconds until the next beat line at or after `position_sec`.
pub fn time_to_next_beat(anchor_sec: f64, bpm: f64, position_sec: f64) -> Result<f64, GridError> {
    let phase = beat_phase(anchor_sec, bpm, position_sec)?;
    Ok(if phase == 0.0 { 0.0 } else { (1.0 - phase) * (60.0 / bpm) })
}

/// Phase sync: how far the follower must move in its own source timeline so
/// its beats (or downbeats for `Bar`) line up with the leader's.
///
/// Positive offset = follower is behind and must advance; negative = ahead.
/// Valid after tempo sync has equalised the effective BPMs.
pub fn compute_phase_offset(
    leader: &DeckPhaseState,
    follower: &DeckPhaseState,
    quantize: BeatQuantize,
) -> Result<PhaseOffset, GridError> {
    assert_positive(leader.bpm, "leader.bpm")?;
    assert_positive(follower.bpm, "follower.bpm")?;
    let modulus_beats: f64 = match quantize {
        BeatQuantize::Beat => 1.0,
        BeatQuantize::Bar => {
            let leader_bpb = leader.beats_per_bar.unwrap_or(4) as f64;
            let follower_bpb = follower.beats_per_bar.unwrap_or(4) as f64;
            if follower_bpb != leader_bpb {
                return Err(GridError::InvalidBeatsPerBar(follower.beats_per_bar.unwrap_or(0)));
            }
            leader_bpb
        }
    };
    let leader_beats = (leader.position_sec - leader.anchor_sec) / (60.0 / leader.bpm);
    let follower_beats = (follower.position_sec - follower.anchor_sec) / (60.0 / follower.bpm);
    let offset_beats = wrap_signed(leader_beats - follower_beats, modulus_beats);
    let offset_sec = offset_beats * (60.0 / follower.bpm);
    let direction = if offset_beats > 0.0 {
        PhaseDirection::Advance
    } else if offset_beats < 0.0 {
        PhaseDirection::Retard
    } else {
        PhaseDirection::Aligned
    };
    Ok(PhaseOffset { offset_beats, offset_sec, direction })
}

/// Normalize to [0, modulus), then map to (-modulus/2, modulus/2].
fn wrap_signed(value: f64, modulus: f64) -> f64 {
    let mut wrapped = ((value % modulus) + modulus) % modulus;
    if wrapped > modulus / 2.0 {
        wrapped -= modulus;
    }
    wrapped
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pitch_round_trip() {
        assert!((pitch_to_rate(8.0) - 1.08).abs() < 1e-12);
        assert!((rate_to_pitch_percent(1.08) - 8.0).abs() < 1e-12);
        assert!((effective_bpm(120.0, 1.05).unwrap() - 126.0).abs() < 1e-9);
        assert!(effective_bpm(0.0, 1.0).is_err());
    }

    #[test]
    fn tempo_sync_exact() {
        let r = compute_tempo_sync(128.0, 120.0, 8.0).unwrap();
        assert!(!r.clamped);
        assert!((r.target_rate - 128.0 / 120.0).abs() < 1e-12);
        assert!((r.pitch_percent - 6.666_666_666_666_667).abs() < 1e-9);
    }

    #[test]
    fn tempo_sync_clamps_at_the_fader_end() {
        let r = compute_tempo_sync(150.0, 120.0, 8.0).unwrap();
        assert!(r.clamped);
        assert!((r.target_rate - 1.08).abs() < 1e-12);
        let down = compute_tempo_sync(100.0, 120.0, 8.0).unwrap();
        assert!(down.clamped);
        assert!((down.target_rate - 0.92).abs() < 1e-12);
    }

    #[test]
    fn tempo_sync_rejects_bad_input() {
        assert!(compute_tempo_sync(0.0, 120.0, 8.0).is_err());
        assert!(compute_tempo_sync(120.0, 120.0, 0.0).is_err());
        assert!(compute_tempo_sync(120.0, 120.0, 101.0).is_err());
    }

    #[test]
    fn beat_phase_basics() {
        // 120 BPM, anchor 1.0: every 0.5 s is a beat.
        assert!(beat_phase(1.0, 120.0, 2.0).unwrap().abs() < 1e-12);
        assert!((beat_phase(1.0, 120.0, 2.25).unwrap() - 0.5).abs() < 1e-12);
        // negative position still lands in [0, 1)
        assert!((beat_phase(1.0, 120.0, 0.75).unwrap() - 0.5).abs() < 1e-12);
        assert!(time_to_next_beat(1.0, 120.0, 2.0).unwrap() < 1e-12);
        assert!((time_to_next_beat(1.0, 120.0, 2.25).unwrap() - 0.25).abs() < 1e-12);
    }

    #[test]
    fn phase_offset_wraps_within_a_beat() {
        let leader = DeckPhaseState { anchor_sec: 1.0, bpm: 120.0, position_sec: 10.0, beats_per_bar: Some(4) };
        // follower 0.1 s behind the leader's beat grid -> advance
        let follower = DeckPhaseState { anchor_sec: 1.0, bpm: 120.0, position_sec: 9.9, beats_per_bar: Some(4) };
        let offset = compute_phase_offset(&leader, &follower, BeatQuantize::Beat).unwrap();
        assert_eq!(offset.direction, PhaseDirection::Advance);
        assert!((offset.offset_beats - 0.2).abs() < 1e-9);
        assert!((offset.offset_sec - 0.1).abs() < 1e-9);

        // exactly one beat apart -> aligned (wrap to zero)
        let aligned = DeckPhaseState { position_sec: 10.5, ..follower };
        let offset = compute_phase_offset(&leader, &aligned, BeatQuantize::Beat).unwrap();
        assert!(offset.offset_beats.abs() < 1e-9 || (offset.offset_beats - 1.0).abs() < 1e-9);

        // follower ahead -> retard
        let ahead = DeckPhaseState { position_sec: 10.15, ..follower };
        let offset = compute_phase_offset(&leader, &ahead, BeatQuantize::Beat).unwrap();
        assert_eq!(offset.direction, PhaseDirection::Retard);
        assert!(offset.offset_beats < 0.0);
    }

    #[test]
    fn bar_sync_requires_shared_beats_per_bar() {
        let leader = DeckPhaseState { anchor_sec: 0.0, bpm: 120.0, position_sec: 4.0, beats_per_bar: Some(4) };
        let follower3 = DeckPhaseState { anchor_sec: 0.0, bpm: 120.0, position_sec: 4.0, beats_per_bar: Some(3) };
        assert!(compute_phase_offset(&leader, &follower3, BeatQuantize::Bar).is_err());
        let follower4 = DeckPhaseState { beats_per_bar: Some(4), ..follower3 };
        let offset = compute_phase_offset(&leader, &follower4, BeatQuantize::Bar).unwrap();
        assert_eq!(offset.direction, PhaseDirection::Aligned);
    }
}
