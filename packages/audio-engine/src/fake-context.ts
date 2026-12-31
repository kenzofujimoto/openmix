/**
 * Offline Web Audio fake: implements `AudioContextLike` and actually renders
 * samples, so engine tests measure audio (stem isolation, EQ curves,
 * crossfader power, limiter headroom) instead of asserting on mocks.
 *
 * Deliberately minimal — it supports exactly the node types the engine uses:
 * buffer source (with loop/rate), gain, biquad (RBJ), a feed-forward limiter
 * modelled on DynamicsCompressorNode, waveshaper, and destinations. Mono or
 * multichannel, sample-accurate `AudioParam` automation.
 */

import { biquadCoeffs, processBiquadSample, resetBiquadState, type BiquadCoeffs, type BiquadState } from './biquad';
import { dbToGain } from './dsp';
import type {
  AudioBufferLike,
  AudioContextLike,
  AudioNodeLike,
  AudioParamLike,
  BiquadFilterKind,
  BufferSourceNodeLike,
  DynamicsCompressorNodeLike,
  GainNodeLike,
  WaveShaperNodeLike,
} from './ports';

type EventKind = 'set' | 'lin' | 'tgt';

interface ParamEvent {
  kind: EventKind;
  t: number;
  v: number;
  tc?: number;
}

class FakeParam implements AudioParamLike {
  events: ParamEvent[] = [];

  private base: number;

  constructor(private readonly ctx: FakeAudioContext, initial = 0) {
    this.base = initial;
  }

  get value(): number {
    return this.valueAt(this.ctx.currentTime);
  }

  set value(v: number) {
    this.base = v;
  }

  setValueAtTime(v: number, t: number): this {
    this.push({ kind: 'set', t, v });
    return this;
  }

  linearRampToValueAtTime(v: number, t: number): this {
    this.push({ kind: 'lin', t, v });
    return this;
  }

  setTargetAtTime(target: number, t: number, timeConstant: number): this {
    if (!(timeConstant > 0)) throw new RangeError(`timeConstant must be > 0, got ${timeConstant}`);
    this.push({ kind: 'tgt', t, v: target, tc: timeConstant });
    return this;
  }

  cancelScheduledValues(t: number): this {
    this.events = this.events.filter((event) => event.t < t);
    return this;
  }

  private push(event: ParamEvent): void {
    let index = this.events.length;
    for (let i = 0; i < this.events.length; i += 1) {
      if ((this.events[i] as ParamEvent).t > event.t) {
        index = i;
        break;
      }
    }
    this.events.splice(index, 0, event);
  }

  valueAt(t: number): number {
    let cur = this.base;
    let curT = 0;
    for (const event of this.events) {
      if (event.t > t) {
        if (event.kind === 'lin' && event.t > curT) {
          return cur + (event.v - cur) * ((t - curT) / (event.t - curT));
        }
        break;
      }
      if (event.kind === 'tgt') {
        const dt = Math.max(0, t - event.t);
        cur = event.v + (cur - event.v) * Math.exp(-dt / (event.tc ?? 1));
      } else {
        cur = event.v;
      }
      curT = event.t;
    }
    return cur;
  }
}

abstract class FakeNode implements AudioNodeLike {
  readonly inputs: FakeNode[] = [];

  readonly outputs: FakeNode[] = [];

  abstract readonly kind: 'source' | 'gain' | 'biquad' | 'compressor' | 'waveshaper' | 'destination';

  constructor(protected readonly ctx: FakeAudioContext) {
    ctx.registerNode(this);
  }

  connect(destination: AudioNodeLike): unknown {
    if (!(destination instanceof FakeNode)) throw new TypeError('cannot connect to a foreign node');
    destination.inputs.push(this);
    this.outputs.push(destination);
    return destination;
  }

  disconnect(): void {
    for (const output of this.outputs) {
      const at = output.inputs.indexOf(this);
      if (at >= 0) output.inputs.splice(at, 1);
    }
    this.outputs.length = 0;
  }

  /** Channel count this node produces for a block. */
  channels(): number {
    let max = 0;
    for (const input of this.inputs) max = Math.max(max, input.channels());
    return Math.max(1, max);
  }

  /** Produce `frames` samples for a block starting at `frameStart`. */
  abstract render(frameStart: number, frames: number): Float32Array[];
}

class FakeSource extends FakeNode implements BufferSourceNodeLike {
  readonly kind = 'source' as const;

  buffer: AudioBufferLike | null = null;

  playbackRate: FakeParam;

  loop = false;

