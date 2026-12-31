import { createServer, type Server } from 'node:http';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';
import {
  StemsUnavailableError,
  WorkerClient,
  WorkerError,
  WorkerUnavailableError,
  toBeatGrid,
  type AnalysisResult,
} from '../src/index';

/** Stub worker: answers with the exact shapes services/python-worker emits. */
const ANALYSIS: AnalysisResult = {
  durationSec: 6,
  sampleRate: 44100,
  bpm: 128.02,
  anchorSec: 0.4912,
  beatsPerBar: 4,
  tempoConfidence: 0.87,
  beatTimes: [0.4912, 0.9588, 1.4264, 1.894],
  key: {
    organic: 'A minor',
    camelot: '8A',
    tonic: 'A',
    mode: 'minor',
    strength: 0.72,
    alternatives: [{ tonic: 'C', mode: 'major', camelot: '8B', strength: 0.61 }],
  },
  stems: {
    ffmpeg: true,
    ffprobe: true,
    numpy: true,
    torch: false,
    demucs: false,
    device: null,
    stems: false,
    realtime: false,
    reasons: ['torch not installed', 'demucs not installed'],
  },
  analysisVersion: 'openmix-analysis-1',
  elapsedMs: 812,
};

interface Recorded {
  method: string;
  url: string;
  body: unknown;
}

let server: Server;
let baseUrl = '';
const requests: Recorded[] = [];

beforeAll(async () => {
  server = createServer((req, res) => {
    const chunks: Buffer[] = [];
    req.on('data', (chunk: Buffer) => chunks.push(chunk));
    req.on('end', () => {
      const body = chunks.length ? JSON.parse(Buffer.concat(chunks).toString()) : null;
      requests.push({ method: req.method ?? '', url: req.url ?? '', body });
      const send = (status: number, payload: unknown) => {
        res.writeHead(status, { 'content-type': 'application/json' });
        res.end(JSON.stringify(payload));
      };
      if (req.url === '/healthz') return send(200, { status: 'ok', version: '0.1.0', analysisVersion: 'openmix-analysis-1' });
      if (req.url === '/capabilities') return send(200, ANALYSIS.stems);
      if (req.url === '/analyze') return send(200, ANALYSIS);
      if (req.url === '/separate') {
        if (body?.vocalOnly) return send(200, { model: 'htdemucs_2', device: 'cuda', stems: { vocals: '/tmp/v.flac', no_vocals: '/tmp/n.flac' } });
        return send(503, { detail: 'stem separation unavailable: torch not installed, demucs not installed' });
      }
      return send(404, { detail: 'no route' });
    });
  });
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve));
  const address = server.address();
  if (!address || typeof address === 'string') throw new Error('stub server did not bind');
  baseUrl = `http://127.0.0.1:${address.port}`;
});

afterAll(async () => {
  await new Promise<void>((resolve, reject) => server.close((error) => (error ? reject(error) : resolve())));
});

const client = () => new WorkerClient({ baseUrl });

describe('WorkerClient construction', () => {
  it('refuses to talk to a non-loopback worker', () => {
    for (const url of ['http://192.168.0.9:8765', 'https://example.test', 'http://10.0.0.1:1']) {
      expect(() => new WorkerClient({ baseUrl: url })).toThrow(/loopback/);
    }
    expect(() => new WorkerClient({ baseUrl: 'http://localhost:8765/' })).not.toThrow();
  });
});

