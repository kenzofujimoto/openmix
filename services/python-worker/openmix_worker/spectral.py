"""Spectral primitives in pure numpy.

A short-frames STFT, a log-spectral flux onset envelope and a chroma vector.
These are the analysis building blocks; they deliberately avoid librosa/essentia
so the worker has no heavy or copyleft dependency for its baseline path.
"""

from __future__ import annotations

import numpy as np

# Semitone names in canonical sharp spelling, matching @openmix/core.
PITCH_CLASSES = ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"]


def stft_mag(signal: np.ndarray, frame_size: int = 2048, hop: int = 512) -> np.ndarray:
    """Magnitude STFT of shape (frames, bins)."""
    signal = np.asarray(signal, dtype=np.float32)
    if signal.size < frame_size:
        signal = np.pad(signal, (0, frame_size - signal.size))
    window = np.hanning(frame_size).astype(np.float32)
    start = np.arange(0, signal.size - frame_size + 1, hop)
    # (frames, frame_size) view built with as_strided to avoid copying the audio.
    strides = (signal.strides[0] * hop, signal.strides[0])
    frames = np.lib.stride_tricks.as_strided(
        signal,
        shape=(len(start), frame_size),
        strides=strides,
        writeable=False,
    )
    spectra = np.fft.rfft(frames * window, axis=1)
    return np.abs(spectra).astype(np.float32)


def onset_envelope(signal: np.ndarray, frame_size: int = 2048, hop: int = 512) -> np.ndarray:
    """Log-compressed half-wave-rectified spectral flux, one value per frame."""
    magnitudes = stft_mag(signal, frame_size=frame_size, hop=hop)
    compressed = np.log1p(magnitudes)
    flux = np.diff(compressed, axis=0, prepend=compressed[:1])
    flux = np.clip(flux, 0.0, None)
    envelope = flux.sum(axis=1)
    peak = envelope.max()
    if peak > 0:
        envelope = envelope / peak
    return envelope.astype(np.float32)


def chroma(signal: np.ndarray, sample_rate: int, frame_size: int = 4096, hop: int = 1024) -> np.ndarray:
    """Average pitch-class energy, normalised to sum 1.

    Bins below 60 Hz and above 2 kHz are dropped: sub-bass rumble and cymbal
    hiss carry no harmonic information and dominate the raw spectrum.
    """
    magnitudes = stft_mag(signal, frame_size=frame_size, hop=hop)
    freqs = np.fft.rfftfreq(frame_size, d=1.0 / sample_rate)
    usable = (freqs >= 60.0) & (freqs <= 2000.0)
    if not np.any(usable):
        return np.full(12, 1.0 / 12.0, dtype=np.float32)
    # bin -> pitch class (MIDI = 69 + 12*log2(f/440), rounded to the nearest cent)
    midi = np.rint(69.0 + 12.0 * np.log2(np.maximum(freqs[usable], 1e-6) / 440.0)).astype(np.int32)
    pitch_class = np.mod(midi, 12)
    energy = (magnitudes[:, usable] ** 2).sum(axis=0)
    vector = np.bincount(pitch_class, weights=energy, minlength=12).astype(np.float32)
    vector = np.log1p(vector)
    total = vector.sum()
    if total <= 0:
        return np.full(12, 1.0 / 12.0, dtype=np.float32)
    return vector / total
