import { describe, expect, it } from 'vitest';
import type { SearchQuery, TrackMetadata, TrackSource } from '@openmix/core';
import { SOURCE_PRIORITY, SourceRegistry } from '../src/registry';

const track = (overrides: Partial<TrackMetadata> = {}): TrackMetadata => ({
  id: 'x:1',
  source: 'x',
  sourceTrackId: '1',
  title: 'T',
  artist: 'A',
  license: { kind: 'unknown', name: 'unknown', allowsDownload: false, allowsRemix: false },
  isPreview: false,
  ...overrides,
});

interface FakeOptions {
  failing?: boolean;
  previewsOnly?: boolean;
  search?: boolean;
  delayMs?: number;
  seen?: SearchQuery[];
}

const fakeSource = (id: string, tracks: TrackMetadata[] = [], options: FakeOptions = {}): TrackSource => ({
  id,
  displayName: id,
  capabilities: {
    search: options.search ?? true,
    fullLength: !(options.previewsOnly ?? false),
    previewsOnly: options.previewsOnly ?? false,
    offlineDownload: false,
    requiresCredentials: false,
  },
  async search(query, signal) {
    options.seen?.push(query);
    if (options.delayMs) await new Promise((resolve) => setTimeout(resolve, options.delayMs));
    signal?.throwIfAborted();
    if (options.failing) throw new Error(`${id} exploded`);
    return { tracks };
  },
  async getMetadata(sourceTrackId) {
    return track({ id: `${id}:${sourceTrackId}`, source: id, sourceTrackId });
  },
  async getStreamUrl(sourceTrackId) {
    return { url: `https://stream.test/${id}/${sourceTrackId}`, mimeType: 'audio/mpeg', isPreview: false };
  },
});

describe('SourceRegistry registration', () => {
  it('lists sources in priority order, with an alphabetical tiebreak', () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('deezer'), SOURCE_PRIORITY.deezer);
    registry.register(fakeSource('local'), SOURCE_PRIORITY.local);
    registry.register(fakeSource('c-tie'), 5);
    registry.register(fakeSource('a-tie'), 5);
    expect(registry.list().map(({ source }) => source.id)).toEqual(['local', 'a-tie', 'c-tie', 'deezer']);
    expect(registry.get('deezer')?.id).toBe('deezer');
    expect(registry.get('nope')).toBeUndefined();
    expect(registry.unregister('deezer')).toBe(true);
    expect(registry.unregister('deezer')).toBe(false);
  });

  it('rejects duplicate ids and defaults to grey-zone priority', () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('local'), SOURCE_PRIORITY.local);
    registry.register(fakeSource('bridge'));
    expect(() => registry.register(fakeSource('local'))).toThrow(/already registered/);
    expect(registry.list().map(({ source }) => source.id)).toEqual(['local', 'bridge']);
  });

  it('filters sources by capability', () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('a'), SOURCE_PRIORITY.local);
    registry.register(fakeSource('b', [], { previewsOnly: true }), SOURCE_PRIORITY.deezer);
    registry.register(fakeSource('c', [], { search: false }), SOURCE_PRIORITY.jamendo);
    expect(registry.searchableSources().map((s) => s.id)).toEqual(['a', 'b']);
    expect(registry.searchableSources(true).map((s) => s.id)).toEqual(['a']);
  });
});

