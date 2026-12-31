"""Tempo and beat-grid estimation from an onset envelope.

Method:
  1. FFT autocorrelation of the onset envelope over 60-200 BPM lags. The
     autocorrelation at a lag is exactly the best-phase comb sum for that period,
     so this is the whole candidate search.
  2. Parabolic interpolation around the peak, because a real period (120 BPM at
     hop 512/22050 = 21.53 frames) is not an integer lag; skipping this costs
     several BPM of error and makes the grid drift over a long track.
  3. A log-normal tempo prior (120 BPM, sigma in octaves) to break octave ties.
     On perfectly even material the autocorrelation is genuinely ambiguous — ac at
     43 frames beat ac at 21 for a 120 BPM click track (0.861 vs 0.679) — so a
     prior is required, and the honest consequence is that very fast material
     (drum and bass around 174) may report its half tempo, which is also how DJs
     label it. `to_dict` therefore always exposes the full beat list.
  4. Comb-filter phase search, then per-beat snapping to a local envelope peak.

Frame times are converted using the window CENTRE (`frame*hop + frame_size/2`);
using the window start biases every beat ~46 ms early at these settings.

This is a starting grid the DJ edits (see `moveGridTo`/`snapToGrid` in
@openmix/core); madmom or Essentia can replace it behind the same interface.
"""

from __future__ import annotations

import math
from dataclasses import dataclass, field

import numpy as np

MIN_BPM = 60.0
MAX_BPM = 200.0
PRIOR_BPM = 120.0
PRIOR_SIGMA_OCTAVES = 0.6
# Search resolution for the fractional period refinement, in lag frames.
MAX_REFINE_SHIFT = 1.0


@dataclass(frozen=True)
class TempoResult:
    bpm: float
    anchor_sec: float
    beats_per_bar: int
    confidence: float
    beat_times: list[float] = field(default_factory=list)

    def to_dict(self) -> dict:
        return {
            "bpm": round(self.bpm, 3),
            "anchorSec": round(self.anchor_sec, 4),
            "beatsPerBar": self.beats_per_bar,
            "confidence": round(self.confidence, 4),
            "beatTimes": [round(value, 4) for value in self.beat_times],
        }


def lag_bounds(hop_sec: float) -> tuple[int, int]:
    min_lag = max(2, int(math.floor(60.0 / MAX_BPM / hop_sec)))
    max_lag = max(min_lag + 1, int(math.ceil(60.0 / MIN_BPM / hop_sec)))
    return min_lag, max_lag


def autocorrelation(envelope: np.ndarray, max_lag: int) -> np.ndarray:
    """Normalised autocorrelation for lags 0..max_lag via a zero-padded FFT."""
    size = 1
    while size < 2 * envelope.size:
        size *= 2
    spectrum = np.fft.rfft(envelope, n=size)
    full = np.fft.irfft(spectrum * np.conj(spectrum), n=size)[: max_lag + 1]
    energy = float(np.dot(envelope, envelope))
    return full / energy if energy > 0 else full


def tempo_prior(bpm: float, *, center: float = PRIOR_BPM, sigma_octaves: float = PRIOR_SIGMA_OCTAVES) -> float:
    """Log-normal weight: 1.0 at the centre, halved about 0.85 octaves away."""
    if bpm <= 0 or center <= 0:
        return 0.0
    ratio = math.log2(bpm / center) / sigma_octaves
    return math.exp(-0.5 * ratio * ratio)


def _bpm_for(lag_frames: float, hop_sec: float) -> float:
    return 60.0 / (lag_frames * hop_sec) if lag_frames > 0 else 0.0


def _refine_peak(ac: np.ndarray, index: int) -> float:
    """Parabolic vertex through ac[index-1..index+1], clamped to +-1 lag."""
    if index <= 0 or index >= ac.size - 1:
        return float(index)
    left, centre, right = float(ac[index - 1]), float(ac[index]), float(ac[index + 1])
    denominator = left - 2.0 * centre + right
    if denominator == 0:
        return float(index)
    shift = 0.5 * (left - right) / denominator
    return index + float(np.clip(shift, -MAX_REFINE_SHIFT, MAX_REFINE_SHIFT))


