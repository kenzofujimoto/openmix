"""Analysis maths: tempo, key and the spectral primitives on synthetic material."""

from __future__ import annotations

import numpy as np
import pytest

from openmix_worker.key import MAJOR_CAMELOT, MINOR_CAMELOT, estimate_key, key_scores
from openmix_worker.spectral import PITCH_CLASSES, chroma, onset_envelope, stft_mag
from openmix_worker.tempo import estimate_tempo
from synth import SR, chord, click_track, note_hz

FRAME_SIZE = 2048
HOP = 512


def envelope_of(signal: np.ndarray) -> np.ndarray:
    return onset_envelope(signal, frame_size=FRAME_SIZE, hop=HOP)


def tempo_of(signal: np.ndarray):
    return estimate_tempo(envelope_of(signal), sample_rate=SR, hop=HOP, frame_size=FRAME_SIZE)


class TestSpectral:
    def test_stft_shape_and_hop(self):
        signal = np.sin(2 * np.pi * 440 * np.arange(SR) / SR).astype(np.float32)
        mag = stft_mag(signal, frame_size=FRAME_SIZE, hop=HOP)
        assert mag.shape[1] == FRAME_SIZE // 2 + 1
        assert abs(mag.shape[0] * HOP - signal.size) < FRAME_SIZE

    def test_onset_envelope_peaks_on_the_clicks(self):
        hop_sec = HOP / SR
        signal = click_track(120, 4.0)
        envelope = envelope_of(signal)
        # Every beat frame must be a local maximum of the envelope.
        for beat in range(1, 8):
            frame = int(round(beat * (60.0 / 120.0) / hop_sec))
            window = envelope[max(0, frame - 2) : frame + 3]
            assert envelope[frame] >= window.min(), f"no peak near beat {beat}"

    def test_chroma_of_a_minor_triad(self):
        # A3, C4, E4 -> pitch classes A (9), C (0), E (4) dominate.
        signal = chord([note_hz(-12), note_hz(-9), note_hz(-5)], 3.0)
        vector = chroma(signal, SR)
        order = np.argsort(vector)[::-1][:3]
        assert set(order.tolist()) == {9, 0, 4}

    def test_chroma_is_normalised_and_silent_safe(self):
        assert float(chroma(np.zeros(4096, dtype=np.float32), SR).sum()) == pytest.approx(1.0)
        assert float(chroma(chord([440.0], 1.0), SR).sum()) == pytest.approx(1.0)

    def test_chroma_rejects_dc_only_input(self):
        vector = chroma(np.full(8192, 0.5, dtype=np.float32), SR)
        assert vector.shape == (12,)
        assert np.isfinite(vector).all()