describe('WorkerClient calls', () => {
  it('reads health and capabilities', async () => {
    await expect(client().health()).resolves.toMatchObject({ status: 'ok', analysisVersion: 'openmix-analysis-1' });
    const caps = await client().capabilities();
    expect(caps.stems).toBe(false);
    expect(caps.reasons).toContain('demucs not installed');
  });

  it('posts an analysis request with only the fields given', async () => {
    requests.length = 0;
    const result = await client().analyze('/music/track.wav', { sampleRate: 44100 });
    expect(requests[0]).toMatchObject({ method: 'POST', url: '/analyze', body: { path: '/music/track.wav', sampleRate: 44100 } });
    expect(result.bpm).toBeCloseTo(128.02, 6);
    expect(result.key.camelot).toBe('8A');
    expect(result.stems.device).toBeNull();
  });

  it('rejects an empty path before the request', async () => {
    await expect(client().analyze('   ')).rejects.toThrow(/requires a file path/);
  });

  it('maps a 503 from /separate to StemsUnavailableError', async () => {
    await expect(client().separate({ path: '/a.wav', outDir: '/tmp/out' })).rejects.toBeInstanceOf(StemsUnavailableError);
    const error = await client()
      .separate({ path: '/a.wav', outDir: '/tmp/out' })
      .catch((caught: unknown) => caught);
    expect((error as Error).message).toMatch(/stem separation unavailable/);
  });

  it('runs the vocal-only separation mode', async () => {
    const result = await client().separate({ path: '/a.wav', outDir: '/tmp/out', vocalOnly: true });
    expect(result.stems).toEqual({ vocals: '/tmp/v.flac', no_vocals: '/tmp/n.flac' });
  });

  it('rejects a separate call missing outDir', async () => {
    await expect(client().separate({ path: '/a.wav', outDir: '' })).rejects.toThrow(/path and outDir/);
  });

  it('maps a 500 to WorkerError carrying the status and detail', async () => {
    const fetchImpl = (async () =>
      new Response(JSON.stringify({ detail: 'internal boom' }), { status: 500, headers: { 'content-type': 'application/json' } })) as typeof globalThis.fetch;
    const error = await new WorkerClient({ baseUrl, fetch: fetchImpl }).health().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(WorkerError);
    expect((error as WorkerError).status).toBe(500);
    expect((error as Error).message).toMatch(/internal boom/);
  });

  it('rejects an unreadable body instead of returning garbage', async () => {
    const fetchImpl = (async () => new Response('<html>proxy error</html>', { status: 200 })) as typeof globalThis.fetch;
    const error = await new WorkerClient({ baseUrl, fetch: fetchImpl }).capabilities().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(WorkerError);
    expect((error as Error).message).toMatch(/unreadable body/);
  });

  it('turns unreachable into WorkerUnavailableError', async () => {
    const dead = new WorkerClient({ baseUrl: 'http://127.0.0.1:1' });
    await expect(dead.health()).rejects.toBeInstanceOf(WorkerUnavailableError);
  });

  it('honours the timeout and reports it as unreachable', async () => {
    // A worker that never answers: the client must give up on its own timer.
    const fetchImpl = (_input: string, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(new Error('aborted by timer')), { once: true });
      });
    const impatient = new WorkerClient({ baseUrl, fetch: fetchImpl as unknown as typeof globalThis.fetch, timeoutMs: 60 });
    const error = await impatient.health().catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(WorkerUnavailableError);
    expect((error as Error).message).toMatch(/unreachable/);
  });

  it('surfaces a caller abort unchanged', async () => {
    const fetchImpl = (_input: string, init?: RequestInit) =>
      new Promise<Response>((_resolve, reject) => {
        init?.signal?.addEventListener('abort', () => reject(init.signal?.reason ?? new Error('aborted')), { once: true });
      });
    const controller = new AbortController();
    const pending = new WorkerClient({ baseUrl, fetch: fetchImpl as unknown as typeof globalThis.fetch }).separate(
      { path: '/a.wav', outDir: '/tmp' },
      controller.signal,
    );
    controller.abort(new Error('user cancelled the set'));
    await expect(pending).rejects.toThrow(/user cancelled the set/);
  });

  it('does not even call fetch when the signal is already aborted', async () => {
    let called = false;
    const fetchImpl = (async () => {
      called = true;
      return new Response('{}');
    }) as unknown as typeof globalThis.fetch;
    const controller = new AbortController();
    controller.abort(new Error('stale deck load'));
    await expect(new WorkerClient({ baseUrl, fetch: fetchImpl }).health(controller.signal)).rejects.toThrow(/stale deck load/);
    expect(called).toBe(false);
  });

  it('flattens a FastAPI validation error array into the message', async () => {
    const fetchImpl = (async () =>
      new Response(
        JSON.stringify({ detail: [{ loc: ['body', 'path'], msg: 'field required', type: 'missing' }] }),
        { status: 422, headers: { 'content-type': 'application/json' } },
      )) as unknown as typeof globalThis.fetch;
    const error = await new WorkerClient({ baseUrl, fetch: fetchImpl })
      .analyze('/music/track.wav')
      .catch((caught: unknown) => caught);
    expect(error).toBeInstanceOf(WorkerError);
    expect((error as WorkerError).status).toBe(422);
    expect((error as Error).message).toContain('field required');
  });

  it('reports stemsAvailable false without throwing when the worker is down', async () => {
    await expect(new WorkerClient({ baseUrl: 'http://127.0.0.1:1' }).stemsAvailable()).resolves.toBe(false);
    await expect(client().stemsAvailable()).resolves.toBe(false);
  });
});

describe('toBeatGrid', () => {
  it('converts an analysis into the core BeatGrid shape', () => {
    expect(toBeatGrid(ANALYSIS)).toEqual({
      anchorSec: 0.4912,
      bpm: 128.02,
      beatsPerBar: 4,
      confidence: 0.87,
    });
  });

  it('returns null when the analysis has no usable grid', () => {
    expect(toBeatGrid({ ...ANALYSIS, bpm: 0 })).toBeNull();
    expect(toBeatGrid({ ...ANALYSIS, anchorSec: -1 })).toBeNull();
    expect(toBeatGrid({ ...ANALYSIS, bpm: Number.NaN })).toBeNull();
  });
});
