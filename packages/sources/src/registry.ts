/**
 * Source registry: multi-provider search aggregation and id resolution.
 *
 * Rules that matter for the rest of the app:
 *  - One provider failing (rate limit, dead instance) never fails the search:
 *    its error is reported alongside the results that did come back.
 *  - Sources are consulted in priority order and results keep that order, so the
 *    legal/clean sources win ties. Duplicates are collapsed by ISRC.
 *  - Global track ids are `${source}:${sourceTrackId}`; everything downstream
 *    (library, cache, pipeline) stores the global id.
 */

import { parseTrackId, type SearchQuery, type SourceId, type StreamHandle, type TrackMetadata, type TrackSource } from '@openmix/core';

export const SOURCE_PRIORITY = {
  local: 0,
  jamendo: 10,
  deezer: 20,
  /** Grey-zone bridges sort last: they are opt-in and unlicensed. */
  greyZone: 100,
} as const;

export interface RegisteredSource {
  source: TrackSource;
  priority: number;
}

export interface SourceSearchFailure {
  source: SourceId;
  message: string;
}

export interface AggregatedSearchResult {
  tracks: TrackMetadata[];
  failures: SourceSearchFailure[];
}

export interface SearchAllOptions {
  /** Restrict to these source ids (registry priority order is preserved). */
  sources?: SourceId[];
  signal?: AbortSignal;
  /** Per-source timeout; a source that exceeds it is reported as a failure. */
  perSourceTimeoutMs?: number;
}

function errorMessage(error: unknown): string {
  if (error instanceof Error) return error.message;
  return String(error);
}

export class SourceRegistry {
  private readonly entries = new Map<SourceId, RegisteredSource>();

  /** Register a provider. Lower priority is consulted first. */
  register(source: TrackSource, priority: number = SOURCE_PRIORITY.greyZone): this {
    if (this.entries.has(source.id)) {
      throw new Error(`Source already registered: ${source.id}`);
    }
    this.entries.set(source.id, { source, priority });
    return this;
  }

  unregister(sourceId: SourceId): boolean {
    return this.entries.delete(sourceId);
  }

  /** Registered sources, lowest priority number first. */
  list(): RegisteredSource[] {
    return [...this.entries.values()].sort((a, b) => a.priority - b.priority || a.source.id.localeCompare(b.source.id));
  }

  get(sourceId: SourceId): TrackSource | undefined {
    return this.entries.get(sourceId)?.source;
  }

  /** Sources that can search and, optionally, serve full-length audio. */
  searchableSources(fullLengthOnly = false): TrackSource[] {
    return this.list()
      .filter(({ source }) => source.capabilities.search && (!fullLengthOnly || !source.capabilities.previewsOnly))
      .map(({ source }) => source);
  }

  /**
   * Search every capable provider in parallel and merge.
   * Results are ordered by source priority and de-duplicated by ISRC.
   */
  async searchAll(query: SearchQuery, options: SearchAllOptions = {}): Promise<AggregatedSearchResult> {
    const wanted = options.sources ? new Set(options.sources) : null;
    const targets = this.list().filter(
      ({ source }) => source.capabilities.search && (!wanted || wanted.has(source.id)),
    );

    // searchOne never rejects: provider failures become reported errors.
    const settled = await Promise.all(
      targets.map(async ({ source }) => ({ source, outcome: await this.searchOne(source, query, options) })),
    );

    const tracks: TrackMetadata[] = [];
    const failures: SourceSearchFailure[] = [];
    const seenIsrc = new Set<string>();

    for (const { source, outcome } of settled) {
      if (outcome.error) {
        failures.push({ source: source.id, message: outcome.error });
        continue;
      }
      for (const track of outcome.tracks) {
        if (track.isrc) {
          if (seenIsrc.has(track.isrc)) continue;
          seenIsrc.add(track.isrc);
        }
        tracks.push(track);
      }
    }

    const limit = query.limit;
    return { tracks: limit === undefined ? tracks : tracks.slice(0, Math.max(0, limit)), failures };
  }

  private async searchOne(
    source: TrackSource,
    query: SearchQuery,
    options: SearchAllOptions,
  ): Promise<{ tracks: TrackMetadata[]; error?: string }> {
    const signals: AbortSignal[] = [];
    if (options.signal) signals.push(options.signal);
    if (options.perSourceTimeoutMs) signals.push(AbortSignal.timeout(options.perSourceTimeoutMs));
    const signal = signals.length === 0 ? undefined : AbortSignal.any(signals);
    try {
      const result = await source.search({ ...query, limit: undefined }, signal);
      return { tracks: result.tracks };
    } catch (error) {
      return { tracks: [], error: errorMessage(error) };
    }
  }

  /** Split a global id and return the owning source. */
  resolve(trackId: string): { source: TrackSource; sourceTrackId: string } {
    const { source, sourceTrackId } = parseTrackId(trackId);
    const registered = this.get(source);
    if (!registered) throw new Error(`No registered source for track id: ${trackId}`);
    return { source: registered, sourceTrackId };
  }

  async getMetadata(trackId: string, signal?: AbortSignal): Promise<TrackMetadata> {
    const { source, sourceTrackId } = this.resolve(trackId);
    return source.getMetadata(sourceTrackId, signal);
  }

  async getStreamUrl(trackId: string, signal?: AbortSignal): Promise<StreamHandle> {
    const { source, sourceTrackId } = this.resolve(trackId);
    return source.getStreamUrl(sourceTrackId, signal);
  }
}
