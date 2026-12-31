/**
 * Pure mixer maths: dB <-> gain, EQ knob law, crossfader curves, limiter and
 * soft-clip setup. No Web Audio types here — everything is unit-testable and
 * shared with the UI (meter scales, fader positions).
 */

export const SILENCE_DB = -144;
/** Pitch fader travel, ±8 % like a CDJ in the wide range. */
export const PITCH_MAX_PERCENT = 8;
/** EQ boost/cut limits: hard-kill down, +6 dB up (Rekordbox knob law). */
export const EQ_BOOST_DB = 6;
export const EQ_KILL_DB = -60;

export const DEFAULT_EQ_FREQS = { lowHz: 120, midHz: 1000, highHz: 4500, midQ: 0.7 } as const;

export function clamp(value: number, min: number, max: number): number {
  return Math.min(Math.max(value, min), max);
}

export function clamp01(value: number): number {
  return clamp(value, 0, 1);
}

/** 0 dB -> 1, -inf/very low -> 0. */
export function dbToGain(db: number): number {
  if (!Number.isFinite(db)) return 0;
  if (db <= SILENCE_DB) return 0;
  return 10 ** (db / 20);
}

export function gainToDb(gain: number): number {
  if (!Number.isFinite(gain) || gain <= 0) return -Infinity;
  return 20 * Math.log10(gain);
}

/**
 * EQ knob law: knob in [-1, 1]. Below zero it sweeps fast to a hard kill
 * (-60 dB at -1, effectively silent on program material), above zero up to
 * +6 dB of boost.
 */
export function eqKnobToDb(knob: number): number {
  const k = clamp(knob, -1, 1);
  return k >= 0 ? k * EQ_BOOST_DB : k * -EQ_KILL_DB;
}

/** Crossfader curve shapes. `constant-power` keeps perceived loudness flat. */
export type CrossfaderCurve = 'linear' | 'constant-power' | 'sharpest-cut';

export const CROSSFADER_CURVES: readonly CrossfaderCurve[] = ['linear', 'constant-power', 'sharpest-cut'];

/**
 * Deck gains for fader position `x` in [0, 1] (0 = deck A alone, 1 = deck B).
 * - linear: straight cross.
 * - constant-power: quarter sine/cosine, so gA^2 + gB^2 = 1 everywhere.
 * - sharpest-cut: hard entry/exit, both decks at unity across the middle
 *   (clip protection is the master limiter's job, like hardware).
 */
export function crossfaderGains(x: number, curve: CrossfaderCurve = 'constant-power'): { a: number; b: number } {
  const t = clamp01(x);
  switch (curve) {
    case 'linear':
      return { a: 1 - t, b: t };
    case 'constant-power': {
      const angle = (t * Math.PI) / 2;
      return { a: Math.cos(angle), b: Math.sin(angle) };
    }
    case 'sharpest-cut':
      return { a: clamp01(2 * (1 - t)), b: clamp01(2 * t) };
  }
}

export interface LimiterSettings {
  thresholdDb: number;
  kneeDb: number;
  ratio: number;
  attackMs: number;
  releaseMs: number;
}

/** Conservative DJ master limiter: catches hot mixes before the DAC clips. */
export const DEFAULT_LIMITER: LimiterSettings = {
  thresholdDb: -1,
  kneeDb: 6,
  ratio: 12,
  attackMs: 3,
  releaseMs: 150,
};

export function assertLimiterSettings(s: LimiterSettings): void {
  if (!(s.thresholdDb <= 0)) throw new RangeError(`limiter thresholdDb must be <= 0, got ${s.thresholdDb}`);
  if (!(s.kneeDb >= 0 && s.kneeDb <= 40)) throw new RangeError(`limiter kneeDb must be within [0, 40], got ${s.kneeDb}`);
  if (!(s.ratio >= 1 && s.ratio <= 20)) throw new RangeError(`limiter ratio must be within [1, 20], got ${s.ratio}`);
  if (!(s.attackMs >= 0 && s.releaseMs > 0)) throw new RangeError('limiter attack must be >= 0 and release > 0');
}

/**
 * tanh soft-clip curve for a `WaveShaperNode`: linear near zero, saturating so
 * anything beyond ~1.2 stays below 1 instead of hard-clipping at the DAC.
 * The input range maps to [-3, 3] inside tanh, giving 0.995 at |x| = 1.
 */
export function makeSoftClipCurve(points = 2049, drive = 3): Float32Array {
  if (!Number.isInteger(points) || points < 3) throw new RangeError(`curve points must be an integer >= 3, got ${points}`);
  if (!(drive > 0)) throw new RangeError(`drive must be > 0, got ${drive}`);
  const curve = new Float32Array(points);
  const norm = Math.tanh(drive);
  for (let i = 0; i < points; i += 1) {
    const x = (2 * i) / (points - 1) - 1;
    curve[i] = Math.tanh(drive * x) / norm;
  }
  return curve;
}

/** Peak of a rendered block; NaN-free so meters can consume it directly. */
export function peak(samples: Float32Array | number[]): number {
  let max = 0;
  for (let i = 0; i < samples.length; i += 1) {
    const v = Math.abs(samples[i] ?? 0);
    if (Number.isNaN(v)) continue;
    if (v > max) max = v;
  }
  return max;
}

/** RMS energy of a block (used by tests and meters). */
export function rms(samples: Float32Array | number[]): number {
  if (samples.length === 0) return 0;
  let sum = 0;
  for (let i = 0; i < samples.length; i += 1) {
    const v = samples[i] ?? 0;
    sum += v * v;
  }
  return Math.sqrt(sum / samples.length);
}

/**
 * Goertzel magnitude at `freqHz`: how much of that frequency a block contains.
 * Used to prove stem isolation (vocals at 1 kHz vanish when muted) without a
 * full FFT dependency.
 */
export function toneEnergy(samples: Float32Array | number[], freqHz: number, sampleRate: number): number {
  if (!(freqHz > 0 && freqHz < sampleRate / 2)) throw new RangeError(`freqHz must be within (0, ${sampleRate / 2}), got ${freqHz}`);
  const omega = (2 * Math.PI * freqHz) / sampleRate;
  const coeff = 2 * Math.cos(omega);
  let s0 = 0;
  let s1 = 0;
  let s2 = 0;
  for (let i = 0; i < samples.length; i += 1) {
    s0 = (samples[i] ?? 0) + coeff * s1 - s2;
    s2 = s1;
    s1 = s0;
  }
  return (2 / Math.max(1, samples.length)) * Math.sqrt(s1 * s1 + s2 * s2 - coeff * s1 * s2);
}