  loopStart = 0;

  loopEnd = 0;

  preservesPitch = true;

  private started = false;

  private startWhen = 0;

  private stopAt = Infinity;

  private pos = 0;

  private ended = false;

  constructor(ctx: FakeAudioContext) {
    super(ctx);
    this.playbackRate = new FakeParam(ctx, 1);
  }

  start(when = this.ctx.currentTime, offset = 0): void {
    if (!this.buffer) throw new Error('source started without a buffer');
    if (this.started) throw new Error('sources are one-shot; create a new one to replay');
    if (this.buffer.sampleRate !== this.ctx.sampleRate) {
      throw new Error(`buffer sampleRate ${this.buffer.sampleRate} != context ${this.ctx.sampleRate}; resample first`);
    }
    this.started = true;
    this.startWhen = when;
    this.pos = Math.max(0, offset);
  }

  stop(when = this.ctx.currentTime): void {
    if (!this.started) throw new Error('cannot stop a source that never started');
    this.stopAt = Math.min(this.stopAt, when);
  }

  override channels(): number {
    return this.buffer?.numberOfChannels ?? 1;
  }

  render(frameStart: number, frames: number): Float32Array[] {
    const sr = this.ctx.sampleRate;
    const out = Array.from({ length: this.channels() }, () => new Float32Array(frames));
    if (!this.buffer) return out;
    for (let i = 0; i < frames; i += 1) {
      const frame = frameStart + i;
      const t = frame / sr;
      if (this.ended || !this.started || t < this.startWhen || t >= this.stopAt) continue;
      const rate = Math.max(0.01, this.playbackRate.valueAt(t));
      this.pos += rate / sr;
      const duration = this.buffer.length / sr;
      if (this.loop) {
        const loopStart = this.loopEnd > this.loopStart ? this.loopStart : 0;
        const loopEnd = this.loopEnd > this.loopStart ? Math.min(this.loopEnd, duration) : duration;
        const len = loopEnd - loopStart;
        if (len > 0) while (this.pos >= loopEnd) this.pos -= len;
      } else if (this.pos >= duration) {
        this.ended = true;
        continue;
      }
      const at = Math.min(this.pos, duration) * sr;
      const i0 = Math.floor(at);
      const frac = at - i0;
      for (let ch = 0; ch < out.length; ch += 1) {
        const data = this.buffer.getChannelData(Math.min(ch, this.buffer.numberOfChannels - 1));
        const a = data[i0] ?? 0;
        const b = data[i0 + 1] ?? a;
        out[ch]![i] = a + (b - a) * frac;
      }
    }
    return out;
  }
}

class FakeGain extends FakeNode implements GainNodeLike {
  readonly kind = 'gain' as const;

  gain: FakeParam;

  constructor(ctx: FakeAudioContext) {
    super(ctx);
    this.gain = new FakeParam(ctx, 1);
  }

  render(frameStart: number, frames: number): Float32Array[] {
    const sr = this.ctx.sampleRate;
    return this.ctx.withInputs(this, frameStart, frames, (blocks) => {
      for (const block of blocks) {
        for (let i = 0; i < frames; i += 1) block[i] = (block[i] ?? 0) * this.gain.valueAt((frameStart + i) / sr);
      }
    });
  }
}

class FakeBiquad extends FakeNode implements BiquadFilterNodeLike {
  readonly kind = 'biquad' as const;

  type: BiquadFilterKind = 'lowpass';

  frequency: FakeParam;

  Q: FakeParam;

  gain: FakeParam;

  detune: FakeParam;

  private state: BiquadState[] = [];

  constructor(ctx: FakeAudioContext) {
    super(ctx);
    this.frequency = new FakeParam(ctx, 350);
    this.Q = new FakeParam(ctx, 1);
    this.gain = new FakeParam(ctx, 0);
    this.detune = new FakeParam(ctx, 0);
  }

  render(frameStart: number, frames: number): Float32Array[] {
    const sr = this.ctx.sampleRate;
    const t = frameStart / sr;
    const freq = Math.min(Math.max(this.frequency.valueAt(t) * 2 ** (this.detune.valueAt(t) / 1200), 1), sr / 2 - 1);
    const coeffs: BiquadCoeffs = biquadCoeffs(this.type, freq, sr, this.gain.valueAt(t), this.Q.valueAt(t));
    while (this.state.length < this.channels()) this.state.push(resetBiquadState());
    return this.ctx.withInputs(this, frameStart, frames, (blocks) => {
      for (let ch = 0; ch < blocks.length; ch += 1) {
        const block = blocks[ch]!;
        const state = this.state[ch] ?? resetBiquadState();
        for (let i = 0; i < frames; i += 1) block[i] = processBiquadSample(coeffs, state, block[i] ?? 0);
      }
    });
  }
}