describe('SourceRegistry.searchAll', () => {
  it('merges results from every searchable source in priority order', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('deezer', [track({ id: 'deezer:2', source: 'deezer' })]), SOURCE_PRIORITY.deezer);
    registry.register(fakeSource('local', [track({ id: 'local:1', source: 'local' })]), SOURCE_PRIORITY.local);
    registry.register(fakeSource('quiet'), SOURCE_PRIORITY.jamendo);
    const result = await registry.searchAll({ text: 'x' });
    expect(result.tracks.map((t) => t.id)).toEqual(['local:1', 'deezer:2']);
    expect(result.failures).toEqual([]);
  });

  it('reports a failing source without losing the healthy ones', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('broken', [], { failing: true }), SOURCE_PRIORITY.local);
    registry.register(fakeSource('good', [track({ id: 'good:1', source: 'good' })]), SOURCE_PRIORITY.deezer);
    const result = await registry.searchAll({ text: 'x' });
    expect(result.tracks.map((t) => t.id)).toEqual(['good:1']);
    expect(result.failures).toEqual([{ source: 'broken', message: 'broken exploded' }]);
  });

  it('treats a slow source as a failure when perSourceTimeoutMs is set', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('slow', [track({ id: 'slow:1' })], { delayMs: 200 }), SOURCE_PRIORITY.local);
    registry.register(fakeSource('fast', [track({ id: 'fast:1', source: 'fast' })]), SOURCE_PRIORITY.deezer);
    const result = await registry.searchAll({ text: 'x' }, { perSourceTimeoutMs: 15 });
    expect(result.tracks.map((t) => t.id)).toEqual(['fast:1']);
    expect(result.failures.map((f) => f.source)).toEqual(['slow']);
  });

  it('de-duplicates by ISRC and keeps the higher-priority copy', async () => {
    const registry = new SourceRegistry();
    registry.register(
      fakeSource('local', [track({ id: 'local:9', source: 'local', isrc: 'USX1', title: 'Local copy' })]),
      SOURCE_PRIORITY.local,
    );
    registry.register(
      fakeSource('deezer', [
        track({ id: 'deezer:9', source: 'deezer', isrc: 'USX1', title: 'Stream copy' }),
        track({ id: 'deezer:10', source: 'deezer', isrc: 'USY2' }),
      ]),
      SOURCE_PRIORITY.deezer,
    );
    const result = await registry.searchAll({ text: 'x' });
    expect(result.tracks.map((t) => t.id)).toEqual(['local:9', 'deezer:10']);
  });

  it('caps the merged list at the requested limit', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('a', [track({ id: 'a:1' }), track({ id: 'a:2' })]), SOURCE_PRIORITY.local);
    registry.register(fakeSource('b', [track({ id: 'b:3', source: 'b' })]), SOURCE_PRIORITY.deezer);
    expect((await registry.searchAll({ text: 'x', limit: 2 })).tracks.map((t) => t.id)).toEqual(['a:1', 'a:2']);
    expect((await registry.searchAll({ text: 'x', limit: 0 })).tracks).toEqual([]);
  });

  it('only queries the requested source ids', async () => {
    const registry = new SourceRegistry();
    const seenA: SearchQuery[] = [];
    const seenB: SearchQuery[] = [];
    registry.register(fakeSource('a', [], { seen: seenA }), SOURCE_PRIORITY.local);
    registry.register(fakeSource('b', [], { seen: seenB }), SOURCE_PRIORITY.deezer);
    await registry.searchAll({ text: 'x' }, { sources: ['b'] });
    expect(seenA).toHaveLength(0);
    expect(seenB).toHaveLength(1);
  });

  it('asks each source for its own page size and paginates locally', async () => {
    const registry = new SourceRegistry();
    const seen: SearchQuery[] = [];
    registry.register(fakeSource('a', [], { seen }), SOURCE_PRIORITY.local);
    await registry.searchAll({ text: 'x', limit: 30, offset: 10 });
    expect(seen[0]).toMatchObject({ text: 'x', offset: 10, limit: undefined });
  });

  it('propagates a caller abort as a reported failure', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('slow', [track({ id: 'slow:1' })], { delayMs: 200 }), SOURCE_PRIORITY.local);
    const controller = new AbortController();
    const pending = registry.searchAll({ text: 'x' }, { signal: controller.signal });
    controller.abort();
    const result = await pending;
    expect(result.tracks).toEqual([]);
    expect(result.failures.map((f) => f.source)).toEqual(['slow']);
  });
});

describe('SourceRegistry id resolution', () => {
  it('routes a global track id to its source', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('deezer'), SOURCE_PRIORITY.deezer);
    registry.register(fakeSource('local'), SOURCE_PRIORITY.local);
    expect(registry.resolve('deezer:42').source.id).toBe('deezer');
    expect(registry.resolve('deezer:42').sourceTrackId).toBe('42');
    expect(registry.resolve('local:C:\\Music\\a.mp3').sourceTrackId).toBe('C:\\Music\\a.mp3');
    await expect(registry.getMetadata('deezer:42')).resolves.toMatchObject({ id: 'deezer:42', source: 'deezer' });
    await expect(registry.getStreamUrl('deezer:42')).resolves.toEqual({
      url: 'https://stream.test/deezer/42',
      mimeType: 'audio/mpeg',
      isPreview: false,
    });
  });

  it('fails loudly for unknown or malformed ids', async () => {
    const registry = new SourceRegistry();
    registry.register(fakeSource('deezer'), SOURCE_PRIORITY.deezer);
    expect(() => registry.resolve('missing:1')).toThrow(/No registered source/);
    await expect(registry.getMetadata('missing:1')).rejects.toThrow(/No registered source/);
    await expect(registry.getStreamUrl('garbage')).rejects.toThrow(/Invalid track id/);
  });
});
