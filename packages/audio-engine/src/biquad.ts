/**
 * RBJ cookbook biquad design, shared by the offline fake (real sample
 * processing) and the unit tests (analytic frequency response). The live
 * engine uses native `BiquadFilterNode`s; keeping the maths here means the
 * EQ behaviour tests measure the same curves the fake renders.
 */

import type { BiquadFilterKind } from './ports';

export interface BiquadCoeffs {
  b0: number;
  b1: number;
  b2: number;
  a1: number;
  a2: number;
}

/** Normalized (a0 = 1) coefficients for the supported filter types. */
export function biquadCoeffs(
  type: BiquadFilterKind,
  frequencyHz: number,
  sampleRate: number,
  gainDb = 0,
  q = 0.707,
): BiquadCoeffs {
  if (!(frequencyHz > 0 && frequencyHz < sampleRate / 2)) {
    throw new RangeError(`frequencyHz must be within (0, ${sampleRate / 2}), got ${frequencyHz}`);
  }
  if (!(q > 0)) throw new RangeError(`Q must be > 0, got ${q}`);
  const w0 = (2 * Math.PI * frequencyHz) / sampleRate;
  const cos = Math.cos(w0);
  const sin = Math.sin(w0);
  const a = 10 ** (gainDb / 40); // sqrt of the linear power gain
  let b0: number;
  let b1: number;
  let b2: number;
  let a0: number;
  let a1: number;
  let a2: number;

  if (type === 'lowshelf' || type === 'highshelf') {
    // Slope S = 1 (Butterworth): (A + 1/A)(1/S - 1) + 2 = 2 for any A.
    const alpha = (sin / 2) * Math.SQRT2;
    const twoSqrtAAlpha = 2 * Math.sqrt(a) * alpha;
    if (type === 'lowshelf') {
      b0 = a * (a + 1 - (a - 1) * cos + twoSqrtAAlpha);
      b1 = 2 * a * (a - 1 - (a + 1) * cos);
      b2 = a * (a + 1 - (a - 1) * cos - twoSqrtAAlpha);
      a0 = a + 1 + (a - 1) * cos + twoSqrtAAlpha;
      a1 = -2 * (a - 1 + (a + 1) * cos);
      a2 = a + 1 + (a - 1) * cos - twoSqrtAAlpha;
    } else {
      b0 = a * (a + 1 + (a - 1) * cos + twoSqrtAAlpha);
      b1 = -2 * a * (a - 1 + (a + 1) * cos);
      b2 = a * (a + 1 + (a - 1) * cos - twoSqrtAAlpha);
      a0 = a + 1 + (a - 1) * cos + twoSqrtAAlpha;
      a1 = -2 * (a - 1 + (a + 1) * cos);
      a2 = a + 1 + (a - 1) * cos - twoSqrtAAlpha;
    }
  } else if (type === 'peaking') {
    const alpha = sin / (2 * q);
    b0 = 1 + alpha * a;
    b1 = -2 * cos;
    b2 = 1 - alpha * a;
    a0 = 1 + alpha / a;
    a1 = -2 * cos;
    a2 = 1 - alpha / a;
  } else if (type === 'lowpass' || type === 'highpass') {
    const alpha = sin / (2 * q);
    if (type === 'lowpass') {
      b0 = (1 - cos) / 2;
      b1 = 1 - cos;
      b2 = (1 - cos) / 2;
    } else {
      b0 = (1 + cos) / 2;
      b1 = -(1 + cos);
      b2 = (1 + cos) / 2;
    }
    a0 = 1 + alpha;
    a1 = -2 * cos;
    a2 = 1 - alpha;
  } else {
    throw new RangeError(`unsupported biquad type for offline render: ${type}`);
  }

  return { b0: b0 / a0, b1: b1 / a0, b2: b2 / a0, a1: a1 / a0, a2: a2 / a0 };
}

/** |H(e^jw)| in dB at `freqHz` — the analytic response of the coefficients. */
export function biquadResponseDb(coeffs: BiquadCoeffs, freqHz: number, sampleRate: number): number {
  const w = (2 * Math.PI * freqHz) / sampleRate;
  const cw = Math.cos(w);
  const sw = Math.sin(w);
  const c2w = Math.cos(2 * w);
  const s2w = Math.sin(2 * w);
  const numRe = coeffs.b0 + coeffs.b1 * cw + coeffs.b2 * c2w;
  const numIm = -(coeffs.b1 * sw + coeffs.b2 * s2w);
  const denRe = 1 + coeffs.a1 * cw + coeffs.a2 * c2w;
  const denIm = -(coeffs.a1 * sw + coeffs.a2 * s2w);
  const numMag = Math.hypot(numRe, numIm);
  const denMag = Math.hypot(denRe, denIm);
  if (denMag === 0) return Infinity;
  return 20 * Math.log10(numMag / denMag);
}

/** Mutable Transposed Direct Form II state, one per channel per node instance. */
export interface BiquadState {
  z1: number;
  z2: number;
}

export function resetBiquadState(): BiquadState {
  return { z1: 0, z2: 0 };
}

export function processBiquadSample(coeffs: BiquadCoeffs, state: BiquadState, input: number): number {
  const out = coeffs.b0 * input + state.z1;
  state.z1 = coeffs.b1 * input - coeffs.a1 * out + state.z2;
  state.z2 = coeffs.b2 * input - coeffs.a2 * out;
  return out;
}
