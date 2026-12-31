/**
 * Beat sync math: tempo matching (BPM sync) and beat-phase alignment.
 *
 * Playback model: a deck plays its source file at `rate` (1 = original
 * tempo). `rate = 1 + pitchPercent / 100`, and pitch preservation (key lock)
 * is handled by the time-stretch engine, so changing rate does not change key.
 */

import type { BeatQuantize } from './types';

export interface TempoSyncResult {
  /** Playback rate to apply to the follower deck. */
  targetRate: number;
  /** Same value as a pitch-fader percentage (e.g. +6.667 means +6.667%). */
  pitchPercent: number;
  /** The exact ratio needed to match the leader. */
  desiredRate: number;
  /** True when the exact match exceeds the pitch range and was clamped. */
  clamped: boolean;
}

export interface DeckPhaseState {
  anchorSec: number;
  bpm: number;
  /** Current playhead position in source-timeline seconds. */
  positionSec: number;
  beatsPerBar?: number;
}

export interface PhaseOffset {
  /** Signed beats the follower must advance (positive) or delay (negative). */
  offsetBeats: number;
  /** Same shift expressed in follower source-timeline seconds. */
  offsetSec: number;
  direction: 'advance' | 'retard' | 'aligned';
}

export type PhaseQuantize = BeatQuantize;

function assertPositive(value: number, name: string): void {
  if (!Number.isFinite(value) || value <= 0) throw new RangeError(`${name} must be > 0, got ${value}`);
}

function wrapSigned(value: number, modulus: number): number {
  // Normalize to [0, modulus), then map to (-modulus/2, modulus/2].
  let wrapped = ((value % modulus) + modulus) % modulus;
  if (wrapped > modulus / 2) wrapped -= modulus;
  return wrapped;
}

export function pitchToRate(pitchPercent: number): number {
  return 1 + pitchPercent / 100;
}

export function rateToPitchPercent(rate: number): number {
  return (rate - 1) * 100;
}

/** Tempo actually heard when a track of `originalBpm` plays at `rate`. */
export function effectiveBpm(originalBpm: number, rate: number): number {
  assertPositive(originalBpm, 'originalBpm');
  assertPositive(rate, 'rate');
  return originalBpm * rate;
}

/**
 * Tempo sync: compute the follower playback rate that matches the leader's
 * audible BPM, clamped to the follower's pitch-fader range.
 */
export function computeTempoSync(
  leaderEffectiveBpm: number,
  followerOriginalBpm: number,
  maxPitchPercent = 8,
): TempoSyncResult {
  assertPositive(leaderEffectiveBpm, 'leaderEffectiveBpm');
  assertPositive(followerOriginalBpm, 'followerOriginalBpm');
  if (!Number.isFinite(maxPitchPercent) || maxPitchPercent <= 0 || maxPitchPercent > 100) {
    throw new RangeError(`maxPitchPercent must be within (0, 100], got ${maxPitchPercent}`);
  }
  const desiredRate = leaderEffectiveBpm / followerOriginalBpm;
  const minRate = 1 - maxPitchPercent / 100;
  const maxRate = 1 + maxPitchPercent / 100;
  const targetRate = Math.min(Math.max(desiredRate, minRate), maxRate);
  return {
    targetRate,
    pitchPercent: rateToPitchPercent(targetRate),
    desiredRate,
    clamped: targetRate !== desiredRate,
  };
}

/** Beat phase within [0, 1): 0 = on a beat line, 0.5 = halfway between beats. */
export function beatPhase(anchorSec: number, bpm: number, positionSec: number): number {
  assertPositive(bpm, 'bpm');
  if (!Number.isFinite(anchorSec) || !Number.isFinite(positionSec)) {
    throw new RangeError('anchorSec and positionSec must be finite numbers');
  }
  const beats = (positionSec - anchorSec) / (60 / bpm);
  return beats - Math.floor(beats);
}

/** Seconds until the next beat line at or after `positionSec`. */
export function timeToNextBeat(anchorSec: number, bpm: number, positionSec: number): number {
  const phase = beatPhase(anchorSec, bpm, positionSec);
  return phase === 0 ? 0 : (1 - phase) * (60 / bpm);
}

/**
 * Phase sync: how far the follower must move in its own source timeline so
 * its beats (`quantize: 'beat'`) or downbeats (`quantize: 'bar'`) line up
 * with the leader's.
 *
 * Positive offset = follower is behind and must advance; negative = follower
 * is ahead and must be delayed. For `bar`, both states must share beatsPerBar.
 */
export function computePhaseOffset(
  leader: DeckPhaseState,
  follower: DeckPhaseState,
  quantize: PhaseQuantize = 'beat',
): PhaseOffset {
  assertPositive(leader.bpm, 'leader.bpm');
  assertPositive(follower.bpm, 'follower.bpm');
  const modulusBeats = quantize === 'bar' ? (leader.beatsPerBar ?? 4) : 1;
  if (quantize === 'bar' && (follower.beatsPerBar ?? 4) !== modulusBeats) {
    throw new RangeError('Bar phase sync requires both decks to share beatsPerBar');
  }
  const leaderBeats = (leader.positionSec - leader.anchorSec) / (60 / leader.bpm);
  const followerBeats = (follower.positionSec - follower.anchorSec) / (60 / follower.bpm);
  const offsetBeats = wrapSigned(leaderBeats - followerBeats, modulusBeats);
  const offsetSec = offsetBeats * (60 / follower.bpm);
  const direction = offsetBeats > 0 ? 'advance' : offsetBeats < 0 ? 'retard' : 'aligned';
  return { offsetBeats, offsetSec, direction };
}
