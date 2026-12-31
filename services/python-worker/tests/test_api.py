"""HTTP layer: request validation, degradation paths and the analysis round trip.

The endpoint functions are called directly (no socket), which is the same code
path FastAPI runs; `test_end_to_end_service.py` below covers the real server.
"""

from __future__ import annotations

import numpy as np
import pytest
from fastapi import HTTPException

from openmix_worker.api import AnalyzeRequest, SeparateRequest, analyze, get_capabilities, healthz, separate
from openmix_worker.audio import DecodeError, decode, ffmpeg_binary, mono
from synth import SR, chord, click_track, write_wav


class TestCapabilities:
    def test_healthz_shape(self):
        body = healthz()
        assert body["status"] == "ok"
        assert set(body) == {"status", "version", "analysisVersion"}

    def test_reports_the_real_machine_state(self):
        caps = get_capabilities()
        assert caps["numpy"] is True
        assert caps["ffmpeg"] is True
        # stems must be a boolean the pipeline can branch on, never unknown.
        assert isinstance(caps["stems"], bool)
        assert caps["device"] in ("cuda", "cpu", None)
        if not caps["stems"]:
            assert caps["reasons"], "an unavailable stem tier has to say why"


class TestDecode:
    def test_finds_the_binary(self):
        assert ffmpeg_binary()

    def test_decodes_a_stdlib_wav(self, tmp_path):
        path = write_wav(tmp_path / "tone.wav", chord([220.0, 261.626, 329.628], 1.5))
        audio = decode(str(path), sample_rate=SR, channels=2)
        assert audio.samples.shape[0] == 2
        assert audio.sample_rate == SR
        assert audio.duration_sec == pytest.approx(1.5, abs=0.05)
        # Stereo decode duplicates the mono source.
        assert np.allclose(audio.samples[0], audio.samples[1], atol=1e-3)

    def test_mono_downmix_and_channel_guard(self, tmp_path):
        path = write_wav(tmp_path / "clicks.wav", click_track(120, 1.0))
        audio = decode(str(path), sample_rate=SR, channels=1)
        assert mono(audio).shape == audio.samples[0].shape
        assert audio.samples.shape[0] == 1
        with pytest.raises(ValueError):
            decode(str(path), channels=5)

    def test_missing_file_raises_decode_error(self, tmp_path):
        with pytest.raises(DecodeError):
            decode(str(tmp_path / "nope.wav"))

    def test_garbage_file_raises_decode_error(self, tmp_path):
        bad = tmp_path / "not-audio.bin"
        bad.write_bytes(b"definitely not audio")
        with pytest.raises(DecodeError):
            decode(str(bad))


class TestAnalyzeEndpoint:
    def test_analyzes_a_generated_track(self, tmp_path):
        signal = click_track(128, 6.0) + chord([220.0, 261.626, 329.628], 6.0, amplitude=0.05)
        path = write_wav(tmp_path / "set.wav", signal.astype(np.float32))
        result = analyze(AnalyzeRequest(path=str(path), sampleRate=SR))
        assert result.durationSec == pytest.approx(6.0, abs=0.2)
        assert result.bpm == pytest.approx(128.0, rel=0.04)
        assert result.beatsPerBar == 4
        assert result.beatTimes and len(result.beatTimes) % 4 == 0
        assert result.key["camelot"]
        assert 0.0 <= result.tempoConfidence <= 1.0
        assert result.analysisVersion
        assert result.elapsedMs >= 0

    def test_missing_file_is_404(self, tmp_path):
        with pytest.raises(HTTPException) as raised:
            analyze(AnalyzeRequest(path=str(tmp_path / "ghost.wav")))
        assert raised.value.status_code == 404

    def test_undecodable_file_is_422(self, tmp_path):
        bad = tmp_path / "broken.wav"
        bad.write_bytes(b"RIFF\x00\x00\x00\x00not actually audio")
        with pytest.raises(HTTPException) as raised:
            analyze(AnalyzeRequest(path=str(bad)))
        assert raised.value.status_code == 422

    def test_short_clip_still_responds(self, tmp_path):
        path = write_wav(tmp_path / "tiny.wav", click_track(120, 0.2))
        result = analyze(AnalyzeRequest(path=str(path), maxDurationSec=1.0))
        assert result.durationSec <= 1.0


class TestSeparateEndpoint:
    def test_reports_unavailable_instead_of_crashing(self, tmp_path):
        caps = get_capabilities()
        if caps["stems"]:
            pytest.skip("demucs is installed on this machine; degradation not exercised")
        path = write_wav(tmp_path / "song.wav", chord([220.0], 1.0))
        with pytest.raises(HTTPException) as raised:
            separate(SeparateRequest(path=str(path), outDir=str(tmp_path / "out")))
        assert raised.value.status_code == 503
        assert "stem separation unavailable" in str(raised.value.detail)

    def test_rejects_missing_input_before_touching_the_model(self, tmp_path):
        caps = get_capabilities()
        if caps["stems"]:
            pytest.skip("demucs is installed on this machine")
        with pytest.raises(HTTPException) as raised:
            separate(SeparateRequest(path=str(tmp_path / "ghost.wav"), outDir=str(tmp_path / "out")))
        assert raised.value.status_code == 503
