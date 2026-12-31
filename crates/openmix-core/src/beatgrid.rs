//! Beat grid math on the source timeline (seconds of the original file,
//! not adjusted for playback rate). Ported 1:1 from `@openmix/core/beatgrid`.

use serde::{Deserialize, Serialize};

pub const MIN_BPM: f64 = 30.0;
pub const MAX_BPM: f64 = 300.0;

/// A beat grid maps beat indices to source-timeline seconds.
/// Beat `n` sits at `anchor_sec + n * 60 / bpm`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct BeatGrid {
    pub anchor_sec: f64,
    pub bpm: f64,
    pub beats_per_bar: u32,
    /// Analyzer confidence in [0, 1], when the analyzer reports one.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub confidence: Option<f64>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BeatPosition {
    /// Zero-based beat counter; negative before the grid anchor.
    pub index: i64,
    /// Zero-based bar number (display as bar + 1).
    pub bar: i64,
    /// Zero-based beat inside the bar (display as beat_in_bar + 1).
    pub beat_in_bar: u32,
}

#[derive(Debug, Clone, PartialEq)]
pub enum GridError {
    InvalidBpm(f64),
    InvalidAnchor(f64),
    InvalidBeatsPerBar(u32),
    NotFinite(&'static str),
}

impl std::fmt::Display for GridError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            GridError::InvalidBpm(v) => {
                write!(f, "BeatGrid.bpm must be within [{MIN_BPM}, {MAX_BPM}], got {v}")
            }
            GridError::InvalidAnchor(v) => {
                write!(f, "BeatGrid.anchorSec must be a finite number >= 0, got {v}")
            }
            GridError::InvalidBeatsPerBar(v) => {
                write!(f, "BeatGrid.beatsPerBar must be an integer within [1, 16], got {v}")
            }
            GridError::NotFinite(field) => write!(f, "{field} must be a finite number"),
        }
    }
}

impl std::error::Error for GridError {}

/// Validate a grid; returns it unchanged when usable.
pub fn create_beat_grid(grid: &BeatGrid) -> Result<BeatGrid, GridError> {
    if !grid.bpm.is_finite() || grid.bpm < MIN_BPM || grid.bpm > MAX_BPM {
        return Err(GridError::InvalidBpm(grid.bpm));
    }
    if !grid.anchor_sec.is_finite() || grid.anchor_sec < 0.0 {
        return Err(GridError::InvalidAnchor(grid.anchor_sec));
    }
    if grid.beats_per_bar < 1 || grid.beats_per_bar > 16 {
        return Err(GridError::InvalidBeatsPerBar(grid.beats_per_bar));
    }
    Ok(grid.clone())
}

impl BeatGrid {
    /// `Ok(self)` when the grid is usable (validates bpm/anchor/beatsPerBar).
    pub fn validate(&self) -> Result<BeatGrid, GridError> {
        create_beat_grid(self)
    }
}

/// Seconds per beat at a given BPM.
pub fn beat_period_sec(bpm: f64) -> Result<f64, GridError> {
    if !bpm.is_finite() || bpm <= 0.0 {
        return Err(GridError::InvalidBpm(bpm));
    }
    Ok(60.0 / bpm)
}

/// Fractional beat position of `time_sec` (4.5 = between beat 4 and 5).
pub fn beat_position_at(grid: &BeatGrid, time_sec: f64) -> Result<f64, GridError> {
    create_beat_grid(grid)?;
    if !time_sec.is_finite() {
        return Err(GridError::NotFinite("timeSec"));
    }
    Ok((time_sec - grid.anchor_sec) / beat_period_sec(grid.bpm)?)
}

/// Index of the last beat at or before `time_sec`.
pub fn beat_index_at(grid: &BeatGrid, time_sec: f64) -> Result<i64, GridError> {
    Ok(beat_position_at(grid, time_sec)?.floor() as i64)
}

/// Source time of a beat index.
pub fn beat_time_sec(grid: &BeatGrid, beat_index: i64) -> Result<f64, GridError> {
    create_beat_grid(grid)?;
    Ok(grid.anchor_sec + beat_index as f64 * beat_period_sec(grid.bpm)?)
}

/// Bar/beat decomposition of `time_sec` for UI display.
pub fn beat_position(grid: &BeatGrid, time_sec: f64) -> Result<BeatPosition, GridError> {
    create_beat_grid(grid)?;
    let index = beat_index_at(grid, time_sec)?;
    let beats = grid.beats_per_bar as i64;
    Ok(BeatPosition {
        index,
        bar: index.div_euclid(beats),
        beat_in_bar: index.rem_euclid(beats) as u32,
    })
}

