/**
 * Contract between the Node side and the Python analysis worker.
 *
 * Mirrors `services/python-worker/openmix_worker/api.py`. Changing a field here
 * means changing the pydantic model there in the same commit; the worker test and
 * the client test both assert the shape so drift fails loudly.
 */

import type { BeatGrid } from '@openmix/core';

export interface WorkerHealth {
  status: 'ok';
  version: string;
  analysisVersion: string;
}

export interface WorkerCapabilities {
  ffmpeg: boolean;
  ffprobe: boolean;
  numpy: boolean;
  torch: boolean;
  demucs: boolean;
  /** 'cuda' | 'cpu' | null (no torch). */
  device: 'cuda' | 'cpu' | null;
  /** True when offline stem separation can actually run. */
  stems: boolean;
  /** True when the streaming/realtime tier is available. */
  realtime: boolean;
  /** Why stems/realtime are unavailable, human-readable. */
  reasons: string[];
}

export interface KeyCandidate {
  tonic: string;
  mode: 'major' | 'minor';
  camelot: string;
  strength: number;
}

export interface KeyAnalysis extends KeyCandidate {
  /** e.g. "A minor". */
  organic: string;
  alternatives: KeyCandidate[];
}

export interface AnalysisResult {
  durationSec: number;
  sampleRate: number;
  bpm: number;
  anchorSec: number;
  beatsPerBar: number;
  tempoConfidence: number;
  beatTimes: number[];
  key: KeyAnalysis;
  stems: WorkerCapabilities;
  analysisVersion: string;
  elapsedMs: number;
}

export interface SeparateRequest {
  path: string;
  outDir: string;
  model?: string;
  /** Demucs two-stems mode: vocals + no_vocals, the fast acapella path. */
  vocalOnly?: boolean;
}

export interface SeparateResult {
  model: string;
  device: 'cuda' | 'cpu' | null;
  /** Absolute paths keyed by stem name. Two-stems mode returns vocals/no_vocals. */
  stems: Record<string, string>;
}

/** Convert an analysis into the `@openmix/core` beat grid the UI consumes. */
export function toBeatGrid(result: AnalysisResult): BeatGrid | null {
  if (!(result.bpm > 0) || !Number.isFinite(result.anchorSec) || result.anchorSec < 0) return null;
  return {
    bpm: result.bpm,
    anchorSec: result.anchorSec,
    beatsPerBar: result.beatsPerBar,
    confidence: result.tempoConfidence,
  };
}
