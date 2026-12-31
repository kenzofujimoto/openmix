/**
 * Core domain types shared by every OpenMix package.
 *
 * Nothing in this file imports Node, browser or framework APIs: the same
 * definitions are used by the Electron main process, the renderer and tests.
 */

export type SourceId = string;

export type LicenseKind = 'cc' | 'public-domain' | 'preview' | 'user-owned' | 'unknown';

export interface LicenseInfo {
  kind: LicenseKind;
  name: string;
  url?: string;
  /** The license permits keeping an offline copy for playback/analysis. */
  allowsDownload: boolean;
  /** The license permits publishing derivative works (remixes, acapellas). */
  allowsRemix: boolean;
  /** The license permits commercial use. `undefined` means unknown. */
  allowsCommercial?: boolean;
}

export interface TrackMetadata {
  /** Globally unique id, formatted as `${source}:${sourceTrackId}`. */
  id: string;
  source: SourceId;
  /** Provider-local id. For the local source this is the absolute file path. */
  sourceTrackId: string;
  title: string;
  /** Empty string means the provider did not name an artist. */
  artist: string;
  album?: string;
  /** Full track duration. Preview-only sources still report the full length. */
  durationSec?: number;
  artworkUrl?: string;
  isrc?: string;
  license: LicenseInfo;
  /** True when the provider only exposes a short preview clip (e.g. Deezer 30s). */
  isPreview: boolean;
  /** Human page for the track, used for attribution and "open in browser". */
  sourceUrl?: string;
  /** Attribution line the provider terms require us to display. */
  attribution?: string;
  /** True when the provider marks the track as having explicit lyrics. */
  explicit?: boolean;
  /**
   * Tempo published by the provider. Only a prior for the analyzer: provider
   * BPM values are approximate and never build the beat grid.
   */
  bpmHint?: number;
  /** Loudness adjustment published by the provider, in dB. */
  gainHintDb?: number;
}

export interface SearchQuery {
  text: string;
  /** Maximum number of results requested from one source (sources may clamp). */
  limit?: number;
  offset?: number;
}

export interface SearchResult {
  tracks: TrackMetadata[];
  /** Total matches reported by the provider, when it reports one. */
  total?: number;
  /** Offset to pass to the next search call when more matches exist. */
  nextOffset?: number;
}

export interface StreamHandle {
  /** Direct URL (`https:`, `http:` or `file:`) consumable by the audio engine or downloader. */
  url: string;
  mimeType: string;
  /** ISO timestamp after which `url` stops working (signed URLs). */
  expiresAt?: string;
  isPreview: boolean;
}

export interface SourceCapabilities {
  search: boolean;
  fullLength: boolean;
  previewsOnly: boolean;
  /** Provider terms and license allow keeping a local copy for playback. */
  offlineDownload: boolean;
  requiresCredentials: boolean;
}

/**
 * The single abstraction every music provider implements.
 *
 * `getMetadata` and `getStreamUrl` receive the provider-local `sourceTrackId`,
 * never the global `TrackMetadata.id`. `SourceRegistry` resolves global ids.
 */
export interface TrackSource {
  readonly id: SourceId;
  readonly displayName: string;
  readonly capabilities: SourceCapabilities;
  search(query: SearchQuery, signal?: AbortSignal): Promise<SearchResult>;
  getMetadata(sourceTrackId: string, signal?: AbortSignal): Promise<TrackMetadata>;
  getStreamUrl(sourceTrackId: string, signal?: AbortSignal): Promise<StreamHandle>;
}

export type StemName = 'vocals' | 'drums' | 'bass' | 'other';

export const STEM_NAMES: readonly StemName[] = ['vocals', 'drums', 'bass', 'other'];

/**
 * A beat grid maps beat indices to source-timeline seconds.
 * Beat 0 sits at `anchorSec`; beat `n` sits at `anchorSec + n * 60 / bpm`.
 * `anchorSec` should be the first audible downbeat (or any beat you choose
 * as index 0), never negative.
 */
export interface BeatGrid {
  anchorSec: number;
  bpm: number;
  beatsPerBar: number;
  /** Analyzer confidence in [0, 1], when the analyzer reports one. */
  confidence?: number;
}

export type BeatQuantize = 'beat' | 'bar';

/** Build the globally unique track id. `source` must not contain a colon. */
export function makeTrackId(source: SourceId, sourceTrackId: string): string {
  if (!source || source.includes(':')) {
    throw new Error(`Invalid source id: "${source}"`);
  }
  if (!sourceTrackId) {
    throw new Error('sourceTrackId must not be empty');
  }
  return `${source}:${sourceTrackId}`;
}

/** Split a global track id at the first colon (source ids never contain colons). */
export function parseTrackId(trackId: string): { source: SourceId; sourceTrackId: string } {
  const sep = trackId.indexOf(':');
  if (sep <= 0 || sep === trackId.length - 1) {
    throw new Error(`Invalid track id: "${trackId}"`);
  }
  return { source: trackId.slice(0, sep), sourceTrackId: trackId.slice(sep + 1) };
}
