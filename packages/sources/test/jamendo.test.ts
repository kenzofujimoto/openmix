import { describe, expect, it } from 'vitest';
import { JamendoSource, mapJamendoTrack, parseCcLicense } from '../src/jamendo';
import type { FetchLike } from '../src/http';

/** Fixture shaped like a live `GET https://api.jamendo.com/v3.0/tracks/` response. */
const SUCCESS = {
  headers: { status: 'success', error_message: '' },
  results: [
    {
      id: '3825569',
      name: 'Neon Skyline',
      artist_id: '1234',
      artist_name: 'Aurora Fields',
      album_id: '99',
      album_name: 'Night Drive',
      duration: 214,
      audio: 'https://data.jamendo.com/track/3825569/mp32',
      audiodownload: 'https://data.jamendo.com/download/3825569/mp32',
      license_ccurl: 'https://creativecommons.org/licenses/by-nc-nd/3.0/',
      shareurl: 'https://www.jamendo.com/track/3825569/neon-skyline',
      album_image: 'https://usercontent.jamendo.com/album.jpg',
    },
    {
      id: '3825570',
      name: 'Silent Bloom',
      artist_name: 'Kit Marlowe',
      duration: '187',
      audiodownload: '',
      license_ccurl: 'https://creativecommons.org/licenses/by-sa/4.0/',
      shareurl: 'https://www.jamendo.com/track/3825570',
    },
  ],
};

function captureFetch(body: unknown): { fetch: FetchLike; urls: string[] } {
  const urls: string[] = [];
  return {
    urls,
    fetch: async (url) => {
      urls.push(url);
      return new Response(JSON.stringify(body), { status: 200 });
    },
  };
}

const source = (options = {}) => new JamendoSource({ clientId: 'test-client', ...options });

describe('parseCcLicense', () => {
  it('reads remix and commercial flags from the deed URL', () => {
    expect(parseCcLicense('https://creativecommons.org/licenses/by-nc-nd/3.0/', 'fallback')).toEqual({
      kind: 'cc',
      name: 'CC BY-NC-ND 3.0',
      url: 'https://creativecommons.org/licenses/by-nc-nd/3.0/',
      allowsDownload: true,
      allowsRemix: false,
      allowsCommercial: false,
    });
    expect(parseCcLicense('https://creativecommons.org/licenses/by/4.0/', 'fallback')).toMatchObject({
      name: 'CC BY 4.0',
      allowsRemix: true,
      allowsCommercial: true,
    });
    expect(parseCcLicense('https://creativecommons.org/licenses/by-nd/2.5/', 'fallback')).toMatchObject({
      allowsRemix: false,
      allowsCommercial: true,
    });
  });

  it('degrades to the most restrictive reading when the licence is missing', () => {
    expect(parseCcLicense(undefined, 'not stated')).toEqual({
      kind: 'cc',
      name: 'not stated',
      allowsDownload: false,
      allowsRemix: false,
      allowsCommercial: false,
    });
    expect(parseCcLicense('https://example.com/terms', 'not stated')).toMatchObject({
      name: 'not stated',
      url: 'https://example.com/terms',
      allowsRemix: false,
    });
  });
});

describe('mapJamendoTrack', () => {
  it('maps a full-length CC track with attribution', () => {
    const mapped = mapJamendoTrack(SUCCESS.results[0]!, 'mp32');
    expect(mapped).toMatchObject({
      id: 'jamendo:3825569',
      source: 'jamendo',
      sourceTrackId: '3825569',
      title: 'Neon Skyline',
      artist: 'Aurora Fields',
      album: 'Night Drive',
      durationSec: 214,
      artworkUrl: 'https://usercontent.jamendo.com/album.jpg',
      isPreview: false,
      sourceUrl: 'https://www.jamendo.com/track/3825569/neon-skyline',
      license: { allowsDownload: true, allowsRemix: false, allowsCommercial: false },
    });
    expect(mapped.attribution).toBe('"Neon Skyline" by Aurora Fields — Jamendo, CC BY-NC-ND 3.0');
  });

  it('accepts a string duration and a missing download URL', () => {
    const mapped = mapJamendoTrack(SUCCESS.results[1]!, 'ogg');
    expect(mapped.durationSec).toBe(187);
    // CC BY-SA carries no NC and no ND clause: commercial and remix-friendly.
    expect(mapped.license).toMatchObject({ name: 'CC BY-SA 4.0', allowsRemix: true, allowsCommercial: true });
    expect(mapped.attribution).toContain('Kit Marlowe');
  });
});

