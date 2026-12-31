/**
 * Beat grid math. All functions are pure and operate on the source timeline
 * (seconds of the original audio file, not adjusted for playback rate).
 */

import type { BeatGrid, BeatQuantize } from './types';

export const MIN_BPM = 30;
export const MAX_BPM = 300;

export interface BeatPosition {
  /** Zero-based beat counter; negative before the grid anchor. */
  index: number;
  /** Zero-based bar number (display as bar + 1). */
  bar: number;
  /** Zero-based beat inside the bar (display as beatInBar + 1). */
  beatInBar: number;
}

/** Throw a RangeError when the grid is unusable. */
export function assertValidGrid(grid: BeatGrid): void {
  if (!Number.isFinite(grid.bpm) || grid.bpm < MIN_BPM || grid.bpm > MAX_BPM) {
    throw new RangeError(`BeatGrid.bpm must be within [${MIN_BPM}, ${MAX_BPM}], got ${grid.bpm}`);
  }
  if (!Number.isFinite(grid.anchorSec) || grid.anchorSec < 0) {
    throw new RangeError(`BeatGrid.anchorSec must be a finite number >= 0, got ${grid.anchorSec}`);
  }
  if (!Number.isInteger(grid.beatsPerBar) || grid.beatsPerBar < 1 || grid.beatsPerBar > 16) {
    throw new RangeError(`BeatGrid.beatsPerBar must be an integer within [1, 16], got ${grid.beatsPerBar}`);
  }
}

/** Validate and return a beat grid. */
export function createBeatGrid(input: BeatGrid): BeatGrid {
  const grid: BeatGrid = {
    anchorSec: input.anchorSec,
    bpm: input.bpm,
    beatsPerBar: input.beatsPerBar,
    ...(input.confidence !== undefined ? { confidence: input.confidence } : {}),
  };
  assertValidGrid(grid);
  return grid;
}

/** Seconds per beat at a given BPM. */
export function beatPeriodSec(bpm: number): number {
  if (!Number.isFinite(bpm) || bpm <= 0) throw new RangeError(`bpm must be > 0, got ${bpm}`);
  return 60 / bpm;
}

/** Fractional beat position of `timeSec` (e.g. 4.5 = exactly between beat 4 and 5). */
export function beatPositionAt(grid: BeatGrid, timeSec: number): number {
  assertValidGrid(grid);
  return (timeSec - grid.anchorSec) / beatPeriodSec(grid.bpm);
}

/** Index of the last beat at or before `timeSec` (may be negative before the anchor). */
export function beatIndexAt(grid: BeatGrid, timeSec: number): number {
  return Math.floor(beatPositionAt(grid, timeSec));
}

/** Source time of a beat index. */
export function beatTimeSec(grid: BeatGrid, beatIndex: number): number {
  assertValidGrid(grid);
  return grid.anchorSec + beatIndex * beatPeriodSec(grid.bpm);
}

/** Bar/beat decomposition of `timeSec` for UI display and bar-quantized jumps. */
export function beatPosition(grid: BeatGrid, timeSec: number): BeatPosition {
  assertValidGrid(grid);
  const index = Math.floor((timeSec - grid.anchorSec) / beatPeriodSec(grid.bpm));
  return {
    index,
    bar: Math.floor(index / grid.beatsPerBar),
    beatInBar: ((index % grid.beatsPerBar) + grid.beatsPerBar) % grid.beatsPerBar,
  };
}

/** Time of the beat nearest to `timeSec`. */
export function nearestBeatTimeSec(grid: BeatGrid, timeSec: number): number {
  const index = Math.round(beatPositionAt(grid, timeSec));
  return beatTimeSec(grid, index);
}

/**
 * Snap any time to the closest grid line. `quantize: 'bar'` snaps to the
 * nearest bar start instead of the nearest beat.
 */
export function snapToGrid(grid: BeatGrid, timeSec: number, quantize: BeatQuantize = 'beat'): number {
  assertValidGrid(grid);
  const beats = quantize === 'bar' ? grid.beatsPerBar : 1;
  const raw = (timeSec - grid.anchorSec) / beatPeriodSec(grid.bpm);
  const snapped = Math.round(raw / beats) * beats;
  return grid.anchorSec + snapped * beatPeriodSec(grid.bpm);
}

/**
 * Move the whole grid by dragging one beat line: returns a new grid whose beat
 * nearest to `timeSec` sits exactly at `timeSec`. Useful for manual beat-grid
 * editing in the UI.
 */
export function moveGridTo(grid: BeatGrid, timeSec: number): BeatGrid {
  assertValidGrid(grid);
  if (!Number.isFinite(timeSec) || timeSec < 0) throw new RangeError(`timeSec must be >= 0, got ${timeSec}`);
  const index = Math.round((timeSec - grid.anchorSec) / beatPeriodSec(grid.bpm));
  // For anchor >= 0 and timeSec >= 0 the new anchor stays >= 0 as well:
  // anchorNew = anchor + period * (x - round(x)) >= anchor - period / 2,
  // and x < -0.5 implies anchor > period / 2.
  const anchorSec = Math.max(0, timeSec - index * beatPeriodSec(grid.bpm));
  return createBeatGrid({ ...grid, anchorSec });
}