class FakeCompressor extends FakeNode implements DynamicsCompressorNodeLike {
  readonly kind = 'compressor' as const;

  threshold: FakeParam;

  knee: FakeParam;

  ratio: FakeParam;

  attack: FakeParam;

  release: FakeParam;

  private grDb = 0;

  constructor(ctx: FakeAudioContext) {
    super(ctx);
    this.threshold = new FakeParam(ctx, -24);
    this.knee = new FakeParam(ctx, 30);
    this.ratio = new FakeParam(ctx, 12);
    this.attack = new FakeParam(ctx, 0.003);
    this.release = new FakeParam(ctx, 0.25);
  }

  /** Soft-knee gain reduction curve, dB of reduction at `levelDb`. */
  static gainReductionDb(levelDb: number, threshold: number, knee: number, ratio: number): number {
    const over = levelDb - threshold;
    if (over <= 0) return 0;
    const ramp = knee > 0 && over < knee ? (over * over) / (2 * knee) : over - knee / 2;
    return (1 - 1 / Math.max(1, ratio)) * Math.max(0, ramp);
  }

  render(frameStart: number, frames: number): Float32Array[] {
    const sr = this.ctx.sampleRate;
    return this.ctx.withInputs(this, frameStart, frames, (blocks) => {
      const attack = Math.exp(-1 / (Math.max(1e-6, this.attack.valueAt(frameStart / sr)) * sr));
      const release = Math.exp(-1 / (Math.max(1e-6, this.release.valueAt(frameStart / sr)) * sr));
      for (let i = 0; i < frames; i += 1) {
        const t = (frameStart + i) / sr;
        let samplePeak = 0;
        for (const block of blocks) samplePeak = Math.max(samplePeak, Math.abs(block[i] ?? 0));
        const levelDb = 20 * Math.log10(Math.max(samplePeak, 1e-9));
        const target = -FakeCompressor.gainReductionDb(levelDb, this.threshold.valueAt(t), this.knee.valueAt(t), this.ratio.valueAt(t));
        const coefficient = target < this.grDb ? attack : release;
        this.grDb = target + (this.grDb - target) * coefficient;
        const gain = dbToGain(this.grDb);
        for (const block of blocks) block[i] = (block[i] ?? 0) * gain;
      }
    });
  }
}

class FakeWaveShaper extends FakeNode implements WaveShaperNodeLike {
  readonly kind = 'waveshaper' as const;

  curve: Float32Array | null = null;

  oversample: 'none' | '2x' | '4x' = 'none';

  render(frameStart: number, frames: number): Float32Array[] {
    const curve = this.curve;
    return this.ctx.withInputs(this, frameStart, frames, (blocks) => {
      if (!curve) return;
      for (const block of blocks) {
        for (let i = 0; i < frames; i += 1) {
          const x = Math.min(Math.max(block[i] ?? 0, -1), 1);
          const at = ((x + 1) / 2) * (curve.length - 1);
          const i0 = Math.floor(at);
          const i1 = Math.min(curve.length - 1, i0 + 1);
          block[i] = curve[i0]! + (curve[i1]! - curve[i0]!) * (at - i0);
        }
      }
    });
  }
}

export class FakeDestination extends FakeNode {
  readonly kind = 'destination' as const;

  rendered: Float32Array[] | null = null;

  override channels(): number {
    let max = 0;
    for (const input of this.inputs) max = Math.max(max, input.channels());
    return Math.max(1, max);
  }

  render(frameStart: number, frames: number): Float32Array[] {
    return this.ctx.withInputs(this, frameStart, frames, (blocks) => {
      const target = this.rendered;
      if (!target) return;
      for (let ch = 0; ch < blocks.length; ch += 1) {
        const src = blocks[ch]!;
        const dst = target[ch];
        if (!dst) continue;
        for (let i = 0; i < frames; i += 1) dst[frameStart + i] = (dst[frameStart + i] ?? 0) + (src[i] ?? 0);
      }
    });
  }
}

export interface RenderResult {
  /** Master bus (context destination). */
  master: Float32Array[];
  /** One entry per `createAuxDestination()`, in creation order. */
  aux: Float32Array[][];
}

export class FakeAudioContext implements AudioContextLike {
  readonly sampleRate: number;

