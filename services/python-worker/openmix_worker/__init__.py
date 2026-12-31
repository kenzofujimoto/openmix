"""OpenMix analysis worker.

Runs as a localhost HTTP service spawned by the Electron main process. It owns
the Python-only side of the pipeline: audio decode, tempo/key/beat analysis and
AI stem separation.

Design constraints:
  * Every heavy dependency (torch, demucs, torchaudio) is imported lazily and
    reported through /capabilities, so the worker still starts and still does
    tempo+key when the ML stack is absent. Playback never depends on it.
  * Audio arrives as a local file path written by the pipeline. This service
    never talks to a music provider and never listens beyond 127.0.0.1.
"""

__version__ = "0.1.0"

ANALYSIS_VERSION = "openmix-analysis-1"
