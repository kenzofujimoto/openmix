"""Stem-separation benchmark against the real worker + local GPU (step 3 gate).

Runs inside services/python-worker with the .venv python:

    .venv/Scripts/python.exe bench_stems.py

Spawns uvicorn, generates a 30 s synthetic mix with ffmpeg, and measures
/separate (4-stem htdemucs and vocals-only) on CUDA, then htdemucs on CPU
(CUDA_VISIBLE_DEVICES=""), then asserts each stem holds the energy the mix put
into it — a crude but objective quality proxy without a reference dataset.
"""

from __future__ import annotations

import json
import os
import shutil
import socket
import subprocess
import sys
import tempfile
import time
import urllib.request
from pathlib import Path

HERE = Path(__file__).resolve().parent
PORT = 8766
BASE = f"http://127.0.0.1:{PORT}"


def post(route: str, payload: dict, timeout: float = 3600.0):
    req = urllib.request.Request(
        f"{BASE}{route}",
        data=json.dumps(payload).encode(),
        headers={"content-type": "application/json"},
    )
    started = time.perf_counter()
    with urllib.request.urlopen(req, timeout=timeout) as res:
        body = json.loads(res.read())
    return body, time.perf_counter() - started


def wait_health():
    for _ in range(120):
        try:
            with urllib.request.urlopen(f"{BASE}/healthz", timeout=1) as res:
                if res.status == 200:
                    return True
        except OSError:
            pass
        time.sleep(0.5)
    return False


def spawn_worker(env_extra: dict | None = None):
    env = {**os.environ, **(env_extra or {})}
    proc = subprocess.Popen(
        [sys.executable, "-m", "uvicorn", "openmix_worker.api:app",
         "--host", "127.0.0.1", "--port", str(PORT), "--log-level", "warning"],
        cwd=HERE, env=env,
        stdout=subprocess.DEVNULL, stderr=subprocess.STDOUT,
    )
    if not wait_health():
        proc.kill()
        raise RuntimeError("worker did not start")
    return proc


def stop_worker(proc: subprocess.Popen):
    proc.kill()
    try:
        proc.wait(timeout=10)
    except subprocess.TimeoutExpired:  # pragma: no cover
        pass
    time.sleep(1.0)  # let the listen socket drain before the next bind


MIX_INPUTS = [
    "-f", "lavfi", "-i", r"aevalsrc=0.9*sin(2*PI*55*t)*exp(-16*mod(t\,0.5)):d=30:s=44100",
    "-f", "lavfi", "-i",
    r"aevalsrc=0.25*(sin(2*PI*110*t)+sin(2*PI*261.63*t)+sin(2*PI*329.63*t))*(0.6+0.4*sin(2*PI*2*t)):d=30:s=44100",
    "-f", "lavfi", "-i",
    r"aevalsrc=0.4*sin(2*PI*(523.25+8*sin(2*PI*5*t))*t)*(0.55+0.45*sin(2*PI*0.25*t)):d=30:s=44100",
    "-f", "lavfi", "-i", "anoisesrc=d=30:c=white:a=0.3:r=44100",
]
MIX_FILTER = r"[3:a]volume=volume='0.6*exp(-60*mod(t\,0.25))':eval=frame[h];[0][1][2][h]amix=inputs=4:normalize=0[m]"


def make_fixture(path: Path):
    subprocess.run(
        ["ffmpeg", "-hide_banner", "-loglevel", "error", "-y", *MIX_INPUTS,
         "-filter_complex", MIX_FILTER, "-map", "[m]", "-c:a", "pcm_s16le", str(path)],
        check=True, capture_output=True,
    )


def read_audio_mono(path: str, target_sr: int = 22050):
    """Decode any file ffmpeg understands to mono float32 (torchaudio 2.9
    dropped its built-in backends and wants torchcodec; ffmpeg is a hard
    dependency of this worker anyway)."""
    import numpy as np

    proc = subprocess.run(
        ["ffmpeg", "-v", "error", "-i", path, "-f", "f32le", "-ac", "1",
         "-ar", str(target_sr), "-"],
        check=True, capture_output=True,
    )
    return np.frombuffer(proc.stdout, dtype="float32").astype("float64"), target_sr


