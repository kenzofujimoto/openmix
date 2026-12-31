"""Synthetic signals and small helpers for the worker tests.

Everything is generated in-process, so the tests need no sample audio, no network
and no trained model.
"""

from __future__ import annotations

import wave
from pathlib import Path

import numpy as np

SR = 22_050
A4 = 440.0


def note_hz(semitones_from_a4: float) -> float:
    """Equal temperament: 0 = A4, +3 = C5, -12 = A3."""
    return A4 * 2.0 ** (semitones_from_a4 / 12.0)


def tone(freq: float, seconds: float, *, sr: int = SR, amplitude: float = 0.3) -> np.ndarray:
    t = np.arange(int(seconds * sr)) / sr
    return (amplitude * np.sin(2 * np.pi * freq * t)).astype(np.float32)


def chord(freqs: list[float], seconds: float, *, sr: int = SR, amplitude: float = 0.16) -> np.ndarray:
    """Sustained triad with a second harmonic on each note for a real chroma tilt."""
    t = np.arange(int(seconds * sr)) / sr
    out = np.zeros_like(t)
    for freq in freqs:
        out += np.sin(2 * np.pi * freq * t)
        out += 0.3 * np.sin(2 * np.pi * freq * 2 * t)
    peak = np.max(np.abs(out)) or 1.0
    return (amplitude * out / peak).astype(np.float32)


def click_track(bpm: float, seconds: float, *, sr: int = SR, strength: float = 0.6) -> np.ndarray:
    """A short filtered-noise burst on every beat, plus a soft bed."""
    out = np.zeros(int(seconds * sr), dtype=np.float32)
    rng = np.random.default_rng(7)
    period = 60.0 / bpm
    width = max(8, int(0.012 * sr))
    position = 0.0
    while int(position * sr) + width < out.size:
        start = int(position * sr)
        burst = rng.standard_normal(width).astype(np.float32) * np.hanning(width)
        out[start : start + width] += strength * burst
        position += period
    out += 0.01 * rng.standard_normal(out.size).astype(np.float32)
    return out.astype(np.float32)


def write_wav(path: Path, samples: np.ndarray, *, sr: int = SR) -> Path:
    """16-bit PCM mono WAV through the stdlib, so tests do not need soundfile."""
    clipped = np.clip(samples, -1.0, 1.0)
    pcm = (clipped * 32767.0).astype("<i2")
    with wave.open(str(path), "wb") as handle:
        handle.setnchannels(1)
        handle.setsampwidth(2)
        handle.setframerate(sr)
        handle.writeframes(pcm.tobytes())
    return path