/// Time of the beat nearest to `time_sec`.
pub fn nearest_beat_time_sec(grid: &BeatGrid, time_sec: f64) -> Result<f64, GridError> {
    let index = beat_position_at(grid, time_sec)?.round();
    beat_time_sec(grid, index as i64)
}

/// Snap any time to the closest grid line (`Bar` snaps to bar starts).
pub fn snap_to_grid(
    grid: &BeatGrid,
    time_sec: f64,
    quantize: crate::types::BeatQuantize,
) -> Result<f64, GridError> {
    create_beat_grid(grid)?;
    let beats = match quantize {
        crate::types::BeatQuantize::Beat => 1.0,
        crate::types::BeatQuantize::Bar => grid.beats_per_bar as f64,
    };
    let raw = (time_sec - grid.anchor_sec) / beat_period_sec(grid.bpm)?;
    let snapped = (raw / beats).round() * beats;
    Ok(grid.anchor_sec + snapped * beat_period_sec(grid.bpm)?)
}

/// Move the whole grid by dragging one beat line: the beat nearest to
/// `time_sec` ends up exactly at `time_sec`. For manual grid editing.
pub fn move_grid_to(grid: &BeatGrid, time_sec: f64) -> Result<BeatGrid, GridError> {
    create_beat_grid(grid)?;
    if !time_sec.is_finite() || time_sec < 0.0 {
        return Err(GridError::InvalidAnchor(time_sec));
    }
    let period = beat_period_sec(grid.bpm)?;
    let index = ((time_sec - grid.anchor_sec) / period).round();
    let anchor_sec = (time_sec - index * period).max(0.0);
    create_beat_grid(&BeatGrid { anchor_sec, ..grid.clone() })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::BeatQuantize;

    fn grid() -> BeatGrid {
        BeatGrid { anchor_sec: 1.0, bpm: 120.0, beats_per_bar: 4, confidence: Some(0.9) }
    }

    #[test]
    fn validation() {
        create_beat_grid(&grid()).unwrap();
        assert_eq!(create_beat_grid(&BeatGrid { bpm: 29.0, ..grid() }), Err(GridError::InvalidBpm(29.0)));
        assert_eq!(create_beat_grid(&BeatGrid { bpm: 301.0, ..grid() }), Err(GridError::InvalidBpm(301.0)));
        assert_eq!(create_beat_grid(&BeatGrid { anchor_sec: -0.1, ..grid() }), Err(GridError::InvalidAnchor(-0.1)));
        assert_eq!(
            create_beat_grid(&BeatGrid { beats_per_bar: 0, ..grid() }),
            Err(GridError::InvalidBeatsPerBar(0))
        );
    }

    #[test]
    fn positions_and_times() {
        // 120 BPM -> 0.5 s per beat, anchor at 1.0 s.
        assert!((beat_position_at(&grid(), 2.0).unwrap() - 2.0).abs() < 1e-9);
        assert_eq!(beat_index_at(&grid(), 2.24).unwrap(), 2);
        assert_eq!(beat_index_at(&grid(), 0.6).unwrap(), -1); // before the anchor
        assert!((beat_time_sec(&grid(), 4).unwrap() - 3.0).abs() < 1e-9);
        let pos = beat_position(&grid(), 3.2).unwrap();
        assert_eq!((pos.index, pos.bar, pos.beat_in_bar), (4, 1, 0));
        // negative indices decompose with floor semantics
        let before = beat_position(&grid(), 0.6).unwrap();
        assert_eq!((before.index, before.bar, before.beat_in_bar), (-1, -1, 3));
    }

    #[test]
    fn snapping() {
        assert!((nearest_beat_time_sec(&grid(), 2.21).unwrap() - 2.0).abs() < 1e-9);
        assert!((snap_to_grid(&grid(), 2.3, BeatQuantize::Beat).unwrap() - 2.5).abs() < 1e-9);
        // bar snap: nearest multiple of 4 beats from the anchor (lines at 1, 3, 5 ...)
        assert!((snap_to_grid(&grid(), 2.3, BeatQuantize::Bar).unwrap() - 3.0).abs() < 1e-9);
        assert!((snap_to_grid(&grid(), 3.1, BeatQuantize::Bar).unwrap() - 3.0).abs() < 1e-9);
    }

    #[test]
    fn dragging_the_grid() {
        // 120 BPM grid anchored at 1.0; dragging the beat nearest 2.06 to 2.06
        // moves the anchor to 1.06 (same phase class).
        let moved = move_grid_to(&grid(), 2.06).unwrap();
        assert!((moved.anchor_sec - 1.06).abs() < 1e-9);
        // dragging before the anchor keeps anchor >= 0
        let clamped = move_grid_to(&BeatGrid { anchor_sec: 0.1, ..grid() }, 0.05).unwrap();
        assert!(clamped.anchor_sec >= 0.0);
    }
}