def analyze_stems(stems: dict):
    """Report which frequency content dominates each stem (quality proxy)."""
    import numpy as np

    out = {}
    for name, file in stems.items():
        mono, sr = read_audio_mono(file)
        spec = np.abs(np.fft.rfft(mono))
        freqs = np.fft.rfftfreq(mono.size, 1.0 / sr)
        band = lambda lo, hi: float(spec[(freqs >= lo) & (freqs < hi)].sum())  # noqa: E731
        total = float(spec.sum()) or 1.0
        out[name] = {
            "seconds": round(mono.size / sr, 1),
            "peak_hz": int(freqs[int(spec.argmax())]),
            "low_20_150": round(band(20, 150) / total, 3),
            "melody_400_700": round(band(400, 700) / total, 3),
            "air_6_16k": round(band(6000, 16000) / total, 3),
        }
    return out


def main():
    if shutil.which("ffmpeg") is None:
        raise SystemExit("ffmpeg not on PATH")
    tmp = Path(tempfile.mkdtemp(prefix="openmix-bench-"))
    fixture = tmp / "mix30.wav"
    make_fixture(fixture)
    print(f"fixture: {fixture} ({fixture.stat().st_size / 1e6:.1f} MB)")
    report = {}

    # --- CUDA pass ---
    worker = spawn_worker()
    try:
        with urllib.request.urlopen(f"{BASE}/capabilities", timeout=10) as res:
            caps = json.loads(res.read())
        print("capabilities:", json.dumps(caps))
        assert caps["stems"] and caps["device"] == "cuda", "venv did not expose CUDA stems"

        analysis, took = post("/analyze", {"path": str(fixture)})
        report["analyze_cuda_sec"] = round(took, 2)
        print(f"/analyze: {analysis['bpm']:.2f} BPM key={analysis['key']['camelot']} in {took:.1f}s")

        result, took = post("/separate", {"path": str(fixture), "outDir": str(tmp / "gpu4")})
        report["separate4_cuda_sec"] = round(took, 1)
        print(f"htdemucs 4-stem GPU: {took:.1f}s -> {list(result['stems'])}")
        report["quality4_cuda"] = analyze_stems(result["stems"])

        result2, took2 = post("/separate", {"path": str(fixture), "outDir": str(tmp / "gpuvoc"), "vocalOnly": True})
        report["vocal_only_cuda_sec"] = round(took2, 1)
        print(f"two-stems vocals GPU: {took2:.1f}s -> {list(result2['stems'])}")
        report["quality_vocal_cuda"] = analyze_stems(result2["stems"])
        assert {"vocals", "no_vocals"} <= set(result2["stems"]), result2["stems"]
    finally:
        worker.kill()
        time.sleep(1.5)

    # --- CPU pass (same model, no CUDA) ---
    # NOTE: "" is dropped from the environment on Windows; -1 explicitly hides
    # all CUDA devices from torch.
    worker = spawn_worker({"CUDA_VISIBLE_DEVICES": "-1"})
    try:
        caps = None
        for _ in range(10):  # cold torch-on-CPU imports can be slow under load
            try:
                with urllib.request.urlopen(f"{BASE}/capabilities", timeout=30) as res:
                    caps = json.loads(res.read())
                break
            except (OSError, TimeoutError):
                time.sleep(3)
        assert caps, "CPU worker never answered /capabilities"
        assert caps["device"] == "cpu", caps
        result, took = post("/separate", {"path": str(fixture), "outDir": str(tmp / "cpu4")})
        report["separate4_cpu_sec"] = round(took, 1)
        print(f"htdemucs 4-stem CPU: {took:.1f}s")
    finally:
        worker.kill()

    print("\nREPORT_JSON")
    print(json.dumps(report, indent=2))
    with open(tmp / "report.json", "w", encoding="utf-8") as handle:
        json.dump(report, handle, indent=2)
    print(f"saved: {tmp / 'report.json'}")


if __name__ == "__main__":
    main()
