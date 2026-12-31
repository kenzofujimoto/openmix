import { describe, expect, it } from 'vitest';
import {
  assertValidGrid,
  beatIndexAt,
  beatPeriodSec,
  beatPosition,
  beatPositionAt,
  beatTimeSec,
  createBeatGrid,
  moveGridTo,
  nearestBeatTimeSec,
  snapToGrid,
} from '../src/index';
import type { BeatGrid } from '../src/index';

const grid = (overrides: Partial<BeatGrid> = {}): BeatGrid => ({
  anchorSec: 0,
  bpm: 120,
  beatsPerBar: 4,
  ...overrides,
});

describe('grid validation', () => {
  it('accepts a valid grid and keeps optional confidence', () => {
    expect(createBeatGrid(grid({ confidence: 0.9 }))).toEqual({
      anchorSec: 0,
      bpm: 120,
      beatsPerBar: 4,
      confidence: 0.9,
    });
    expect(createBeatGrid(grid())).not.toHaveProperty('confidence');
  });

  it.each([
    [{ bpm: 29.9 }, /bpm must be within/],
    [{ bpm: 300.1 }, /bpm must be within/],
    [{ bpm: Number.NaN }, /bpm must be within/],
    [{ anchorSec: -0.01 }, /anchorSec must be a finite number/],
    [{ anchorSec: Number.POSITIVE_INFINITY }, /anchorSec must be a finite number/],
    [{ beatsPerBar: 0 }, /beatsPerBar/],
    [{ beatsPerBar: 2.5 }, /beatsPerBar/],
    [{ beatsPerBar: 17 }, /beatsPerBar/],
  ])('rejects invalid grid %o', (overrides, pattern) => {
    expect(() => assertValidGrid(grid(overrides))).toThrow(pattern as RegExp);
  });

  it('accepts boundary values', () => {
    expect(() => assertValidGrid(grid({ bpm: 30 }))).not.toThrow();
    expect(() => assertValidGrid(grid({ bpm: 300 }))).not.toThrow();
    expect(() => assertValidGrid(grid({ beatsPerBar: 1 }))).not.toThrow();
    expect(() => assertValidGrid(grid({ beatsPerBar: 16 }))).not.toThrow();
    expect(() => assertValidGrid(grid({ anchorSec: 0 }))).not.toThrow();
  });
});

describe('beat grid math', () => {
  it('computes the beat period', () => {
    expect(beatPeriodSec(120)).toBe(0.5);
    expect(beatPeriodSec(60)).toBe(1);
    expect(() => beatPeriodSec(0)).toThrow(/bpm must be > 0/);
    expect(() => beatPeriodSec(-10)).toThrow(/bpm must be > 0/);
    expect(() => beatPeriodSec(Number.NaN)).toThrow(/bpm must be > 0/);
  });

  it('maps time to fractional and integer beat positions', () => {
    const g = grid({ anchorSec: 10 });
    expect(beatPositionAt(g, 10)).toBe(0);
    expect(beatPositionAt(g, 11)).toBe(2);
    expect(beatPositionAt(g, 9.5)).toBe(-1);
    expect(beatIndexAt(g, 11.9)).toBe(3);
    expect(beatIndexAt(g, 9.9)).toBe(-1);
  });

  it('maps beat indices back to source time', () => {
    const g = grid({ anchorSec: 10 });
    expect(beatTimeSec(g, 0)).toBe(10);
    expect(beatTimeSec(g, 8)).toBe(14);
    expect(beatTimeSec(g, -2)).toBe(9);
  });

  it('decomposes time into bar and beat, including before the anchor', () => {
    const g = grid();
    expect(beatPosition(g, 0)).toEqual({ index: 0, bar: 0, beatInBar: 0 });
    expect(beatPosition(g, 2.6)).toEqual({ index: 5, bar: 1, beatInBar: 1 });
    expect(beatPosition(g, -0.1)).toEqual({ index: -1, bar: -1, beatInBar: 3 });
    expect(beatPosition(grid({ beatsPerBar: 3 }), 1.5)).toEqual({ index: 3, bar: 1, beatInBar: 0 });
  });

  it('finds the nearest beat', () => {
    const g = grid();
    expect(nearestBeatTimeSec(g, 1.2)).toBe(1);
    expect(nearestBeatTimeSec(g, 1.3)).toBe(1.5);
    expect(nearestBeatTimeSec(g, 1.25)).toBe(1.5);
  });

  it('snaps to beat and bar lines', () => {
    const g = grid();
    expect(snapToGrid(g, 0.74)).toBe(0.5);
    expect(snapToGrid(g, 0.76)).toBe(1);
    expect(snapToGrid(g, 0.9, 'bar')).toBe(0);
    expect(snapToGrid(g, 1.3, 'bar')).toBe(2);
    expect(snapToGrid(grid({ anchorSec: 0.1 }), 0.4)).toBe(0.6);
    expect(snapToGrid(grid({ anchorSec: 0.1 }), 0.2)).toBe(0.1);
  });

  it('moves the grid so the beat nearest to a time lands on that time', () => {
    const g = grid();
    const moved = moveGridTo(g, 0.62);
    expect(moved.anchorSec).toBeCloseTo(0.12, 10);
    expect(moved.bpm).toBe(120);
    expect(moved.beatsPerBar).toBe(4);
    // The beat that moved is still a beat line of the new grid.
    expect(beatPositionAt(moved, 0.62)).toBeCloseTo(1, 10);

    const lateStart = grid({ anchorSec: 5 });
    expect(moveGridTo(lateStart, 0.2).anchorSec).toBeCloseTo(5.2, 10);
    expect(moveGridTo(grid(), 0).anchorSec).toBe(0);
  });

  it('rejects negative or non-finite times when moving the grid', () => {
    expect(() => moveGridTo(grid(), -0.1)).toThrow(/timeSec must be >= 0/);
    expect(() => moveGridTo(grid(), Number.NaN)).toThrow(/timeSec must be >= 0/);
  });
});
