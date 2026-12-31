"""Audio decode through ffmpeg.

Using the ffmpeg binary instead of soundfile/librosa/torchaudio keeps the worker
runnable on a bare machine (ffmpeg is already required for loudnorm) and gives us
one decode path for every container a source can hand us.
"""

from __future__ import annotations

import shutil
import subprocess
from dataclasses import dataclass

import numpy as np

DEFAULT_SAMPLE_RATE = 44_100


class DecodeError(RuntimeError):
    """Raised when ffmpeg is missing or refuses the file."""


@dataclass(frozen=True)
class Audio:
    samples: np.ndarray  # shape (channels, frames), float32 in [-1, 1]
    sample_rate: int

    @property
    def duration_sec(self) -> float:
        return self.samples.shape[1] / self.sample_rate

    @property
    def frames(self) -> int:
        return self.samples.shape[1]


def ffmpeg_binary() -> str:
    path = shutil.which("ffmpeg")
    if not path:
        raise DecodeError("ffmpeg not found on PATH; install it or set it in the app settings")
    return path


def decode(path: str, *, sample_rate: int = DEFAULT_SAMPLE_RATE, channels: int = 2) -> Audio:
    """Decode any file ffmpeg understands into float32 PCM."""
    if channels not in (1, 2):
        raise ValueError("channels must be 1 or 2")
    cmd = [
        ffmpeg_binary(),
        "-v",
        "error",
        "-nostdin",
        "-i",
        path,
        "-f",
        "f32le",
        "-acodec",
        "pcm_f32le",
        "-ac",
        str(channels),
        "-ar",
        str(sample_rate),
        "-",
    ]
    try:
        proc = subprocess.run(cmd, capture_output=True, check=False)
    except OSError as error:  # pragma: no cover - depends on the OS
        raise DecodeError(f"could not run ffmpeg: {error}") from error
    if proc.returncode != 0 or not proc.stdout:
        detail = proc.stderr.decode("utf-8", "replace").strip() or "no output"
        raise DecodeError(f"ffmpeg failed to decode {path}: {detail}")

    flat = np.frombuffer(proc.stdout, dtype=np.float32)
    if channels == 1:
        samples = flat.reshape(1, -1)
    else:
        # ffmpeg interleaves L R L R ...
        samples = flat.reshape(-1, 2).T.copy()
    return Audio(samples=samples, sample_rate=sample_rate)


def mono(audio: Audio) -> np.ndarray:
    """Average channels; a mono file passes straight through."""
    if audio.samples.shape[0] == 1:
        return audio.samples[0]
    return audio.samples.mean(axis=0)
