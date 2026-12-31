"""End-to-end: start the real ASGI app on a loopback port and call it over HTTP.

Uses stdlib urllib so the test needs no extra dependency. This is the proof the
JSON contract (and therefore `@openmix/analysis-worker`) matches the worker, not a
mocked one.
"""

from __future__ import annotations

import json
import socket
import threading
import urllib.error
import urllib.request

import numpy as np
import pytest
import uvicorn

from openmix_worker.api import app
from synth import SR, chord, click_track, write_wav


def _free_port() -> int:
    with socket.socket() as sock:
        sock.bind(("127.0.0.1", 0))
        return sock.getsockname()[1]


class _Server:
    def __init__(self, port: int) -> None:
        self.config = uvicorn.Config(app, host="127.0.0.1", port=port, log_level="error", lifespan="on")
        self.server = uvicorn.Server(self.config)
        self.thread = threading.Thread(target=self.server.run, daemon=True)
        self.base = f"http://127.0.0.1:{port}"

    def __enter__(self) -> "_Server":
        self.thread.start()
        deadline = 200
        while not self.server.started and deadline > 0:
            threading.Event().wait(0.05)
            deadline -= 1
        if not self.server.started:
            raise RuntimeError("analysis worker did not start")
        return self

    def __exit__(self, *_exc_info) -> None:
        self.server.should_exit = True
        self.thread.join(timeout=10)

    def get(self, path: str) -> dict:
        with urllib.request.urlopen(f"{self.base}{path}", timeout=20) as response:
            return json.loads(response.read())

    def post(self, path: str, payload: dict) -> dict:
        request = urllib.request.Request(
            f"{self.base}{path}",
            data=json.dumps(payload).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        with urllib.request.urlopen(request, timeout=60) as response:
            return json.loads(response.read())

    def post_error(self, path: str, payload: dict) -> tuple[int, dict]:
        request = urllib.request.Request(
            f"{self.base}{path}",
            data=json.dumps(payload).encode(),
            headers={"content-type": "application/json"},
            method="POST",
        )
        try:
            with urllib.request.urlopen(request, timeout=60) as response:
                return response.status, json.loads(response.read())
        except urllib.error.HTTPError as error:
            body = error.read().decode("utf-8", "replace")
            return error.code, json.loads(body) if body else {}


@pytest.fixture(scope="module")
def service() -> _Server:
    with _Server(_free_port()) as running:
        yield running


class TestServiceOverHttp:
    def test_health_and_capabilities(self, service: _Server):
        assert service.get("/healthz")["status"] == "ok"
        caps = service.get("/capabilities")
        assert caps["numpy"] is True and caps["ffmpeg"] is True

    def test_analyze_round_trip(self, service: _Server, tmp_path):
        signal = (click_track(128, 6.0) + chord([220.0, 261.626, 329.628], 6.0, amplitude=0.05)).astype(np.float32)
        path = write_wav(tmp_path / "live.wav", signal)
        body = service.post("/analyze", {"path": str(path), "sampleRate": SR, "maxDurationSec": 30})
        assert body["bpm"] == pytest.approx(128.0, rel=0.04)
        assert body["beatsPerBar"] == 4
        assert body["beatTimes"], "the grid must come back"
        assert body["key"]["camelot"]
        assert "stems" in body and "analysisVersion" in body

    def test_analyze_unknown_path_is_404(self, service: _Server, tmp_path):
        status, body = service.post_error("/analyze", {"path": str(tmp_path / "ghost.wav")})
        assert status == 404
        assert "not found" in body["detail"]

    def test_analyze_rejects_bad_request_shape(self, service: _Server):
        # Pydantic validation must answer 422, not 500.
        status, _body = service.post_error("/analyze", {"sampleRate": 44100})
        assert status == 422

    def test_separate_degrades_with_503_when_no_model(self, service: _Server, tmp_path):
        caps = service.get("/capabilities")
        if caps["stems"]:
            pytest.skip("demucs is installed on this machine")
        path = write_wav(tmp_path / "song.wav", chord([220.0], 1.0))
        status, body = service.post_error("/separate", {"path": str(path), "outDir": str(tmp_path / "out")})
        assert status == 503
        assert "stem separation unavailable" in body["detail"]
