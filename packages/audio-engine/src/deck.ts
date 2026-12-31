/**
 * One deck of the mixer: a channel strip (stem gains -> 3-band EQ -> fader ->
 * crossfader gain) plus all transport/cue/loop state on the source timeline.
 *
 * Positions are always source-timeline seconds of the original file; the beat
 * grid is `anchorSec + n * 60 / bpm` from `@openmix/core`. Rate changes keep
 * the musical position continuous by re-anchoring `startedAt/startedPos`.
 *
 * Key-lock uses the native `AudioBufferSourceNode.preservesPitch` (true =
 * stretch keeps the key, false = vinyl pitch-follows-tempo). That is the one
 * DSP piece delegated to the browser; the port is a single method on the deck,
 * so a worklet-based time-stretcher can replace it without touching this class.
 */

import type { BeatGrid, StemName } from '@openmix/core';
import { STEM_NAMES, assertValidGrid, beatPeriodSec, beatPositionAt, createBeatGrid, dbToGain as _unused } from './core-reexports';
import type { AudioBufferLike, AudioContextLike, AudioNodeLike, AudioParamLike, BiquadFilterNodeLike, BufferSourceNodeLike, GainNodeLike } from './ports';
import { clamp } from './dsp';
import { DEFAULT_EQ_FREQS, PITCH_MAX_PERCENT, crossfaderGains, eqKnobToDb } from './dsp';
import type { CrossfaderCurve } from './dsp';
import { pitchToRate } from './sync-reexports';

export const HOT_CUE_SLOTS = 8;
export const LOOP_BEATS_OPTIONS = [1, 2, 4, 8, 16] as const;

export type IsolationMode = 'off' | 'vocals' | 'instrumental';
export type EqBand = 'low' | 'mid' | 'high';

export interface DeckLoaded {
  trackId: string;
  /** Original full mix. Used as the only path when stems are absent. */
  fullMix?: AudioBufferLike;
  /** Separated stems; presence switches the deck into stem mode. */
  stems?: Partial<Record<StemName, AudioBufferLike>>;
  grid?: BeatGrid | null;
}

export interface LoopState {
  startSec: number;
  endSec: number;
  beats: number;
}

interface StemChannelState {
  gainDb: number;
  mute: boolean;
}

interface LiveSource {
  stem: StemName | 'full';
  node: BufferSourceNodeLike;
}

export interface DeckOptions {
  id: string;
  /** Gain ramp time for every click-free automation (mute, solo, faders). */
  rampSec?: number;
  maxPitchPercent?: number;
  sampleRate?: number;
}

export class Deck {
  readonly id: string;

  /** Nodes this strip exposes to the engine. */
  readonly channelOut: GainNodeLike; // post-fader, into the crossfader gain
  readonly cueOut: GainNodeLike; // pre-fader monitor tap

  private readonly ctx: AudioContextLike;

  private readonly rampSec: number;

  private readonly maxPitch: number;

  private readonly stemGains = new Map<StemName, GainNodeLike>();

  private readonly eqNodes: Record<EqBand, BiquadFilterNodeLike>;

  private readonly fader: GainNodeLike;

  private readonly xfade: GainNodeLike;

  private readonly sum: GainNodeLike;

  private readonly stemState = new Map<StemName, StemChannelState>();

  private readonly soloed = new Set<StemName>();

  private sources: LiveSource[] = [];

  private buffers = new Map<StemName | 'full', AudioBufferLike>();

  private hasStems = false;

  private isolation: IsolationMode = 'off';

  private hotCueSlots: (number | null)[] = Array.from({ length: HOT_CUE_SLOTS }, () => null);

  private loopRegion: LoopState | null = null;

  private pitchPercent = 0;

  private keyLock = true;

  private volumeDb = 0;

  private muted = false;

  private gridValue: BeatGrid | null = null;

  private trackIdValue = '';

  private playing = false;

  private startedAt = 0;

  private startedPos = 0;

  private pausedPos = 0;

