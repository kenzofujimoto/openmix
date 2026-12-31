/**
 * OPTIONAL yt-dlp bridge (grey zone — disabled by default).
 *
 * WHY THIS EXISTS
 *   yt-dlp is a widely distributed open-source downloader. This class wraps the
 *   binary for a URL the *user* supplies; OpenMix ships no catalog search that
 *   rips a mainstream catalogue and no code that bypasses an access control.
 *
 * WHAT IT VIOLATES
 *   Downloading audio from a streaming service almost always breaches that
 *   service's Terms of Service (YouTube ToS §"Reincorporation of Content"), and
 *   copying a commercially released track is copyright infringement unless a
 *   local exception covers it (private-copy exceptions vary by country).
 *
 * WHAT TO USE INSTEAD FOR COMMERCIAL/REDAISTRIBUTION USE
 *   - The user's own purchased files, through LocalFolderSource.
 *   - JamendoSource / Free Music Archive: full-length Creative Commons audio,
 *     with licences that actually permit stems and remixing.
 *   - Licensed DJ pools (Beatport DJ, Beatsource, Tidal DJ, SoundiX) — paid, and
 *     the only clean path to mainstream catalogue playback.
 *
 * NOT IMPLEMENTED, ON PURPOSE
 *   - `spotify-free-api-player` (drives Spotify with browser cookies): handling
 *     another party's session cookies and defeating the Premium gate is an access
 *     control bypass. Out of scope.
 *   - `librespot` as a free Premium-equivalent stream source: same reason. It is
 *     legitimate for a user's own purchased/uploaded content; wiring it up to
 *     stream the catalogue without Premium is not something this app does.
 *   - DRM removal of any kind.
 *
 * Enabling it requires BOTH `enabled: true` here and the `OPENMIX_ALLOW_YTDLP=1`
 * environment variable, so it can never be switched on by a stale config file.
 */

import { execFile } from 'node:child_process';
import { promisify } from 'node:util';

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
import { SourceHttpError } from './http';

const execFileAsync = promisify(execFile);

const UNKNOWN_LICENSE: LicenseInfo = {
  kind: 'unknown',
  name: 'Licence unknown — verify before use',
  allowsDownload: false,
  allowsRemix: false,
  allowsCommercial: false,
};

export const YTDLP_ENV_FLAG = 'OPENMIX_ALLOW_YTDLP';

interface YtdlpInfoRaw {
  id?: string;
  title?: string;
  uploader?: string;
  channel?: string;
  duration?: number;
  webpage_url?: string;
  format?: string;
  url?: string;
}

/** Injectable command runner, so tests never spawn a real binary. */
export type RunCommand = (bin: string, args: readonly string[]) => Promise<{ stdout: string; stderr: string }>;

const defaultRun: RunCommand = async (bin, args) => {
  const { stdout, stderr } = await execFileAsync(bin, [...args], { windowsHide: true, maxBuffer: 16 * 1024 * 1024 });
  return { stdout, stderr };
};

export interface YtdlpSourceOptions {
  /** Must be true, and `OPENMIX_ALLOW_YTDLP=1` must also be set. */
  enabled?: boolean;
  binary?: string;
  /** Readable label for the site the URLs come from. */
  siteLabel?: string;
  env?: Record<string, string | undefined>;
  run?: RunCommand;
  /** Overrides `isPreview` when the source only offers clips. */
  previewsOnly?: boolean;
}

export class YtdlpSource implements TrackSource {
  readonly id: string;
  readonly displayName: string;
  readonly capabilities: SourceCapabilities;

  private readonly binary: string;
  private readonly run: RunCommand;
  private readonly previewsOnly: boolean;

  constructor(options: YtdlpSourceOptions = {}) {
    const env = options.env ?? process.env;
    if (!options.enabled || env[YTDLP_ENV_FLAG] !== '1') {
      throw new SourceHttpError(
        'The yt-dlp bridge is disabled. It downloads third-party catalogue audio, which breaches the source ' +
          'service ToS and usually copyright law unless you own the material. Set enabled: true and ' +
          `${YTDLP_ENV_FLAG}=1 only for content you are licensed to use. See docs/LEGAL.md.`,
      );
    }
    const site = (options.siteLabel ?? 'yt-dlp').trim() || 'yt-dlp';
    // Source ids must not contain a colon: `parseTrackId` splits global ids on it.
    this.id = `ytdlp-${site.toLowerCase().replace(/[^a-z0-9]+/g, '-')}`;
    this.displayName = `${site} (yt-dlp bridge, grey zone)`;
    this.binary = options.binary ?? 'yt-dlp';
    this.run = options.run ?? defaultRun;
    this.previewsOnly = options.previewsOnly ?? false;
    this.capabilities = {
      // No catalog search: only URLs the user pastes or imports deliberately.
      search: false,
      fullLength: !this.previewsOnly,
      previewsOnly: this.previewsOnly,
      offlineDownload: false,
      requiresCredentials: false,
    };
  }

  async search(_query: SearchQuery, _signal?: AbortSignal): Promise<SearchResult> {
    throw new SourceHttpError(
      'The yt-dlp bridge intentionally exposes no catalog search. Pass a specific URL you are allowed to use.',
    );
  }

  private async info(sourceTrackId: string): Promise<YtdlpInfoRaw> {
    if (!/^https?:\/\//i.test(sourceTrackId)) {
      throw new SourceHttpError(`Expected an http(s) URL, got: ${sourceTrackId}`);
    }
    let stdout: string;
    try {
      // Metadata only: `-J` (dump single JSON) never writes an audio file.
      ({ stdout } = await this.run(this.binary, ['-J', '--no-playlist', sourceTrackId]));
    } catch (error) {
      const message = error instanceof Error ? error.message : String(error);
      throw new SourceHttpError(`yt-dlp failed: ${message}`, { retryable: false });
    }
    const trimmed = stdout.trim();
    if (!trimmed) throw new SourceHttpError('yt-dlp returned no metadata');
    try {
      return JSON.parse(trimmed) as YtdlpInfoRaw;
    } catch {
      throw new SourceHttpError('yt-dlp returned unparseable metadata');
    }
  }

  async getMetadata(sourceTrackId: string): Promise<TrackMetadata> {
    const info = await this.info(sourceTrackId);
    return {
      id: makeTrackId(this.id, sourceTrackId),
      source: this.id,
      sourceTrackId,
      title: info.title?.trim() || 'Unknown title',
      artist: (info.uploader ?? info.channel ?? '').trim(),
      durationSec: typeof info.duration === 'number' ? info.duration : undefined,
      sourceUrl: info.webpage_url ?? sourceTrackId,
      license: UNKNOWN_LICENSE,
      isPreview: this.previewsOnly,
      attribution: 'Source and licence unverified — check before performing or publishing.',
    };
  }

  /**
   * Resolves the audio stream URL reported by yt-dlp. OpenMix plays it from the
   * cache tier; it never writes extracted audio into the user's music folder.
   */
  async getStreamUrl(sourceTrackId: string): Promise<StreamHandle> {
    const info = await this.info(sourceTrackId);
    const url = info.url;
    if (!url) throw new SourceHttpError('yt-dlp returned no streamable URL');
    return {
      url,
      mimeType: /ogg/i.test(info.format ?? '') ? 'audio/ogg' : 'audio/mpeg',
      isPreview: this.previewsOnly,
    };
  }
}
