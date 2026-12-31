"""Key detection: chroma vs. Krumhansl-Kessler profiles, mapped to Camelot.

The Camelot tables mirror `packages/core/src/keys.ts` exactly; the worker test
asserts the 24 codes against the same fixture the TypeScript suite uses, so the
two implementations cannot drift apart silently.
"""

from __future__ import annotations

from dataclasses import dataclass

import numpy as np

from .spectral import PITCH_CLASSES, chroma

# Krumhansl-Kessler key-profile correlations.
MAJOR_PROFILE = np.array([6.35, 2.23, 3.48, 2.33, 4.38, 4.09, 2.52, 5.19, 2.39, 3.66, 2.29, 2.88])
MINOR_PROFILE = np.array([6.33, 2.68, 3.52, 5.38, 2.60, 3.53, 2.54, 4.75, 3.98, 2.69, 3.34, 3.17])

# Indexed by pitch class (0 = C). Keep in sync with @openmix/core.
MAJOR_CAMELOT = ["8B", "3B", "10B", "5B", "12B", "7B", "2B", "9B", "4B", "11B", "6B", "1B"]
MINOR_CAMELOT = ["5A", "12A", "7A", "2A", "9A", "4A", "11A", "6A", "1A", "8A", "3A", "10A"]


@dataclass(frozen=True)
class KeyResult:
    tonic: str
    mode: str  # "major" | "minor"
    camelot: str
    strength: float
    alternatives: list[dict]

    @property
    def organic(self) -> str:
        return f"{self.tonic} {self.mode}"

    def to_dict(self) -> dict:
        return {
            "organic": self.organic,
            "camelot": self.camelot,
            "tonic": self.tonic,
            "mode": self.mode,
            "strength": round(self.strength, 4),
            "alternatives": self.alternatives,
        }


def _pearson(a: np.ndarray, b: np.ndarray) -> float:
    a = a - a.mean()
    b = b - b.mean()
    denominator = float(np.linalg.norm(a) * np.linalg.norm(b))
    if denominator <= 0:
        return 0.0
    return float(np.dot(a, b) / denominator)


def key_scores(signal: np.ndarray, sample_rate: int) -> list[dict]:
    """All 24 candidate keys ranked by correlation with the track chroma."""
    vector = chroma(signal, sample_rate)
    scored = []
    for shift in range(12):
        rotated = np.roll(vector, -shift)
        for mode, profile, table in (("major", MAJOR_PROFILE, MAJOR_CAMELOT), ("minor", MINOR_PROFILE, MINOR_CAMELOT)):
            scored.append(
                {
                    "tonic": PITCH_CLASSES[shift],
                    "mode": mode,
                    "camelot": table[shift],
                    "strength": round(_pearson(rotated, profile), 4),
                }
            )
    scored.sort(key=lambda item: item["strength"], reverse=True)
    return scored


def estimate_key(signal: np.ndarray, sample_rate: int) -> KeyResult:
    ranked = key_scores(signal, sample_rate)
    if not ranked:
        return KeyResult(tonic="C", mode="major", camelot="8B", strength=0.0, alternatives=[])
    best = ranked[0]
    return KeyResult(
        tonic=best["tonic"],
        mode=best["mode"],
        camelot=best["camelot"],
        strength=max(best["strength"], 0.0),
        # The next candidates help the UI flag an ambiguous detection honestly.
        alternatives=ranked[1:4],
    )