  constructor(ctx: AudioContextLike, options: DeckOptions) {
    this.ctx = ctx;
    this.id = options.id;
    this.rampSec = options.rampSec ?? 0.012;
    this.maxPitch = options.maxPitchPercent ?? PITCH_MAX_PERCENT;

    this.sum = ctx.createGain();
    for (const stem of STEM_NAMES) {
      const gain = ctx.createGain();
      gain.connect(this.sum);
      this.stemGains.set(stem, gain);
      this.stemState.set(stem, { gainDb: 0, mute: false });
    }
    const freqs = DEFAULT_EQ_FREQS;
    const low = ctx.createBiquadFilter();
    low.type = 'lowshelf';
    low.frequency.value = freqs.lowHz;
    const mid = ctx.createBiquadFilter();
    mid.type = 'peaking';
    mid.frequency.value = freqs.midHz;
    mid.Q.value = freqs.midQ;
    const high = ctx.createBiquadFilter();
    high.type = 'highshelf';
    high.frequency.value = freqs.highHz;
    this.eqNodes = { low, mid, high };

    this.fader = ctx.createGain();
    this.xfade = ctx.createGain();
    this.cueOut = ctx.createGain();
    this.channelOut = ctx.createGain();
    this.cueOut.gain.value = 0;

    let node: AudioNodeLike = this.sum;
    for (const band of ['low', 'mid', 'high'] as const) {
      node.connect(this.eqNodes[band] as AudioNodeLike);
      node = this.eqNodes[band];
    }
    node.connect(this.fader);
    this.fader.connect(this.channelOut);
    this.channelOut.connect(this.xfade);
    // Pre-fader cue tap, taken post-EQ like hardware "cue pre-fader".
    this.fader.connect(this.cueOut);
  }

  // --- identity & audio ------------------------------------------------------

  get trackId(): string {
    return this.trackIdValue;
  }

  get grid(): BeatGrid | null {
    return this.gridValue;
  }

  get hasStemPath(): boolean {
    return this.hasStems;
  }

  get isPlaying(): boolean {
    return this.playing;
  }

  get duration(): number {
    let seconds = 0;
    for (const buffer of this.buffers.values()) seconds = Math.max(seconds, buffer.length / buffer.sampleRate);
    return seconds;
  }

  /** Load a track, stopping playback and resetting transport (cues are kept
   * by the app layer, which restores them from the library afterwards). */
  load(track: DeckLoaded): void {
    const stems = track.stems ? STEM_NAMES.filter((name) => track.stems?.[name]) : [];
    if (stems.length === 0 && !track.fullMix) throw new RangeError('deck needs a full mix or at least one stem');
    if (track.grid) assertValidGrid(track.grid);
    for (const buffer of Object.values({ ...(track.stems ?? {}), ...(track.fullMix ? { full: track.fullMix } : {}) }) as AudioBufferLike[]) {
      if (buffer.sampleRate !== this.ctx.sampleRate) {
        throw new RangeError(`buffer sampleRate ${buffer.sampleRate} does not match context ${this.ctx.sampleRate}`);
      }
    }
    this.stopSources();
    this.buffers.clear();
    this.hasStems = stems.length > 0;
    if (track.fullMix) this.buffers.set('full', track.fullMix);
    for (const name of stems) this.buffers.set(name, track.stems![name] as AudioBufferLike);
    this.gridValue = track.grid ? createBeatGrid(track.grid) : null;
    this.trackIdValue = track.trackId;
    this.loopRegion = null;
    this.pausedPos = 0;
    this.pitchPercent = 0;
    this.hotCueSlots = Array.from({ length: HOT_CUE_SLOTS }, () => null);
    this.soloed.clear();
    this.isolation = 'off';
    for (const name of STEM_NAMES) this.stemState.set(name, { gainDb: 0, mute: false });
    this.applyAllStemGains(0);
  }

