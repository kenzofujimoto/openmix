import { describe, expect, it } from 'vitest';
import { buildUrl, requestJson, SourceHttpError, type FetchLike } from '../src/http';

const json = (body: unknown, init: ResponseInit = {}): Response =>
  new Response(JSON.stringify(body), { status: 200, headers: { 'content-type': 'application/json' }, ...init });

const neverSleep = async (): Promise<void> => {};

describe('buildUrl', () => {
  it('appends query params and skips empty ones', () => {
    expect(buildUrl('https://api.example.com/v3/tracks/', '', { a: 1, b: 'x y', c: undefined, d: null, e: false })).toBe(
      'https://api.example.com/v3/tracks/?a=1&b=x+y&e=false',
    );
  });

  it('leaves an existing query string intact', () => {
    expect(buildUrl('https://api.example.com/search?fixed=1', '', { q: 'daft punk' })).toBe(
      'https://api.example.com/search?fixed=1&q=daft+punk',
    );
  });
});

describe('requestJson', () => {
  it('returns parsed JSON and sends accept + signal headers', async () => {
    const calls: { url: string; init?: RequestInit }[] = [];
    const fetch: FetchLike = async (url, init) => {
      calls.push({ url, init });
      return json({ ok: true });
    };
    await expect(requestJson<{ ok: boolean }>('https://x.test/a', { fetch, params: { q: 'b' } })).resolves.toEqual({ ok: true });
    expect(calls[0]!.url).toBe('https://x.test/a?q=b');
    expect(calls[0]!.init?.headers).toMatchObject({ accept: 'application/json' });
  });

  it('merges caller headers over the defaults', async () => {
    let headers: unknown;
    const fetch: FetchLike = async (_url, init) => {
      headers = init?.headers;
      return json({});
    };
    await requestJson('https://x.test/a', { fetch, headers: { 'user-agent': 'openmix' } });
    expect(headers).toMatchObject({ accept: 'application/json', 'user-agent': 'openmix' });
  });

  it('throws a typed error with the status on HTTP failure', async () => {
    const fetch: FetchLike = async () => new Response('nope', { status: 403 });
    const error = await requestJson('https://x.test/a', { fetch, sleep: neverSleep }).catch((e) => e);
    expect(error).toBeInstanceOf(SourceHttpError);
    expect(error).toMatchObject({ status: 403, retryable: false, message: expect.stringContaining('HTTP 403') });
  });

  it('retries 429 once and honours retry-after', async () => {
    let attempts = 0;
    const slept: number[] = [];
    const fetch: FetchLike = async () => {
      attempts += 1;
      if (attempts === 1) return new Response('slow down', { status: 429, headers: { 'retry-after': '2' } });
      return json({ attempts });
    };
    const result = await requestJson<{ attempts: number }>('https://x.test/a', {
      fetch,
      sleep: async (ms) => {
        slept.push(ms);
      },
    });
    expect(result).toEqual({ attempts: 2 });
    expect(slept).toEqual([2000]);
  });

  it('gives up after the configured retries', async () => {
    const fetch: FetchLike = async () => new Response('boom', { status: 503 });
    const error = await requestJson('https://x.test/a', { fetch, retries: 2, sleep: neverSleep }).catch((e) => e);
    expect(error).toMatchObject({ status: 503, retryable: true });
  });

  it('retries a network failure then succeeds', async () => {
    let attempts = 0;
    const fetch: FetchLike = async () => {
      attempts += 1;
      if (attempts === 1) throw new Error('ECONNRESET');
      return json({ ok: 1 });
    };
    await expect(requestJson('https://x.test/a', { fetch, sleep: neverSleep })).resolves.toEqual({ ok: 1 });
    expect(attempts).toBe(2);
  });

  it('rethrows the caller abort instead of retrying it', async () => {
    const controller = new AbortController();
    const fetch: FetchLike = async (_url, init) => {
      init?.signal?.addEventListener('abort', () => undefined, { once: true });
      controller.abort(new Error('user cancel'));
      throw new Error('aborted');
    };
    await expect(requestJson('https://x.test/a', { fetch, signal: controller.signal, sleep: neverSleep })).rejects.toThrow('user cancel');
  });

  it('throws when the body is not JSON', async () => {
    const fetch: FetchLike = async () => new Response('<html>rate limited</html>');
    const error = await requestJson('https://x.test/a', { fetch }).catch((e) => e);
    expect(error).toBeInstanceOf(SourceHttpError);
    expect(error).toMatchObject({ status: 200, message: expect.stringContaining('not valid JSON') });
  });

  it('applies the per-attempt timeout', async () => {
    const fetch: FetchLike = async (_url, init) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(new Error('TimeoutError: aborted')), { once: true });
      });
    const error = await requestJson('https://x.test/a', { fetch, timeoutMs: 5, retries: 0 }).catch((e) => e);
    expect(error).toMatchObject({ message: expect.stringContaining('request failed') });
  });
});
