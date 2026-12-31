"""Stem separation backends, imported lazily.

Heavy ML packages (torch, torchaudio, demucs) are optional. This module reports
what is actually importable so `/capabilities` and the pipeline can degrade to
"no stems" instead of crashing the worker at import time. Nothing here is needed
to play a track.
"""

from __future__ import annotations

import importlib
import importlib.util
import shutil
from dataclasses import dataclass
from pathlib import Path

STEM_NAMES = ("vocals", "drums", "bass", "other")
DEFAULT_MODEL = "htdemucs"


@dataclass(frozen=True)
class BackendStatus:
    name: str
    available: bool
    device: str | None
    reason: str | None = None


def _module_present(name: str) -> bool:
    try:
        return importlib.util.find_spec(name) is not None
    except (ImportError, ValueError):  # pragma: no cover - broken installs
        return False


def cuda_available() -> bool:
    if not _module_present("torch"):
        return False
    try:
        torch = importlib.import_module("torch")
        return bool(torch.cuda.is_available())
    except Exception:  # pragma: no cover - torch present but unusable
        return False


def capabilities() -> dict:
    """Machine-readable feature flags for the pipeline and the UI."""
    torch_present = _module_present("torch")
    demucs_present = _module_present("demucs")
    device = "cuda" if cuda_available() else ("cpu" if torch_present else None)
    reasons = []
    if not torch_present:
        reasons.append("torch not installed")
    if not demucs_present:
        reasons.append("demucs not installed")
    return {
        "ffmpeg": shutil.which("ffmpeg") is not None,
        "ffprobe": shutil.which("ffprobe") is not None,
        "numpy": _module_present("numpy"),
        "torch": torch_present,
        "demucs": demucs_present,
        "device": device,
        "stems": demucs_present and torch_present,
        # Streaming separation needs the exported ONNX model; tracked separately.
        "realtime": False,
        "reasons": reasons,
    }


def separate(path: str | Path, out_dir: str | Path, *, model: str = DEFAULT_MODEL, vocal_only: bool = False) -> dict:
    """Separate one file with Demucs and return the written stem paths.

    `vocal_only` uses Demucs two-stems mode (vocals + no_vocals), which is the
    fast path for acapella work. Raises RuntimeError when the backend is missing:
    the caller treats that as "stems unavailable", never as a playback error.
    """
    status = capabilities()
    if not status["stems"]:
        raise RuntimeError("stem separation unavailable: " + ", ".join(status["reasons"]))

    from demucs.pretrained import get_model  # noqa: PLC0415 - lazy import on purpose
    from demucs.separate import main as demucs_main  # noqa: PLC0415

    source = Path(path).expanduser().resolve()
    destination = Path(out_dir).expanduser().resolve()
    if not source.exists():
        raise FileNotFoundError(f"no such file: {source}")
    destination.mkdir(parents=True, exist_ok=True)

    # Demucs two-stems mode is a FLAG on the same model (there is no
    # "htdemucs_2" checkpoint); the split still writes vocals/no_vocals.
    name = model
    # get_model caches the checkpoint under ~/.cache/torch/hub.
    get_model(name)

    args = ["-n", name]
    if vocal_only:
        args += ["--two-stems", "vocals"]
    args += ["-o", str(destination), "--flac", str(source)]
    demucs_main(args)

    track_dir = destination / name / source.stem
    wanted = ["vocals", "no_vocals"] if vocal_only else list(STEM_NAMES)
    stems = {stem: str(found) for stem in wanted if (found := track_dir / f"{stem}.flac").exists()}
    if not stems:
        raise RuntimeError(f"demucs produced no stems under {track_dir}")
    return {"model": name, "device": status["device"], "stems": stems}