  /**
   * Attach separated stems to a deck already playing its full mix — the
   * anticipatory path. Sources are swapped at the exact current position.
   */
  attachStems(stems: Partial<Record<StemName, AudioBufferLike>>): void {
    const present = STEM_NAMES.filter((name) => stems[name]);
    if (present.length === 0) throw new RangeError('attachStems needs at least one stem buffer');
    for (const name of present) {
      const buffer = stems[name] as AudioBufferLike;
      if (buffer.sampleRate !== this.ctx.sampleRate) {
        throw new RangeError(`stem ${name} sampleRate ${buffer.sampleRate} != context ${this.ctx.sampleRate}`);
      }
      this.buffers.set(name, buffer);
    }
    this.hasStems = true;
    if (this.playing) {
      const at = this.position();
      this.stopSources();
      this.startSources(at);
    }
  }

  // --- transport -------------------------------------------------------------

  play(fromSec?: number): void {
    if (this.playing) return;
    const start = clamp(fromSec ?? this.pausedPos, 0, this.duration);
    this.startSources(start);
  }

  pause(): void {
    if (!this.playing) return;
    this.pausedPos = this.position();
    this.stopSources();
  }

  togglePlay(): void {
    if (this.playing) this.pause();
    else this.play();
  }

  stop(): void {
    this.pause();
    this.pausedPos = 0;
  }

  seek(sec: number): void {
    const at = clamp(Number.isFinite(sec) ? sec : 0, 0, this.duration);
    if (this.playing) {
      this.stopSources();
      this.startSources(at);
    } else {
      this.pausedPos = at;
    }
  }

  /** Current source-timeline position, honouring rate and the loop wrap. */
  position(): number {
    if (!this.playing) return this.pausedPos;
    const elapsed = Math.max(0, this.ctx.currentTime - this.startedAt) * this.rate;
    let pos = this.startedPos + elapsed;
    const loop = this.loopRegion;
    if (loop) {
      const len = loop.endSec - loop.startSec;
      if (len > 0) pos = loop.startSec + ((pos - loop.startSec) % len + len) % len;
    }
    return Math.min(pos, this.duration);
  }

  // --- pitch & key-lock --------------------------------------------------------

  get pitchPercentValue(): number {
    return this.pitchPercent;
  }

  get rate(): number {
    return pitchToRate(this.pitchPercent);
  }

  get keyLockEnabled(): boolean {
    return this.keyLock;
  }

  /** Set the pitch fader in percent, clamped to +/- maxPitch. Returns the applied value. */
  setPitchPercent(percent: number): number {
    const next = clamp(Number.isFinite(percent) ? percent : 0, -this.maxPitch, this.maxPitch);
    if (next === this.pitchPercent) return next;
    if (this.playing) {
      // Re-anchor so position() stays continuous across the rate change.
      this.startedPos = this.position();
      this.startedAt = this.ctx.currentTime;
    }
    this.pitchPercent = next;
    const now = this.ctx.currentTime;
    for (const live of this.sources) this.ramp(live.node.playbackRate, this.rate, now);
    return next;
  }

  /** true = key-lock on (pitch preserved while tempo changes). */
  setKeyLock(on: boolean): void {
    this.keyLock = on;
    for (const live of this.sources) live.node.preservesPitch = on;
  }

  // --- channel strip -----------------------------------------------------------

  setVolumeDb(db: number): void {
    this.volumeDb = Number.isFinite(db) ? db : 0;
    this.applyFader();
  }

  setMuted(mute: boolean): void {
    this.muted = mute;
    this.applyFader();
  }

  get isMuted(): boolean {
    return this.muted;
  }

  private applyFader(): void {
    this.ramp(this.fader.gain, this.muted ? 0 : dbToGain(this.volumeDb));
  }

  /** Engine hook: the crossfader curve value for this deck slot. */
  applyCrossfaderGain(gain: number): void {
    this.xfade.gain.value = clamp(gain, 0, 2);
  }

  setEqKnob(band: EqBand, knob: number): void {
    this.ramp(this.eqNodes[band].gain, eqKnobToDb(knob));
  }

  eqKnob(band: EqBand): number {
    const db = this.eqNodes[band].gain.value;
    return db >= 0 ? db / EQ_BOOST : db / EQ_KILL;
  }

  setStemGain(stem: StemName, gainDb: number): void {
    this.requireStems();
    const state = this.stemState.get(stem);
    if (!state) throw new RangeError(`unknown stem ${stem}`);
    state.gainDb = Number.isFinite(gainDb) ? gainDb : 0;
    this.applyStemGain(stem);
  }

