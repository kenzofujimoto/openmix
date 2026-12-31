/**
 * Deezer public API source (no key required, 30-second previews).
 *
 * Legal status: the metadata endpoints are documented as open JSON APIs and the
 * preview URLs are the ones Deezer itself publishes. We do not try to obtain
 * full-length audio from Deezer: `capabilities.fullLength` is false and
 * `isPreview` is set on every track so the UI cannot pretend otherwise.
 * Verified against the live API on 2026-12-31 (fields: id, title, isrc, link,
 * duration, preview, readable, explicit_lyrics, bpm, gain, artist.name,
 * album.title, album.cover_xl).
 */

import { makeTrackId, type LicenseInfo, type SearchQuery, type SearchResult, type SourceCapabilities, type StreamHandle, type TrackMetadata, type TrackSource } from '@openmix/core';
import { requestJson, SourceHttpError, type HttpOptions } from './http';

const BASE_URL = 'https://api.deezer.com';

const PREVIEW_LICENSE: LicenseInfo = {
  kind: 'preview',
  name: 'Deezer 30s preview',
  url: 'https://developer.deezer.com/doc',
  allowsDownload: false,
  allowsRemix: false,
  allowsCommercial: false,
};

interface DeezerArtistRaw {
  name?: string;
}

interface DeezerAlbumRaw {
  title?: string;
  cover_xl?: string;
  cover_medium?: string;
}

interface DeezerTrackRaw {
  id: number | string;
  title?: string;
  isrc?: string | null;
  link?: string;
  duration?: number;
  preview?: string;
  readable?: boolean;
  explicit_lyrics?: boolean;
  bpm?: number;
  gain?: number;
  artist?: DeezerArtistRaw;
  album?: DeezerAlbumRaw;
}

interface DeezerSearchRaw {
  data?: DeezerTrackRaw[];
  total?: number;
  next?: string;
}

/**
 * Deezer signs previews as `?hdnea=exp=<epoch>~acl=<path>*~data=...~hmac=<sig>`.
 * Returns an ISO timestamp so the cache layer knows when to re-resolve the URL.
 */
export function parseSignedExpiry(url: string | undefined): string | undefined {
  if (!url) return undefined;
  let claim: string | null;
  try {
    claim = new URL(url).searchParams.get('hdnea');
  } catch {
    return undefined;
  }
  if (!claim) return undefined;
  const match = /(?:^|~)exp=(\d{9,})(?:~|$)/.exec(claim);
  const epochSec = match ? Number(match[1]) : Number.NaN;
  if (!Number.isFinite(epochSec) || epochSec <= 0) return undefined;
  return new Date(epochSec * 1000).toISOString();
}

/** Map a Deezer track payload into OpenMix metadata. Exported for tests. */
export function mapDeezerTrack(raw: DeezerTrackRaw): TrackMetadata {
  const sourceTrackId = String(raw.id);
  return {
    id: makeTrackId('deezer', sourceTrackId),
    source: 'deezer',
    sourceTrackId,
    title: raw.title?.trim() || 'Unknown title',
    artist: raw.artist?.name?.trim() ?? '',
    album: raw.album?.title,
    durationSec: typeof raw.duration === 'number' ? raw.duration : undefined,
    artworkUrl: raw.album?.cover_xl ?? raw.album?.cover_medium,
    isrc: raw.isrc ?? undefined,
    license: PREVIEW_LICENSE,
    isPreview: true,
    sourceUrl: raw.link,
    explicit: raw.explicit_lyrics,
    bpmHint: typeof raw.bpm === 'number' && raw.bpm > 0 ? raw.bpm : undefined,
    gainHintDb: typeof raw.gain === 'number' ? raw.gain : undefined,
  };
}

export interface DeezerSourceOptions extends HttpOptions {
  baseUrl?: string;
}

export class DeezerSource implements TrackSource {
  readonly id = 'deezer';
  readonly displayName = 'Deezer (30s previews)';
  readonly capabilities: SourceCapabilities = {
    search: true,
    fullLength: false,
    previewsOnly: true,
    offlineDownload: false,
    requiresCredentials: false,
  };

  private readonly baseUrl: string;
  private readonly http: HttpOptions;

  constructor(options: DeezerSourceOptions = {}) {
    const { baseUrl = BASE_URL, ...http } = options;
    this.baseUrl = baseUrl;
    this.http = http;
  }

  async search(query: SearchQuery, signal?: AbortSignal): Promise<SearchResult> {
    const text = query.text.trim();
    if (!text) return { tracks: [] };
    const offset = Math.max(0, Math.trunc(query.offset ?? 0));
    const limit = Math.min(50, Math.max(1, Math.trunc(query.limit ?? 25)));
    const raw = await requestJson<DeezerSearchRaw>(`${this.baseUrl}/search`, {
      ...this.http,
      signal,
      params: { q: text, limit, index: offset },
    });
    const tracks = (raw.data ?? []).filter((track) => track.preview && track.readable !== false).map(mapDeezerTrack);
    const fetched = raw.data?.length ?? 0;
    return {
      tracks,
      total: raw.total,
      nextOffset: raw.next && fetched === limit ? offset + fetched : undefined,
    };
  }

  async getMetadata(sourceTrackId: string, signal?: AbortSignal): Promise<TrackMetadata> {
    const raw = await requestJson<DeezerTrackRaw>(`${this.baseUrl}/track/${encodeURIComponent(sourceTrackId)}`, {
      ...this.http,
      signal,
    });
    if (!raw || raw.id === undefined || raw.id === null || raw.id === 0) {
      throw new SourceHttpError(`Deezer track ${sourceTrackId} not found`);
    }
    return mapDeezerTrack(raw);
  }

  async getStreamUrl(sourceTrackId: string, signal?: AbortSignal): Promise<StreamHandle> {
    const raw = await requestJson<DeezerTrackRaw>(`${this.baseUrl}/track/${encodeURIComponent(sourceTrackId)}`, {
      ...this.http,
      signal,
    });
    if (!raw.preview) {
      throw new SourceHttpError(`Deezer track ${sourceTrackId} exposes no playable preview`);
    }
    return {
      url: raw.preview,
      mimeType: 'audio/mpeg',
      expiresAt: parseSignedExpiry(raw.preview),
      isPreview: true,
    };
  }
}