  readonly destination: FakeDestination;

  readonly state = 'running' as const;

  currentTime = 0;

  private readonly auxDestinations: FakeDestination[] = [];

  private readonly nodeKinds: Array<FakeNode['kind']> = [];

  private activeCache: Map<FakeNode, Float32Array[]> = new Map();

  private readonly evaluating = new Set<FakeNode>();

  constructor(sampleRate = 44_100) {
    this.sampleRate = sampleRate;
    this.destination = new FakeDestination(this);
  }

  registerNode(node: FakeNode): void {
    this.nodeKinds.push(node.kind);
  }

  /** Count of created nodes by kind — lets tests assert the graph shape. */
  countNodes(kind: FakeNode['kind']): number {
    return this.nodeKinds.filter((value) => value === kind).length;
  }

  createGain(): GainNodeLike & FakeNode {
    return new FakeGain(this);
  }

  createBiquadFilter(): BiquadFilterNodeLike & FakeNode {
    return new FakeBiquad(this);
  }

  createDynamicsCompressor(): DynamicsCompressorNodeLike & FakeNode {
    return new FakeCompressor(this);
  }

  createWaveShaper(): WaveShaperNodeLike & FakeNode {
    return new FakeWaveShaper(this);
  }

  createBufferSource(): BufferSourceNodeLike & FakeNode {
    return new FakeSource(this);
  }

  createBuffer(channels: number, length: number, sampleRate: number): AudioBufferLike {
    if (sampleRate !== this.sampleRate) throw new Error('createBuffer with a different sampleRate is not supported by the fake');
    const data = Array.from({ length: channels }, () => new Float32Array(length));
    return {
      length,
      sampleRate,
      numberOfChannels: channels,
      getChannelData: (channel: number) => data[channel] ?? new Float32Array(length),
    };
  }

  createAuxDestination(): FakeDestination {
    const dest = new FakeDestination(this);
    this.auxDestinations.push(dest);
    return dest;
  }

  async resume(): Promise<void> {
    /* autoplay policy is a no-op offline */
  }

  /**
   * Render `durationSec` of audio. `onTick(timeSec)` fires before each render
   * quantum so tests can drive the engine mid-playback like a UI would.
   */
  render(durationSec: number, onTick?: (timeSec: number) => void): RenderResult {
    const totalFrames = Math.max(1, Math.ceil(durationSec * this.sampleRate));
    const block = 128;
    this.destination.rendered = Array.from({ length: this.destination.channels() }, () => new Float32Array(totalFrames));
    for (const aux of this.auxDestinations) {
      aux.rendered = Array.from({ length: aux.channels() }, () => new Float32Array(totalFrames));
    }
    for (let frameStart = 0; frameStart < totalFrames; frameStart += block) {
      const frames = Math.min(block, totalFrames - frameStart);
      this.currentTime = frameStart / this.sampleRate;
      onTick?.(this.currentTime);
      const cache = new Map<FakeNode, Float32Array[]>();
      this.activeCache = cache;
      this.evaluate(this.destination, frameStart, frames);
      for (const aux of this.auxDestinations) this.evaluate(aux, frameStart, frames);
    }
    this.currentTime = totalFrames / this.sampleRate;
    return { master: this.destination.rendered ?? [], aux: this.auxDestinations.map((aux) => aux.rendered ?? []) };
  }

  /** Gather a node's inputs (already summed) so process() can mutate in place. */
  withInputs(node: FakeNode, frameStart: number, frames: number, process: (blocks: Float32Array[]) => void): Float32Array[] {
    const out = Array.from({ length: node.channels() }, () => new Float32Array(frames));
    for (const input of node.inputs) {
      const block = this.evaluate(input, frameStart, frames);
      for (let ch = 0; ch < out.length; ch += 1) {
        const src = block[ch];
        if (!src) continue;
        const dst = out[ch]!;
        for (let i = 0; i < frames; i += 1) dst[i] = (dst[i] ?? 0) + (src[i] ?? 0);
      }
    }
    process(out);
    return out;
  }

  private evaluate(node: FakeNode, frameStart: number, frames: number): Float32Array[] {
    const hit = this.activeCache.get(node);
    if (hit) return hit;
    if (this.evaluating.has(node)) throw new Error('audio graph cycle detected');
    this.evaluating.add(node);
    let out: Float32Array[];
    try {
      out = node.render(frameStart, frames);
    } finally {
      this.evaluating.delete(node);
    }
    this.activeCache.set(node, out);
    return out;
  }
}