  stemGainDb(stem: StemName): number {
    return this.stemState.get(stem)?.gainDb ?? 0;
  }

  setStemMute(stem: StemName, mute: boolean): void {
    this.requireStems();
    const state = this.stemState.get(stem);
    if (!state) throw new RangeError(`unknown stem ${stem}`);
    state.mute = mute;
    this.applyStemGain(stem);
  }

  isStemMuted(stem: StemName): boolean {
    return this.stemState.get(stem)?.mute ?? false;
  }

  /** Toggle per-stem solo. Solo is deck-local; any soloed stem silences the rest. */
  toggleStemSolo(stem: StemName): boolean {
    this.requireStems();
    if (this.soloed.has(stem)) this.soloed.delete(stem);
    else this.soloed.add(stem);
    this.applyAllStemGains(this.rampSec);
    return this.soloed.has(stem);
  }

  clearStemSolos(): void {
    this.soloed.clear();
    this.applyAllStemGains(this.rampSec);
  }

  get soloedStems(): StemName[] {
    return [...this.soloed];
  }

  /**
   * Core feature: instant acapella / instrumental without any seek — pure
   * gain ramps, so it toggles within one render quantum.
   */
  setIsolation(mode: IsolationMode): void {
    this.requireStems();
    this.isolation = mode;
    this.applyAllStemGains(Math.min(this.rampSec, 0.03));
  }

  get isolationMode(): IsolationMode {
    return this.isolation;
  }

  /** Linear gain actually applied to a stem channel right now. */
  stemOutputGain(stem: StemName): number {
    const state = this.stemState.get(stem);
    if (!state || !this.hasStems) return stem === 'other' || !this.hasStems ? 1 : 0;
    if (state.mute) return 0;
    if (this.soloed.size > 0 && !this.soloed.has(stem)) return 0;
    if (this.isolation === 'vocals' && stem !== 'vocals') return 0;
    if (this.isolation === 'instrumental' && stem === 'vocals') return 0;
    return dbToGain(state.gainDb);
  }

  private applyStemGain(stem: StemName): void {
    const gain = this.stemGains.get(stem);
    if (gain) this.ramp(gain.gain, this.stemOutputGain(stem));
  }

  private applyAllStemGains(rampSec: number): void {
    const now = this.ctx.currentTime;
    for (const stem of STEM_NAMES) {
      const gain = this.stemGains.get(stem);
      if (!gain) continue;
      if (rampSec <= 0) gain.gain.value = this.stemOutputGain(stem);
      else this.ramp(gain.gain, this.stemOutputGain(stem), now, rampSec);
    }
  }

  private requireStems(): void {
    if (!this.hasStems) throw new Error(`deck ${this.id} has no stems loaded`);
  }

  // --- hot cues --------------------------------------------------------------

  hotCue(slot: number): number | null {
    this.checkSlot(slot);
    return this.hotCueSlots[slot];
  }

  /** Place (or overwrite) a hot cue. Snaps to the grid when one exists. */
  setHotCue(slot: number, atSec?: number, quantize: boolean = this.gridValue !== null): number | null {
    this.checkSlot(slot);
    const raw = atSec ?? this.position();
    if (!Number.isFinite(raw) || raw < 0 || raw > this.duration) return null;
    const at = quantize && this.gridValue ? Math.max(0, snapToGridNearest(this.gridValue, raw)) : raw;
    this.hotCueSlots[slot] = at;
    return at;
  }

  clearHotCue(slot: number): void {
    this.checkSlot(slot);
    this.hotCueSlots[slot] = null;
  }

  get hotCues(): readonly (number | null)[] {
    return this.hotCueSlots;
  }

  /**
   * CDJ pad behaviour: playing -> jump to the cue and pause; paused -> play
   * from the cue. An empty slot arms the cue at the current position.
   */
  triggerHotCue(slot: number): 'armed' | 'recall-pause' | 'cue-play' {
    this.checkSlot(slot);
    const existing = this.hotCueSlots[slot];
    if (existing === null || existing === undefined) {
      this.setHotCue(slot);
      return 'armed';
    }
    if (this.playing) {
      this.pause();
      this.seek(existing);
      return 'recall-pause';
    }
    this.play(existing);
    return 'cue-play';
  }