describe('JamendoSource', () => {
  it('requires a client id', () => {
    expect(() => new JamendoSource({ clientId: '  ' })).toThrow(/requires a client_id/);
  });

  it('declares full-length, downloadable, credential-backed capability', () => {
    expect(source().capabilities).toEqual({
      search: true,
      fullLength: true,
      previewsOnly: false,
      offlineDownload: true,
      requiresCredentials: true,
    });
  });

  it('builds the documented search URL', async () => {
    const { fetch, urls } = captureFetch(SUCCESS);
    const result = await source({ fetch }).search({ text: 'synthwave', limit: 20, offset: 40 });
    const url = new URL(urls[0]!);
    expect(url.origin + url.pathname).toBe('https://api.jamendo.com/v3.0/tracks/');
    expect(Object.fromEntries(url.searchParams)).toEqual({
      client_id: 'test-client',
      format: 'json',
      audioformat: 'mp32',
      audiodlformat: 'mp32',
      include: 'musicinfo licenses',
      search: 'synthwave',
      limit: '20',
      offset: '40',
      boost: 'popularity_total',
    });
    expect(result.tracks.map((track) => track.id)).toEqual(['jamendo:3825569']);
    expect(result.nextOffset).toBeUndefined();
  });

  it('adds commercial-safety and instrumental filters when configured', async () => {
    const { fetch, urls } = captureFetch({ headers: { status: 'success' }, results: [] });
    await source({ fetch, commercialSafeOnly: true, instrumentalOnly: true }).search({ text: 'x' });
    const params = new URL(urls[0]!).searchParams;
    expect(params.get('ccnc')).toBe('false');
    expect(params.get('ccnd')).toBe('false');
    expect(params.get('vocalinstrumental')).toBe('instrumental');
  });

  it('skips results without a stream URL and flags a full page', async () => {
    const { fetch } = captureFetch({ headers: { status: 'success' }, results: [SUCCESS.results[0]] });
    const result = await source({ fetch }).search({ text: 'x', limit: 1 });
    expect(result.tracks).toHaveLength(1);
    expect(result.nextOffset).toBe(1);
  });

  it('does not call the API for an empty query', async () => {
    let called = false;
    const fetch: FetchLike = async () => {
      called = true;
      return new Response('{}');
    };
    await expect(source({ fetch }).search({ text: '' })).resolves.toEqual({ tracks: [] });
    expect(called).toBe(false);
  });

  it('turns a failed API status into an error', async () => {
    const { fetch } = captureFetch({ headers: { status: 'failed', error_message: 'client_id unknown' }, results: [] });
    await expect(source({ fetch }).search({ text: 'x' })).rejects.toThrow(/client_id unknown/);
  });

  it('fetches one track by id for metadata and streams', async () => {
    const { fetch, urls } = captureFetch({ headers: { status: 'success' }, results: [SUCCESS.results[0]] });
    const jamendo = source({ fetch, audioFormat: 'flac' });
    await expect(jamendo.getMetadata('3825569')).resolves.toMatchObject({ id: 'jamendo:3825569' });
    const stream = await jamendo.getStreamUrl('3825569');
    expect(stream).toEqual({ url: 'https://data.jamendo.com/track/3825569/mp32', mimeType: 'audio/flac', isPreview: false });
    expect(new URL(urls.at(-1)!).searchParams.get('audioformat')).toBe('flac');
  });

  it('errors when the track is not found or has no audio', async () => {
    await expect(source({ fetch: captureFetch({ headers: { status: 'success' }, results: [] }).fetch }).getStreamUrl('1')).rejects.toThrow(
      /not found/,
    );
    await expect(
      source({ fetch: captureFetch({ headers: { status: 'success' }, results: [{ id: 1, name: 'No audio' }] }).fetch }).getStreamUrl('1'),
    ).rejects.toThrow(/no stream URL/);
  });
});
