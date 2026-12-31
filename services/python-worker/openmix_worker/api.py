"""FastAPI surface of the analysis worker.

Binds to 127.0.0.1 only (see __main__.py). The Node pipeline owns downloads, the
queue and the cache; this service is stateless per request, which keeps a crash
from corrupting the library.
"""

from __future__ import annotations

import time
from pathlib import Path

from fastapi import FastAPI, HTTPException
from pydantic import BaseModel, Field

from . import __version__, ANALYSIS_VERSION
from .audio import DecodeError, decode, mono
from .key import estimate_key
from .spectral import onset_envelope
from .stems import capabilities as stem_capabilities
from .stems import separate as separate_stems
from .tempo import estimate_tempo

FRAME_SIZE = 2048
HOP = 512

app = FastAPI(title="OpenMix analysis worker", version=__version__)


class AnalyzeRequest(BaseModel):
    path: str = Field(min_length=1)
    sampleRate: int = Field(default=44_100, ge=8_000, le=192_000)
    maxDurationSec: float = Field(default=120.0, gt=0, le=600)


class AnalyzeResponse(BaseModel):
    durationSec: float
    sampleRate: int
    bpm: float
    anchorSec: float
    beatsPerBar: int
    tempoConfidence: float
    beatTimes: list[float]
    key: dict
    stems: dict
    analysisVersion: str
    elapsedMs: int


class SeparateRequest(BaseModel):
    path: str = Field(min_length=1)
    outDir: str = Field(min_length=1)
    model: str = "htdemucs"
    vocalOnly: bool = False


@app.get("/healthz")
def healthz() -> dict:
    return {"status": "ok", "version": __version__, "analysisVersion": ANALYSIS_VERSION}


@app.get("/capabilities")
def get_capabilities() -> dict:
    return stem_capabilities()


@app.post("/analyze", response_model=AnalyzeResponse)
def analyze(request: AnalyzeRequest) -> AnalyzeResponse:
    started = time.perf_counter()
    source = Path(request.path).expanduser()
    if not source.exists():
        raise HTTPException(status_code=404, detail=f"file not found: {source}")

    try:
        audio = decode(str(source), sample_rate=request.sampleRate, channels=2)
    except DecodeError as error:
        raise HTTPException(status_code=422, detail=str(error)) from error

    limit = int(request.maxDurationSec * audio.sample_rate)
    signal = mono(audio)
    if signal.size > limit:
        signal = signal[:limit]

    envelope = onset_envelope(signal, frame_size=FRAME_SIZE, hop=HOP)
    tempo = estimate_tempo(envelope, sample_rate=audio.sample_rate, hop=HOP, frame_size=FRAME_SIZE)
    key = estimate_key(signal, audio.sample_rate)
    stems = stem_capabilities()

    return AnalyzeResponse(
        durationSec=round(signal.size / audio.sample_rate, 3),
        sampleRate=audio.sample_rate,
        bpm=tempo.bpm,
        anchorSec=tempo.anchor_sec,
        beatsPerBar=tempo.beats_per_bar,
        tempoConfidence=tempo.confidence,
        beatTimes=tempo.beat_times,
        key=key.to_dict(),
        stems=stems,
        analysisVersion=ANALYSIS_VERSION,
        elapsedMs=int((time.perf_counter() - started) * 1000),
    )


@app.post("/separate")
def separate(request: SeparateRequest) -> dict:
    try:
        return separate_stems(
            request.path,
            request.outDir,
            model=request.model,
            vocal_only=request.vocalOnly,
        )
    except RuntimeError as error:
        # 503: the pipeline marks the job skipped and playback continues.
        raise HTTPException(status_code=503, detail=str(error)) from error
    except FileNotFoundError as error:
        raise HTTPException(status_code=404, detail=str(error)) from error
