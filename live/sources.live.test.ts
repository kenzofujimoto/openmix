/**
 * Live verification of the source layer against the real world:
 * Deezer's public API over the network, and a real ffmpeg/ffprobe round trip.
 *
 * Excluded from `npm test`; run with `npm run test:live`.
 */
import { execFileSync } from 'node:child_process';
import { mkdtemp, stat } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';

import { SOURCE_PRIORITY, DeezerSource, LocalFolderSource, SourceRegistry, parseSignedExpiry } from '@openmix/sources';

describe('DeezerSource against api.deezer.com', () => {
  const registry = new SourceRegistry().register(new DeezerSource(), SOURCE_PRIORITY.deezer);

  it('searches, maps licences and returns a playable preview', async () => {
    const { tracks, failures } = await registry.searchAll({ text: 'daft punk get lucky', limit: 3 });
    expect(failures).toEqual([]);
    expect(tracks.length).toBeGreaterThan(0);

    const [track] = tracks;
    expect(track!.source).toBe('deezer');
    expect(track!.isPreview).toBe(true);
    expect(track!.license.kind).toBe('preview');
    expect(track!.license.allowsDownload).toBe(false);
    expect(track!.durationSec).toBeGreaterThan(30); // full length, even though audio is a clip

    const stream = await registry.getStreamUrl(track!.id);
    expect(stream.url).toMatch(/^https:\/\//);
    expect(stream.mimeType).toBe('audio/mpeg');
    expect(stream.isPreview).toBe(true);

    // The signed URL carries its own expiry; the cache layer depends on it.
    expect(stream.expiresAt).toBeDefined();
    expect(Date.parse(stream.expiresAt!)).toBeGreaterThan(Date.now());
    expect(parseSignedExpiry(stream.url)).toBe(stream.expiresAt);

    const partial = await fetch(stream.url, { headers: { range: 'bytes=0-4095' } });
    expect([200, 206]).toContain(partial.status);
    expect(partial.headers.get('content-type')).toMatch(/audio|octet-stream/);
    expect((await partial.arrayBuffer()).byteLength).toBeGreaterThan(0);
  });

  it('serves metadata for a known track id', async () => {
    const metadata = await registry.getMetadata('deezer:3135556');
    expect(metadata).toMatchObject({ source: 'deezer', title: expect.any(String), isPreview: true });
  });
});

describe('LocalFolderSource against a real ffmpeg file', () => {
  it('indexes, probes duration and exposes a file URL', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-live-'));
    const file = join(dir, 'Live Artist - Live Track.mp3');
    execFileSync('ffmpeg', ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'sine=frequency=440:duration=6', file]);

    const local = new LocalFolderSource({ root: dir });
    expect(await local.refresh()).toBe(1);

    const { tracks } = await local.search({ text: 'live track' });
    expect(tracks).toHaveLength(1);
    expect(tracks[0]).toMatchObject({ artist: 'Live Artist', title: 'Live Track', isPreview: false });
    expect(tracks[0]!.durationSec).toBeGreaterThanOrEqual(5);
    expect(tracks[0]!.durationSec).toBeLessThanOrEqual(7);

    const stream = await local.getStreamUrl(tracks[0]!.sourceTrackId);
    expect(stream.url).toBe(pathToFileURL(file).href);
    expect(stream.mimeType).toBe('audio/mpeg');

    // `fetch()` cannot read file: URLs (neither Node's undici nor a hardened
    // Chromium renderer), so the desktop shell must stream local audio through a
    // privileged custom protocol with byte-range support. Verified here by size.
    const info = await stat(file);
    expect(info.size).toBeGreaterThan(1000);
  });
});