def _best_lag(ac: np.ndarray, min_lag: int, max_lag: int, hop_sec: float) -> tuple[float, float, float]:
    """Highest prior-weighted score. Returns (lag, raw_score, confidence)."""
    window = ac[min_lag : max_lag + 1]
    if window.size == 0:
        return 0.0, 0.0, 0.0
    index = int(np.argmax(window)) + min_lag
    lag = _refine_peak(ac, index)
    score = float(window[index - min_lag])
    weighted = score * tempo_prior(_bpm_for(lag, hop_sec))
    # Neighbours can win once the prior is applied (the raw peak may sit on a
    # sub-harmonic); scan the small local set and the exact half/double lags.
    for candidate in {index - 1, index + 1, index, max(min_lag, index // 2), min(max_lag, index * 2)}:
        if candidate < min_lag or candidate > max_lag or candidate == index:
            continue
        refined = _refine_peak(ac, candidate)
        value = float(ac[candidate]) * tempo_prior(_bpm_for(refined, hop_sec))
        if value > weighted:
            weighted, lag, score = value, refined, float(ac[candidate])

    others = np.delete(ac[min_lag : max_lag + 1], index - min_lag)
    baseline = float(np.percentile(others, 90)) if others.size else 0.0
    confidence = float(np.clip((score - max(baseline, 0.0)) / score, 0.0, 1.0)) if score > 0 else 0.0
    return lag, score, confidence


def _frame_time(frame: float, hop_sec: float, centre_offset_sec: float) -> float:
    return frame * hop_sec + centre_offset_sec


def _parabolic_vertex(envelope: np.ndarray, index: int) -> float:
    """Sub-frame peak position around an integer maximum."""
    if index <= 0 or index >= envelope.size - 1:
        return float(index)
    left, centre, right = float(envelope[index - 1]), float(envelope[index]), float(envelope[index + 1])
    denominator = left - 2.0 * centre + right
    if denominator == 0:
        return float(index)
    return index + float(np.clip(0.5 * (left - right) / denominator, -1.0, 1.0))


def _best_phase(envelope: np.ndarray, period: float) -> float:
    integer_period = max(1, int(round(period)))
    axis = np.arange(envelope.size)
    best_score, best_phase = -math.inf, 0.0
    for phase in range(integer_period):
        positions = np.arange(phase, envelope.size - 1, period)
        if positions.size == 0:
            continue
        score = float(np.interp(positions, axis, envelope).mean())
        if score > best_score:
            best_score, best_phase = score, float(phase)
    return best_phase


def _snap_beats(envelope: np.ndarray, phase: float, period: float) -> list[float]:
    """Sub-frame beat positions: local peak, refined by parabolic interpolation."""
    if period <= 0 or envelope.size == 0:
        return []
    window = max(1, int(round(period / 4)))
    positions: list[float] = []
    index = 0
    while True:
        expected = phase + index * period
        if expected >= envelope.size - 1:
            break
        centre = int(round(expected))
        start, end = max(0, centre - window), min(envelope.size, centre + window + 1)
        if start >= end:
            break
        peak = start + int(np.argmax(envelope[start:end]))
        refined = _parabolic_vertex(envelope, peak)
        # Only trust the local peak when it stays near the expected beat, otherwise
        # a single loud irrelevant transient would bend the grid.
        positions.append(refined if abs(refined - expected) <= window else expected)
        index += 1
    return positions


def _fit_grid(positions: list[float], fallback_period: float) -> tuple[float, float]:
    """Least-squares line through (beat index, position) -> (anchor, period).

    The grid OpenMix stores is linear (`BeatGrid = anchorSec + n * 60 / bpm`), so
    fitting a line removes the integer-frame quantisation that would otherwise
    drift a whole beat over a 3-minute track.
    """
    if len(positions) < 4:
        return (positions[0] if positions else 0.0), fallback_period
    axis = np.arange(len(positions), dtype=np.float64)
    slope, intercept = np.polyfit(axis, np.asarray(positions, dtype=np.float64), 1)
    period = float(slope)
    if period <= 0 or abs(period - fallback_period) / fallback_period > 0.25:
        return (positions[0] if positions else 0.0), fallback_period
    anchor = float(intercept)
    if anchor < 0:
        # Slide the fitted line forward to the first non-negative beat.
        anchor += period * math.ceil(-anchor / period)
    return anchor, period


def estimate_tempo(
    envelope: np.ndarray,
    *,
    sample_rate: int,
    hop: int,
    frame_size: int = 2048,
    beats_per_bar: int = 4,
) -> TempoResult:
    """Estimate BPM, the first beat time and the beat grid of one tempo."""
    hop_sec = hop / sample_rate
    centre_offset = frame_size / (2.0 * sample_rate)
    if envelope.size < 8:
        return TempoResult(bpm=0.0, anchor_sec=0.0, beats_per_bar=beats_per_bar, confidence=0.0)

    min_lag, max_lag = lag_bounds(hop_sec)
    max_lag = min(max_lag, envelope.size - 1)
    if max_lag <= min_lag:
        return TempoResult(bpm=0.0, anchor_sec=0.0, beats_per_bar=beats_per_bar, confidence=0.0)

    ac = autocorrelation(envelope - envelope.mean(), max_lag=max_lag)
    lag, _score, confidence = _best_lag(ac, min_lag, max_lag, hop_sec)
    if lag <= 0:
        return TempoResult(bpm=0.0, anchor_sec=0.0, beats_per_bar=beats_per_bar, confidence=0.0)

    phase = _best_phase(envelope, lag)
    positions = _snap_beats(envelope, phase, lag)
    anchor_frames, period_frames = _fit_grid(positions, lag)

    duration = envelope.size * hop_sec
    beat_times: list[float] = []
    index = 0
    while True:
        seconds = _frame_time(anchor_frames + index * period_frames, hop_sec, centre_offset)
        if seconds >= duration:
            break
        beat_times.append(round(seconds, 4))
        index += 1

    # Anchor on a downbeat so the grid the UI renders loops on whole bars.
    usable = (len(beat_times) // beats_per_bar) * beats_per_bar if beat_times else 0
    beat_times = beat_times[:usable]

    bpm = _bpm_for(period_frames, hop_sec)
    return TempoResult(
        bpm=bpm,
        anchor_sec=beat_times[0] if beat_times else 0.0,
        beats_per_bar=beats_per_bar,
        confidence=confidence,
        beat_times=beat_times,
    )
