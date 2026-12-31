import { describe, expect, it } from 'vitest';
import { YtdlpSource, YTDLP_ENV_FLAG, type RunCommand } from '../src/ytdlp';

const INFO = {
  id: 'abc123',
  title: 'Live Set 2026',
  uploader: 'Some Channel',
  duration: 3600,
  webpage_url: 'https://media.example.test/watch/abc123',
  url: 'https://cdn.example.test/audio.m4s',
  format: 'm4a audio',
};

const runReturning = (payload: unknown, calls: string[][] = []): RunCommand => async (_bin, args) => {
  calls.push([...args]);
  return { stdout: `${JSON.stringify(payload)}\n`, stderr: '' };
};

const enabledOptions = (options: Parameters<typeof makeSource>[0] = {}) => makeSource(options);

function makeSource(options: { run?: RunCommand; env?: Record<string, string | undefined>; enabled?: boolean } = {}) {
  return new YtdlpSource({
    enabled: options.enabled ?? true,
    env: { [YTDLP_ENV_FLAG]: '1', ...options.env },
    run: options.run,
    siteLabel: 'example media',
  });
}

describe('YtdlpSource gating', () => {
  it('refuses to construct without the env flag', () => {
    expect(() => new YtdlpSource({ enabled: true, env: {} })).toThrow(/yt-dlp bridge is disabled/);
    expect(() => new YtdlpSource({ enabled: true, env: { [YTDLP_ENV_FLAG]: '0' } })).toThrow(/yt-dlp bridge is disabled/);
    expect(() => new YtdlpSource({ enabled: false, env: { [YTDLP_ENV_FLAG]: '1' } })).toThrow(/yt-dlp bridge is disabled/);
  });

  it('constructs only when both gates are open, and names itself per site', () => {
    const source = enabledOptions();
    expect(source.id).toBe('ytdlp-example-media');
    expect(source.displayName).toContain('grey zone');
    // No catalog search by design.
    expect(source.capabilities).toEqual({
      search: false,
      fullLength: true,
      previewsOnly: false,
      offlineDownload: false,
      requiresCredentials: false,
    });
  });

  it('rejects search calls instead of ripping a catalogue', async () => {
    await expect(enabledOptions().search({ text: 'daft punk' })).rejects.toThrow(/no catalog search/);
  });

  it('marks clip-only bridges as previews', () => {
    const source = new YtdlpSource({
      enabled: true,
      env: { [YTDLP_ENV_FLAG]: '1' },
      previewsOnly: true,
      run: runReturning(INFO),
    });
    expect(source.capabilities).toMatchObject({ fullLength: false, previewsOnly: true });
  });
});

describe('YtdlpSource mapping', () => {
  it('reads metadata from the last JSON line and passes the URL through', async () => {
    const calls: string[][] = [];
    const source = makeSource({ run: runReturning(INFO, calls) });
    const metadata = await source.getMetadata('https://media.example.test/watch/abc123');
    expect(metadata).toMatchObject({
      id: 'ytdlp-example-media:https://media.example.test/watch/abc123',
      source: 'ytdlp-example-media',
      title: 'Live Set 2026',
      artist: 'Some Channel',
      durationSec: 3600,
      sourceUrl: 'https://media.example.test/watch/abc123',
      isPreview: false,
      license: { kind: 'unknown', allowsRemix: false },
    });
    expect(metadata.attribution).toMatch(/unverified/);
    expect(calls[0]).toEqual(['-J', '--no-playlist', 'https://media.example.test/watch/abc123']);
  });

  it('falls back to the channel name and tolerates a missing uploader', async () => {
    const source = makeSource({ run: runReturning({ id: '1', title: 'X', channel: 'DJ Foo' }) });
    const metadata = await source.getMetadata('https://media.example.test/watch/1');
    expect(metadata.artist).toBe('DJ Foo');
    expect(metadata.durationSec).toBeUndefined();
  });

  it('resolves a stream URL', async () => {
    const source = makeSource({ run: runReturning(INFO) });
    await expect(source.getStreamUrl('https://media.example.test/watch/abc123')).resolves.toEqual({
      url: 'https://cdn.example.test/audio.m4s',
      mimeType: 'audio/mpeg',
      isPreview: false,
    });
  });

  it('detects an ogg container', async () => {
    const source = makeSource({ run: runReturning({ ...INFO, format: '251 - opus (ogg)' }) });
    const stream = await source.getStreamUrl('https://media.example.test/watch/abc123');
    expect(stream.mimeType).toBe('audio/ogg');
  });

  it('rejects non-http ids before touching the binary', async () => {
    let ran = false;
    const source = makeSource({
      run: async () => {
        ran = true;
        return { stdout: '', stderr: '' };
      },
    });
    await expect(source.getMetadata('file:///etc/passwd')).rejects.toThrow(/Expected an http\(s\) URL/);
    expect(ran).toBe(false);
  });

  it('surfaces yt-dlp failures as typed errors', async () => {
    const failing: RunCommand = async () => {
      throw new Error('yt-dlp: ERROR: Unsupported URL');
    };
    const source = makeSource({ run: failing });
    await expect(source.getMetadata('https://media.example.test/watch/x')).rejects.toThrow(/yt-dlp failed: yt-dlp: ERROR/);
  });

  it('errors when the output is empty or unparseable', async () => {
    await expect(makeSource({ run: async () => ({ stdout: '\n', stderr: '' }) }).getMetadata('https://x.test/1')).rejects.toThrow(
      /no metadata/,
    );
    await expect(makeSource({ run: async () => ({ stdout: 'not json', stderr: '' }) }).getMetadata('https://x.test/1')).rejects.toThrow(
      /unparseable/,
    );
  });

  it('errors when no stream URL is present', async () => {
    await expect(makeSource({ run: runReturning({ id: '1', title: 'X' }) }).getStreamUrl('https://x.test/1')).rejects.toThrow(
      /no streamable URL/,
    );
  });
});
