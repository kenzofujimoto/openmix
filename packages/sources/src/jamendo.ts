/**
 * Jamendo API source: full-length Creative Commons tracks (legal tier).
 *
 * Jamendo requires a `client_id` from https://devportal.jamendo.com/ and its API
 * terms require crediting the artist and Jamendo with a link to the track page,
 * so every mapped track carries `attribution` and `sourceUrl`, and the UI must
 * show them. The API terms themselves are free for non-commercial use only
 * (commercial use needs a Jamendo licence) — see docs/LEGAL.md.
 *
 * Stems caveat: a CC track still needs checking against its specific licence.
 * CC-BY / CC-BY-SA allow derivative works, CC-BY-ND and CC-BY-NC-ND do not, so
 * `license.allowsRemix` drives whether publishing an extracted acapella is ok.
 */

import {
  makeTrackId,
  type LicenseInfo,
  type SearchQuery,
  type SearchResult,
  type SourceCapabilities,
  type StreamHandle,
  type TrackMetadata,
  type TrackSource,
} from '@openmix/core';
import { requestJson, SourceHttpError, type HttpOptions, type QueryParams } from './http';

const BASE_URL = 'https://api.jamendo.com/v3.0';
const MAX_LIMIT = 200;

export type JamendoAudioFormat = 'mp31' | 'mp32' | 'ogg' | 'flac';

const MIME_BY_FORMAT: Record<JamendoAudioFormat, string> = {
  mp31: 'audio/mpeg',
  mp32: 'audio/mpeg',
  ogg: 'audio/ogg',
  flac: 'audio/flac',
};

interface JamendoTrackRaw {
  id: string | number;
  name?: string;
  artist_name?: string;
  album_name?: string;
  duration?: number | string;
  audio?: string;
  audiodownload?: string;
  license_ccurl?: string;
  shareurl?: string;
  album_image?: string;
  image?: string;
}

interface JamendoResponseRaw {
  headers?: { status?: string; error_message?: string };
  results?: JamendoTrackRaw[];
}

/**
 * Turn a Creative Commons deed URL into license flags.
 * Unknown or missing URLs degrade to the most restrictive reading.
 */
export function parseCcLicense(url: string | undefined, fallbackName: string): LicenseInfo {
  const match = url ? /creativecommons\.org\/licenses\/([a-z-]+)\/([0-9.]+)/i.exec(url) : null;
  if (!match) {
    return {
      kind: 'cc',
      name: fallbackName,
      ...(url ? { url } : {}),
      allowsDownload: false,
      allowsRemix: false,
      allowsCommercial: false,
    };
  }
  const tags = (match[1] as string).split('-');
  const name = `CC ${tags[0]!.toUpperCase()}${tags.slice(1).map((tag) => `-${tag.toUpperCase()}`).join('')} ${match[2]}`;
  return {
    kind: 'cc',
    name,
    url,
    allowsDownload: true,
    // ND (no derivatives) forbids publishing an acapella/stem edit.
    allowsRemix: !tags.includes('nd'),
    allowsCommercial: !tags.includes('nc'),
  };
}

function toSeconds(duration: JamendoTrackRaw['duration']): number | undefined {
  if (typeof duration === 'number' && Number.isFinite(duration)) return duration;
  const parsed = Number(duration);
  return Number.isFinite(parsed) ? parsed : undefined;
}

/** Exported for tests and for the import pipeline. */
export function mapJamendoTrack(raw: JamendoTrackRaw, audioFormat: JamendoAudioFormat): TrackMetadata {
  const sourceTrackId = String(raw.id);
  const artist = raw.artist_name?.trim() ?? '';
  const title = raw.name?.trim() || 'Unknown title';
  const license = parseCcLicense(raw.license_ccurl, 'Creative Commons (licence not stated)');
  const sourceUrl = raw.shareurl ?? `https://www.jamendo.com/track/${sourceTrackId}`;
  return {
    id: makeTrackId('jamendo', sourceTrackId),
    source: 'jamendo',
    sourceTrackId,
    title,
    artist,
    album: raw.album_name,
    durationSec: toSeconds(raw.duration),
    artworkUrl: raw.album_image ?? raw.image,
    // Download is only offered when the API returned a download URL.
    license: { ...license, allowsDownload: Boolean(raw.audiodownload) || license.allowsDownload },
    isPreview: false,
    sourceUrl,
    attribution: `"${title}" by ${artist || 'unknown artist'} — Jamendo, ${license.name}`,
  };
}

