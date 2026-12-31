import { describe, expect, it } from 'vitest';
import {
  beatPhase,
  computePhaseOffset,
  computeTempoSync,
  effectiveBpm,
  pitchToRate,
  rateToPitchPercent,
  timeToNextBeat,
} from '../src/index';
import type { DeckPhaseState } from '../src/index';

const deck = (overrides: Partial<DeckPhaseState> = {}): DeckPhaseState => ({
  anchorSec: 0,
  bpm: 120,
  positionSec: 0,
  beatsPerBar: 4,
  ...overrides,
});

describe('rate helpers', () => {
  it('converts between pitch percent and playback rate', () => {
    expect(pitchToRate(8)).toBeCloseTo(1.08, 12);
    expect(pitchToRate(-8)).toBeCloseTo(0.92, 12);
    expect(rateToPitchPercent(1.08)).toBeCloseTo(8, 10);
    expect(rateToPitchPercent(0.92)).toBeCloseTo(-8, 10);
  });

  it('computes the audible BPM', () => {
    expect(effectiveBpm(128, 1)).toBe(128);
    expect(effectiveBpm(120, 1.08)).toBeCloseTo(129.6, 10);
    expect(() => effectiveBpm(0, 1)).toThrow(/originalBpm must be > 0/);
    expect(() => effectiveBpm(120, 0)).toThrow(/rate must be > 0/);
  });
});

describe('computeTempoSync', () => {
  it('matches the leader BPM when inside the pitch range', () => {
    const result = computeTempoSync(128, 120);
    expect(result.desiredRate).toBeCloseTo(128 / 120, 12);
    expect(result.targetRate).toBeCloseTo(128 / 120, 12);
    expect(result.pitchPercent).toBeCloseTo(6.6667, 3);
    expect(result.clamped).toBe(false);
  });

  it('slows the follower down when the leader is slower', () => {
    const result = computeTempoSync(120, 128);
    expect(result.targetRate).toBeCloseTo(0.9375, 12);
    expect(result.pitchPercent).toBeCloseTo(-6.25, 10);
    expect(result.clamped).toBe(false);
  });

  it('clamps at the top of the pitch range', () => {
    const result = computeTempoSync(128, 100);
    expect(result.desiredRate).toBeCloseTo(1.28, 12);
    expect(result.targetRate).toBeCloseTo(1.08, 12);
    expect(result.pitchPercent).toBeCloseTo(8, 10);
    expect(result.clamped).toBe(true);
  });

  it('clamps at the bottom of the pitch range', () => {
    const result = computeTempoSync(100, 120);
    expect(result.desiredRate).toBeCloseTo(100 / 120, 12);
    expect(result.targetRate).toBeCloseTo(0.92, 12);
    expect(result.pitchPercent).toBeCloseTo(-8, 10);
    expect(result.clamped).toBe(true);
  });

  it('honours a wider pitch range', () => {
    const result = computeTempoSync(100, 120, 25);
    expect(result.targetRate).toBeCloseTo(100 / 120, 12);
    expect(result.clamped).toBe(false);
  });

  it('rejects invalid inputs', () => {
    expect(() => computeTempoSync(0, 120)).toThrow(/leaderEffectiveBpm must be > 0/);
    expect(() => computeTempoSync(128, -1)).toThrow(/followerOriginalBpm must be > 0/);
    expect(() => computeTempoSync(128, 120, 0)).toThrow(/maxPitchPercent/);
    expect(() => computeTempoSync(128, 120, 101)).toThrow(/maxPitchPercent/);
  });
});

describe('beat phase', () => {
  it('returns the phase within [0, 1)', () => {
    expect(beatPhase(0, 120, 0.1)).toBeCloseTo(0.2, 12);
    expect(beatPhase(0, 120, 0.5)).toBe(0);
    expect(beatPhase(0, 120, -0.1)).toBeCloseTo(0.8, 12);
    expect(beatPhase(1, 120, 1.25)).toBeCloseTo(0.5, 12);
  });

  it('computes time until the next beat line', () => {
    expect(timeToNextBeat(0, 120, 0.1)).toBeCloseTo(0.4, 12);
    expect(timeToNextBeat(0, 120, 0.5)).toBe(0);
    expect(timeToNextBeat(0, 120, 0.6)).toBeCloseTo(0.4, 12);
  });

  it('rejects invalid inputs', () => {
    expect(() => beatPhase(0, 0, 1)).toThrow(/bpm must be > 0/);
    expect(() => beatPhase(0, 120, Number.NaN)).toThrow(/must be finite/);
    expect(() => beatPhase(Number.NaN, 120, 1)).toThrow(/must be finite/);
  });
});

describe('computePhaseOffset', () => {
  it('asks a behind follower to advance', () => {
    const result = computePhaseOffset(deck({ positionSec: 0.25 }), deck({ positionSec: 0 }));
    expect(result.offsetBeats).toBeCloseTo(0.5, 12);
    expect(result.offsetSec).toBeCloseTo(0.25, 12);
    expect(result.direction).toBe('advance');
  });

  it('asks an ahead follower to slow down', () => {
    const result = computePhaseOffset(deck({ positionSec: 0 }), deck({ positionSec: 0.1 }));
    expect(result.offsetBeats).toBeCloseTo(-0.2, 12);
    expect(result.offsetSec).toBeCloseTo(-0.1, 12);
    expect(result.direction).toBe('retard');
  });

  it('reports aligned decks', () => {
    const result = computePhaseOffset(deck({ positionSec: 0.3 }), deck({ positionSec: 0.3 }));
    expect(result.offsetBeats).toBe(0);
    expect(result.offsetSec).toBe(0);
    expect(result.direction).toBe('aligned');
  });

  it('resolves the half-beat tie forward', () => {
    const result = computePhaseOffset(deck({ positionSec: 0 }), deck({ positionSec: 0.25 }));
    expect(result.offsetBeats).toBeCloseTo(0.5, 12);
    expect(result.direction).toBe('advance');
  });

  it('uses the follower tempo to convert beats into seconds', () => {
    const result = computePhaseOffset(deck({ positionSec: 0.25 }), deck({ bpm: 100, positionSec: 0 }));
    expect(result.offsetBeats).toBeCloseTo(0.5, 12);
    expect(result.offsetSec).toBeCloseTo(0.3, 12);
  });

  it('aligns downbeats when quantize is "bar"', () => {
    const leader = deck({ positionSec: 0.5 });
    expect(computePhaseOffset(leader, deck({ positionSec: 0 }), 'bar')).toMatchObject({
      offsetBeats: 1,
      direction: 'advance',
    });
    expect(computePhaseOffset(deck({ positionSec: 0 }), leader, 'bar')).toMatchObject({
      offsetBeats: -1,
      direction: 'retard',
    });
    expect(computePhaseOffset(deck({ positionSec: 1 }), deck({ positionSec: 0 }), 'bar')).toMatchObject({
      offsetBeats: 2,
      direction: 'advance',
    });
  });

  it('rejects bar sync across different time signatures', () => {
    expect(() =>
      computePhaseOffset(deck({ beatsPerBar: 4 }), deck({ beatsPerBar: 3 }), 'bar'),
    ).toThrow(/share beatsPerBar/);
  });

  it('rejects invalid tempos', () => {
    expect(() => computePhaseOffset(deck({ bpm: 0 }), deck())).toThrow(/leader.bpm must be > 0/);
    expect(() => computePhaseOffset(deck(), deck({ bpm: -1 }))).toThrow(/follower.bpm must be > 0/);
  });
});