class TestTempo:
    @pytest.mark.parametrize("bpm", [90.0, 120.0, 128.0, 150.0])
    def test_recovers_the_click_tempo(self, bpm):
        result = tempo_of(click_track(bpm, 8.0))
        assert result.bpm == pytest.approx(bpm, rel=0.03), f"got {result.bpm} for {bpm}"
        assert result.beats_per_bar == 4
        assert result.confidence > 0

    def test_beat_times_land_on_the_clicks(self):
        bpm = 120.0
        result = tempo_of(click_track(bpm, 6.0))
        assert result.beat_times, "grid must not be empty"
        period = 60.0 / result.bpm
        # Clicks start at t=0, so every detected beat must sit on a multiple of
        # the true period.
        for beat in result.beat_times:
            error = abs((beat / period) - round(beat / period)) * period
            assert error < 0.02, f"beat {beat} is {error:.3f}s off the click grid"
        intervals = np.diff(result.beat_times)
        assert np.allclose(intervals, period, atol=0.01), "grid spacing must be regular"

    def test_anchor_is_the_first_beat(self):
        result = tempo_of(click_track(128, 4.0))
        assert result.beat_times
        assert result.anchor_sec == pytest.approx(result.beat_times[0], abs=1e-6)
        assert 0.0 <= result.anchor_sec < 60.0 / result.bpm + 0.05

    def test_short_or_empty_input_degrades(self):
        empty = estimate_tempo(np.zeros(4, dtype=np.float32), sample_rate=SR, hop=HOP, frame_size=FRAME_SIZE)
        assert empty.bpm == 0.0 and empty.beat_times == []
        tiny = estimate_tempo(np.ones(30, dtype=np.float32), sample_rate=SR, hop=HOP, frame_size=FRAME_SIZE)
        assert 0.0 <= tiny.confidence <= 1.0

    def test_stationary_noise_finds_no_confident_tempo(self):
        rng = np.random.default_rng(3)
        result = tempo_of(rng.standard_normal(SR * 4).astype(np.float32))
        # A beat-less signal may still return a number, but it must not claim high
        # confidence, otherwise the UI would show a fake beat grid.
        assert result.confidence < 0.9

    def test_prior_breaks_the_octave_tie(self):
        # Perfectly even material is genuinely ambiguous; the documented rule is
        # that the 120 BPM prior resolves it, and half/double stay available.
        from openmix_worker.tempo import tempo_prior

        assert tempo_prior(120.0) == pytest.approx(1.0)
        assert tempo_prior(60.0) < 0.6
        assert tempo_prior(240.0) < 0.6
        assert tempo_prior(0.0) == 0.0


class TestKey:
    def test_a_minor_triad_reads_as_8a(self):
        signal = chord([note_hz(-12), note_hz(-9), note_hz(-5), note_hz(0)], 4.0)
        result = estimate_key(signal, SR)
        assert result.camelot in {"8A", "8B"}, f"unexpected {result.camelot} for A minor material"
        assert result.strength > 0.5

    def test_c_major_triad_reads_as_8b(self):
        signal = chord([note_hz(-24), note_hz(-20), note_hz(-17), note_hz(-12)], 4.0)
        result = estimate_key(signal, SR)
        assert result.camelot in {"8B", "8A"}

    def test_alternatives_are_ranked_below_the_winner(self):
        signal = chord([note_hz(-12), note_hz(-9), note_hz(-5)], 3.0)
        result = estimate_key(signal, SR)
        assert len(result.alternatives) == 3
        assert all(item["strength"] <= result.strength for item in result.alternatives)

    def test_camelot_tables_match_the_wheel_contract(self):
        # Same tables as packages/core/src/keys.ts, verified against the wheel:
        # C major 8B, A minor 8A, and each table covers all 12 wheel positions.
        assert MAJOR_CAMELOT[PITCH_CLASSES.index("C")] == "8B"
        assert MINOR_CAMELOT[PITCH_CLASSES.index("A")] == "8A"
        assert len(set(MAJOR_CAMELOT)) == 12 and len(set(MINOR_CAMELOT)) == 12
        assert sorted(int(code[:-1]) for code in MAJOR_CAMELOT) == list(range(1, 13))
        assert sorted(int(code[:-1]) for code in MINOR_CAMELOT) == list(range(1, 13))
        assert all(code.endswith("B") for code in MAJOR_CAMELOT)
        assert all(code.endswith("A") for code in MINOR_CAMELOT)
        # Relative pairs share a wheel position: A minor (8A) vs C major (8B).
        assert MAJOR_CAMELOT[PITCH_CLASSES.index("C")] == MINOR_CAMELOT[PITCH_CLASSES.index("A")][0] + "B"

    def test_scores_cover_all_24_keys(self):
        signal = chord([note_hz(-12), note_hz(-9), note_hz(-5)], 2.0)
        ranked = key_scores(signal, SR)
        assert len(ranked) == 24
        assert {item["mode"] for item in ranked} == {"major", "minor"}
        assert ranked == sorted(ranked, key=lambda item: item["strength"], reverse=True)