  // --- loops -----------------------------------------------------------------

  get loop(): LoopState | null {
    return this.loopRegion ? { ...this.loopRegion } : null;
  }

  /**
   * Capture a loop of `beats` grid beats starting at the next beat line.
   * Works while playing (sources keep running and wrap at `loopEnd`).
   */
  setLoopBeats(beats: number): LoopState {
    if (!Number.isInteger(beats) || beats <= 0) throw new RangeError(`loop beats must be a positive integer, got ${beats}`);
    const period = this.gridValue ? beatPeriodSec(this.gridValue.bpm) : 60 / 120;
    const startRaw = this.position();
    let start = startRaw;
    if (this.gridValue) {
      const idx = Math.ceil((startRaw - this.gridValue.anchorSec) / period - 1e-9);
      start = this.gridValue.anchorSec + idx * period;
      if (start < 0) start = 0;
    }
    const end = Math.min(start + beats * period, Math.max(this.duration, start + 0.001));
    if (end <= start) throw new RangeError('loop region is past the end of the track');
    this.loopRegion = { startSec: start, endSec: end, beats };
    this.applyLoopToSources();
    return { ...this.loopRegion };
  }

  /** Loop roll: restart the region from its beginning without changing it. */
  retriggerLoop(): void {
    if (!this.loopRegion) return;
    this.seek(this.loopRegion.startSec);
  }

  /**
   * Exit the loop. `resumeFrom: 'grid'` continues at the loop end position
   * (Rekordbox behaviour); `'current'` stays where the playhead sits.
   */
  exitLoop(resumeFrom: 'grid' | 'current' = 'grid'): void {
    const loop = this.loopRegion;
    this.loopRegion = null;
    this.applyLoopToSources();
    if (loop && this.playing && resumeFrom === 'grid') this.seek(clamp(loop.endSec, 0, this.duration));
  }

  private applyLoopToSources(): void {
    const loop = this.loopRegion;
    for (const live of this.sources) {
      live.node.loop = loop !== null;
      live.node.loopStart = loop?.startSec ?? 0;
      live.node.loopEnd = loop?.endSec ?? 0;
    }
  }

  // --- beat grid ---------------------------------------------------------------

  /**
   * Editable grid: replacing the grid keeps the *musical* position (same beat
   * index) so a corrected grid does not move the playhead out of the bar.
   */
  setGrid(grid: BeatGrid | null): void {
    const next = grid ? createBeatGrid(grid) : null;
    const old = this.gridValue;
    const pos = this.position();
    let mapped = pos;
    let loop: LoopState | null = null;
    if (old && next) {
      const beats = beatPositionAt(old, pos);
      mapped = Math.max(0, next.anchorSec + beats * beatPeriodSec(next.bpm));
      if (this.loopRegion) {
        const startBeats = Math.round(beatPositionAt(old, this.loopRegion.startSec));
        loop = {
          startSec: Math.max(0, next.anchorSec + startBeats * beatPeriodSec(next.bpm)),
          endSec: Math.max(0, next.anchorSec + (startBeats + this.loopRegion.beats) * beatPeriodSec(next.bpm)),
          beats: this.loopRegion.beats,
        };
      }
    } else if (next && this.loopRegion) {
      loop = this.loopRegion;
    }
    this.gridValue = next;
    this.loopRegion = loop && loop.endSec > loop.startSec ? loop : null;
    if (this.playing) {
      this.stopSources();
      this.startSources(mapped);
    } else {
      this.pausedPos = mapped;
    }
    this.applyLoopToSources();
  }

  /** Snap the playhead to the nearest grid line. */
  snapToBeat(): void {
    if (!this.gridValue) return;
    const pos = this.position();
    const snapped = Math.max(0, snapToGridNearest(this.gridValue, pos));
    this.seek(clamp(snapped, 0, this.duration));
  }