export interface JamendoSourceOptions extends HttpOptions {
  /** Client ID from https://devportal.jamendo.com/ (required by Jamendo). */
  clientId: string;
  baseUrl?: string;
  audioFormat?: JamendoAudioFormat;
  /**
   * When true, filter out non-commercial and no-derivatives licences so the
   * result set is safe for a paid/streamed DJ set. Off by default: personal use
   * of CC-NC material is fine and the UI shows the licence instead.
   */
  commercialSafeOnly?: boolean;
  /** Ask for instrumental-only material (useful for backing tracks). */
  instrumentalOnly?: boolean;
}

export class JamendoSource implements TrackSource {
  readonly id = 'jamendo';
  readonly displayName = 'Jamendo (Creative Commons)';
  readonly capabilities: SourceCapabilities = {
    search: true,
    fullLength: true,
    previewsOnly: false,
    offlineDownload: true,
    requiresCredentials: true,
  };

  private readonly baseUrl: string;
  private readonly http: HttpOptions;

  constructor(private readonly options: JamendoSourceOptions) {
    if (!options.clientId.trim()) {
      throw new Error('JamendoSource requires a client_id. Create one at https://devportal.jamendo.com/');
    }
    const { baseUrl = BASE_URL, ...http } = options;
    this.baseUrl = baseUrl;
    this.http = http;
  }

  private get audioFormat(): JamendoAudioFormat {
    return this.options.audioFormat ?? 'mp32';
  }

  private baseParams(): QueryParams {
    return {
      client_id: this.options.clientId,
      format: 'json',
      audioformat: this.audioFormat,
      audiodlformat: this.audioFormat,
      include: 'musicinfo licenses',
      ...(this.options.commercialSafeOnly ? { ccnc: 'false', ccnd: 'false' } : {}),
      ...(this.options.instrumentalOnly ? { vocalinstrumental: 'instrumental' } : {}),
    };
  }

  private async request<T>(path: string, params: QueryParams, signal?: AbortSignal): Promise<T> {
    const body = await requestJson<T & JamendoResponseRaw>(`${this.baseUrl}${path}`, {
      ...this.http,
      signal,
      params: { ...this.baseParams(), ...params },
    });
    const status = body.headers?.status;
    if (status && status !== 'success') {
      throw new SourceHttpError(`Jamendo error: ${body.headers?.error_message ?? status}`);
    }
    return body;
  }

  async search(query: SearchQuery, signal?: AbortSignal): Promise<SearchResult> {
    const text = query.text.trim();
    if (!text) return { tracks: [] };
    const offset = Math.max(0, Math.trunc(query.offset ?? 0));
    const limit = Math.min(MAX_LIMIT, Math.max(1, Math.trunc(query.limit ?? 20)));
    const body = await this.request<{ results?: JamendoTrackRaw[] }>(
      '/tracks/',
      { search: text, limit, offset, boost: 'popularity_total' },
      signal,
    );
    const results = body.results ?? [];
    return {
      tracks: results.filter((track) => track.audio).map((track) => mapJamendoTrack(track, this.audioFormat)),
      nextOffset: results.length === limit ? offset + limit : undefined,
    };
  }

  async getMetadata(sourceTrackId: string, signal?: AbortSignal): Promise<TrackMetadata> {
    const raw = await this.fetchTrack(sourceTrackId, signal);
    return mapJamendoTrack(raw, this.audioFormat);
  }

  async getStreamUrl(sourceTrackId: string, signal?: AbortSignal): Promise<StreamHandle> {
    const raw = await this.fetchTrack(sourceTrackId, signal);
    if (!raw.audio) {
      throw new SourceHttpError(`Jamendo track ${sourceTrackId} returned no stream URL`);
    }
    return { url: raw.audio, mimeType: MIME_BY_FORMAT[this.audioFormat], isPreview: false };
  }

  private async fetchTrack(sourceTrackId: string, signal?: AbortSignal): Promise<JamendoTrackRaw> {
    const body = await this.request<{ results?: JamendoTrackRaw[] }>('/tracks/', { id: sourceTrackId }, signal);
    const track = body.results?.[0];
    if (!track) throw new SourceHttpError(`Jamendo track ${sourceTrackId} not found`);
    return track;
  }
}
