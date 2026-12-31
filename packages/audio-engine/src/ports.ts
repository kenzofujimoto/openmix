/**
 * Structural types for the Web Audio surface the engine actually touches.
 *
 * The engine is written against these interfaces so the exact same graph code
 * runs on a real `AudioContext` (browser/Electron renderer) and on the offline
 * `FakeAudioContext` used by the unit tests. The compile-time assertion at the
 * bottom of this file fails the build if the real `AudioContext` ever stops
 * satisfying the port.
 */

export interface AudioParamLike {
  /** Current value (real contexts: value at `ctx.currentTime`). */
  value: number;
  setValueAtTime(value: number, startTime: number): AudioParamLike;
  linearRampToValueAtTime(value: number, endTime: number): AudioParamLike;
  setTargetAtTime(target: number, startTime: number, timeConstant: number): AudioParamLike;
  cancelScheduledValues(cancelTime: number): AudioParamLike;
}

export interface AudioNodeLike {
  connect(destination: AudioNodeLike, output?: number, input?: number): unknown;
  disconnect(): void;
}

export interface GainNodeLike extends AudioNodeLike {
  gain: AudioParamLike;
}

/** The subset of `BiquadFilterType` the engine may set. */
export type BiquadFilterKind = 'lowpass' | 'highpass' | 'bandpass' | 'lowshelf' | 'highshelf' | 'peaking' | 'notch' | 'allpass';

export interface BiquadFilterNodeLike extends AudioNodeLike {
  type: BiquadFilterKind;
  frequency: AudioParamLike;
  Q: AudioParamLike;
  gain: AudioParamLike;
  detune: AudioParamLike;
}

export interface DynamicsCompressorNodeLike extends AudioNodeLike {
  threshold: AudioParamLike;
  knee: AudioParamLike;
  ratio: AudioParamLike;
  attack: AudioParamLike;
  release: AudioParamLike;
}

export interface WaveShaperNodeLike extends AudioNodeLike {
  curve: Float32Array | null;
  oversample: 'none' | '2x' | '4x';
}

export interface AudioBufferLike {
  readonly length: number;
  readonly sampleRate: number;
  readonly numberOfChannels: number;
  getChannelData(channel: number): Float32Array;
}

export interface BufferSourceNodeLike extends AudioNodeLike {
  buffer: AudioBufferLike | null;
  playbackRate: AudioParamLike;
  loop: boolean;
  loopStart: number;
  loopEnd: number;
  /**
   * Key-lock: true = time-stretch keeps pitch, false = vinyl-style resampling
   * where pitch follows tempo. Optional because the port must also be satisfied
   * by older engines; the deck only ever sets it to an explicit boolean.
   */
  preservesPitch?: boolean;
  start(when?: number, offset?: number): void;
  stop(when?: number): void;
}

export interface AudioContextLike {
  readonly sampleRate: number;
  readonly currentTime: number;
  readonly destination: AudioNodeLike;
  readonly state: 'suspended' | 'running' | 'closed';
  createGain(): GainNodeLike;
  createBiquadFilter(): BiquadFilterNodeLike;
  createDynamicsCompressor(): DynamicsCompressorNodeLike;
  createWaveShaper(): WaveShaperNodeLike;
  createBufferSource(): BufferSourceNodeLike;
  createBuffer(channels: number, length: number, sampleRate: number): AudioBufferLike;
  resume(): Promise<void>;
}

// --- Compile-time contract checks -------------------------------------------

type Assert<T extends true> = T;

/** If the real DOM types stop satisfying these ports, the build breaks here. */
export type _AudioContextMatchesPort = Assert<AudioContext extends AudioContextLike ? true : false>;
export type _AudioBufferMatchesPort = Assert<AudioBuffer extends AudioBufferLike ? true : false>;
export type _BufferSourceMatchesPort = Assert<AudioBufferSourceNode extends BufferSourceNodeLike ? true : false>;

/**
 * `preservesPitch` semantics on real nodes: the default is `true` (stretch
 * keeps the key). Vinyl-style pitch-follows-tempo needs it set to `false`.
 * Guarded at runtime by the deck so browsers without the property (where
 * key-lock is effectively always on) never crash.
 */
export function setPreservesPitch(source: BufferSourceNodeLike, preserve: boolean): void {
  source.preservesPitch = preserve;
}