  /** State for `computePhaseOffset` from `@openmix/core`. */
  beatState(): { anchorSec: number; bpm: number; positionSec: number; beatsPerBar: number } | null {
    if (!this.gridValue) return null;
    return {
      anchorSec: this.gridValue.anchorSec,
      bpm: this.gridValue.bpm,
      positionSec: this.position(),
      beatsPerBar: this.gridValue.beatsPerBar,
    };
  }

  /** Tempo actually audible given the pitch fader. */
  effectiveBpmValue(): number | null {
    if (!this.gridValue) return null;
    return this.gridValue.bpm * this.rate;
  }

  /** Phase nudge used by beat sync (seconds on the source timeline). */
  nudgePosition(deltaSec: number): void {
    this.seek(this.position() + deltaSec);
  }

  // --- plumbing -----------------------------------------------------------------

  private startSources(pos: number): void {
    const now = this.ctx.currentTime;
    this.startedAt = now;
    this.startedPos = pos;
    this.pausedPos = pos;
    const channels: Array<StemName | 'full'> = this.hasStems ? STEM_NAMES.filter((name) => this.buffers.has(name)) : ['full'];
    for (const channel of channels) {
      const buffer = this.buffers.get(channel);
      if (!buffer) continue;
      const source = this.ctx.createBufferSource();
      source.buffer = buffer;
      source.playbackRate.value = this.rate;
      source.preservesPitch = this.keyLock;
      if (channel !== 'full') {
        const gain = this.stemGains.get(channel);
        if (gain) source.connect(gain as AudioNodeLike);
      } else {
        source.connect(this.sum);
      }
      if (this.loopRegion) {
        source.loop = true;
        source.loopStart = this.loopRegion.startSec;
        source.loopEnd = this.loopRegion.endSec;
      }
      source.start(now, pos);
      this.sources.push({ stem: channel, node: source });
    }
    this.playing = true;
    this.applyLoopToSources();
  }

  private stopSources(): void {
    const now = this.ctx.currentTime;
    for (const live of this.sources) {
      try {
        live.node.stop(now);
      } catch {
        // real contexts throw if a source already finished; state is fine
      }
      live.node.disconnect();
    }
    this.sources = [];
    this.playing = false;
  }

  private ramp(param: AudioParamLike, to: number, now = this.ctx.currentTime, duration = this.rampSec): void {
    const from = param.value;
    param.cancelScheduledValues(now);
    param.setValueAtTime(from, now);
    param.linearRampToValueAtTime(to, now + Math.max(duration, 1e-4));
  }

  private checkSlot(slot: number): void {
    if (!Number.isInteger(slot) || slot < 0 || slot >= HOT_CUE_SLOTS) {
      throw new RangeError(`hot cue slot must be an integer in [0, ${HOT_CUE_SLOTS - 1}], got ${slot}`);
    }
  }

  /** Stop playback and tear the graph down (removes this deck from a context). */
  dispose(): void {
    this.stopSources();
    for (const gain of this.stemGains.values()) (gain as AudioNodeLike).disconnect();
    for (const filter of Object.values(this.eqNodes)) (filter as AudioNodeLike).disconnect();
    this.fader.disconnect();
    this.channelOut.disconnect();
    this.xfade.disconnect();
    this.sum.disconnect();
    this.cueOut.disconnect();
  }
}

const EQ_BOOST = 6;
const EQ_KILL = -60;

/** Nearest grid line to `timeSec` (beat quantize), never negative. */
function snapToGridNearest(grid: BeatGrid, timeSec: number): number {
  const period = beatPeriodSec(grid.bpm);
  const beats = Math.round((timeSec - grid.anchorSec) / period);
  return grid.anchorSec + beats * period;
}

/** Apply a crossfader position to two decks (the engine's 2-deck slots). */
export function applyCrossfader(deckA: Deck, deckB: Deck, x: number, curve: CrossfaderCurve): void {
  const gains = crossfaderGains(x, curve);
  deckA.applyCrossfaderGain(gains.a);
  deckB.applyCrossfaderGain(gains.b);
}
