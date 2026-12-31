import { describe, expect, it } from 'vitest';
import { DeezerSource, mapDeezerTrack, parseSignedExpiry } from '../src/deezer';
import type { FetchLike } from '../src/http';

/** Fixture shaped like a live `GET https://api.deezer.com/search` response. */
const SEARCH_BODY = {
  data: [
    {
      id: 136889400,
      readable: true,
      title: 'Starboy',
      isrc: 'USUG11600976',
      link: 'https://www.deezer.com/track/136889400',
      duration: 230,
      explicit_lyrics: true,
      preview: 'https://cdnt-preview.dzcdn.net/a.mp3?hdnea=exp=1798727803~acl=*~hmac=deadbeef',
      artist: { id: 1, name: 'The Weeknd', type: 'artist' },
      album: { id: 2, title: 'Starboy', cover_xl: 'https://cdn/1000.jpg', cover_medium: 'https://cdn/250.jpg' },
      type: 'track',
    },
    {
      id: 999,
      title: 'No Preview Here',
      artist: { name: 'Someone' },
      album: { title: 'X' },
      duration: 100,
    },
    {
      id: 998,
      title: 'Not Readable',
      readable: false,
      preview: 'https://cdnt-preview.dzcdn.net/b.mp3',
      artist: { name: 'Blocked' },
    },
  ],
  total: 1200,
  next: 'https://api.deezer.com/search?q=starboy&index=25',
};

const TRACK_BODY = {
  id: 3135556,
  title: 'Get Lucky',
  duration: 248,
  bpm: 116,
  gain: -5.3,
  preview: 'https://cdnt-preview.dzcdn.net/c.mp3?hdnea=exp=1800000000~acl=*',
  artist: { name: 'Daft Punk' },
  album: { title: 'Random Access Memories', cover_xl: 'https://cdn/ram.jpg' },
};

function captureFetch(body: unknown, status = 200): { fetch: FetchLike; urls: string[] } {
  const urls: string[] = [];
  return {
    urls,
    fetch: async (url) => {
      urls.push(url);
      return new Response(JSON.stringify(body), { status });
    },
  };
}

describe('parseSignedExpiry', () => {
  it('reads the hdnea exp claim', () => {
    const iso = parseSignedExpiry('https://cdn/preview.mp3?hdnea=exp=1798727803~acl=/preview.mp3*~hmac=abc');
    expect(iso).toBe(new Date(1798727803 * 1000).toISOString());
  });

  it('returns undefined for unsigned or malformed URLs', () => {
    expect(parseSignedExpiry(undefined)).toBeUndefined();
    expect(parseSignedExpiry('https://cdn/preview.mp3')).toBeUndefined();
    expect(parseSignedExpiry('https://cdn/preview.mp3?hdnea=exp=abc')).toBeUndefined();
  });
});

describe('mapDeezerTrack', () => {
  it('maps a live-shaped payload', () => {
    expect(mapDeezerTrack(SEARCH_BODY.data[0]!)).toEqual({
      id: 'deezer:136889400',
      source: 'deezer',
      sourceTrackId: '136889400',
      title: 'Starboy',
      artist: 'The Weeknd',
      album: 'Starboy',
      durationSec: 230,
      artworkUrl: 'https://cdn/1000.jpg',
      isrc: 'USUG11600976',
      license: expect.objectContaining({ kind: 'preview', allowsDownload: false, allowsRemix: false }),
      isPreview: true,
      sourceUrl: 'https://www.deezer.com/track/136889400',
      explicit: true,
      bpmHint: undefined,
      gainHintDb: undefined,
    });
  });

  it('falls back when optional fields are missing', () => {
    const mapped = mapDeezerTrack({ id: 5 });
    expect(mapped).toMatchObject({ title: 'Unknown title', artist: '', isPreview: true });
    expect(mapped.durationSec).toBeUndefined();
    expect(mapped.album).toBeUndefined();
  });
});

describe('DeezerSource', () => {
  const source = () => new DeezerSource({ fetch: captureFetch(SEARCH_BODY).fetch });

  it('declares itself preview-only', () => {
    expect(source().capabilities).toEqual({
      search: true,
      fullLength: false,
      previewsOnly: true,
      offlineDownload: false,
      requiresCredentials: false,
    });
  });

  it('searches with q/limit/index and keeps only playable tracks', async () => {
    const { fetch, urls } = captureFetch(SEARCH_BODY);
    const result = await new DeezerSource({ fetch }).search({ text: 'starboy', limit: 25, offset: 0 });
    expect(urls[0]).toBe('https://api.deezer.com/search?q=starboy&limit=25&index=0');
    expect(result.tracks.map((track) => track.id)).toEqual(['deezer:136889400']);
    expect(result.total).toBe(1200);
    expect(result.nextOffset).toBeUndefined();
  });

  it('reports a next offset when a full page came back', async () => {
    const { fetch } = captureFetch({ ...SEARCH_BODY, data: [SEARCH_BODY.data[0]] });
    const result = await new DeezerSource({ fetch }).search({ text: 'starboy', limit: 1 });
    expect(result.nextOffset).toBe(1);
  });

  it('skips the network for an empty query', async () => {
    let called = false;
    const fetch: FetchLike = async () => {
      called = true;
      return new Response('{}');
    };
    const result = await new DeezerSource({ fetch }).search({ text: '   ' });
    expect(result).toEqual({ tracks: [] });
    expect(called).toBe(false);
  });

  it('clamps the requested limit', async () => {
    const { fetch, urls } = captureFetch({ data: [] });
    await new DeezerSource({ fetch }).search({ text: 'x', limit: 500 });
    expect(urls[0]).toContain('limit=50');
  });

  it('fetches metadata for one track', async () => {
    const { fetch, urls } = captureFetch(TRACK_BODY);
    const metadata = await new DeezerSource({ fetch }).getMetadata('3135556');
    expect(urls[0]).toBe('https://api.deezer.com/track/3135556');
    expect(metadata).toMatchObject({
      id: 'deezer:3135556',
      title: 'Get Lucky',
      artist: 'Daft Punk',
      bpmHint: 116,
      gainHintDb: -5.3,
      isPreview: true,
    });
  });

  it('throws when the track id does not exist', async () => {
    const { fetch } = captureFetch({ error: { type: 'DataException', message: 'no data' } });
    await expect(new DeezerSource({ fetch }).getMetadata('0')).rejects.toThrow(/not found/);
  });

  it('resolves a signed preview URL with its expiry', async () => {
    const { fetch, urls } = captureFetch(TRACK_BODY);
    const stream = await new DeezerSource({ fetch }).getStreamUrl('3135556');
    expect(urls[0]).toBe('https://api.deezer.com/track/3135556');
    expect(stream).toEqual({
      url: TRACK_BODY.preview,
      mimeType: 'audio/mpeg',
      expiresAt: new Date(1800000000 * 1000).toISOString(),
      isPreview: true,
    });
  });

  it('throws when a track has no preview URL', async () => {
    const { fetch } = captureFetch({ id: 1, title: 'No preview' });
    await expect(new DeezerSource({ fetch }).getStreamUrl('1')).rejects.toThrow(/no playable preview/);
  });

  it('propagates an HTTP failure', async () => {
    const { fetch } = captureFetch({ message: 'Too Many Requests' }, 429);
    await expect(new DeezerSource({ fetch, retries: 0, sleep: async () => {} }).search({ text: 'x' })).rejects.toThrow(/HTTP 429/);
  });
});
