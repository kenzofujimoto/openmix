/**
 * Cross-language contract check: spawn the real Python worker, analyse a real
 * audio file and read it back through @openmix/analysis-worker.
 *
 * Excluded from `npm test`; run with `npm run test:live`. It skips only when
 * python or ffmpeg is genuinely absent — a worker that fails to start is a
 * failure, because that is exactly what the desktop shell must not hit.
 */
import { spawn } from 'node:child_process';
import { mkdtemp } from 'node:fs/promises';
import { existsSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { fileURLToPath } from 'node:url';
import { afterAll, beforeAll, describe, expect, it } from 'vitest';

import { WorkerClient, toBeatGrid } from '@openmix/analysis-worker';
import { createBeatGrid } from '@openmix/core';

const PORT = 8791;
const BASE_URL = `http://127.0.0.1:${PORT}`;
const WORKER_DIR = fileURLToPath(new URL('../services/python-worker/', import.meta.url));

let python: ReturnType<typeof spawn> | null = null;
let spawnError: string | null = null;
let started = false;
let pythonMissing = false;

async function waitForHealth(): Promise<boolean> {
  for (let attempt = 0; attempt < 80; attempt += 1) {
    try {
      const health = await fetch(`${BASE_URL}/healthz`, { signal: AbortSignal.timeout(1000) });
      if (health.ok) return true;
    } catch {
      // not listening yet
    }
    await new Promise((resolve) => setTimeout(resolve, 250));
  }
  return false;
}

beforeAll(async () => {
  expect(existsSync(WORKER_DIR), `worker directory must exist: ${WORKER_DIR}`).toBe(true);
  python = spawn('python', ['-m', 'uvicorn', 'openmix_worker.api:app', '--host', '127.0.0.1', '--port', String(PORT), '--log-level', 'error'], {
    cwd: WORKER_DIR,
    stdio: ['ignore', 'ignore', 'pipe'],
    windowsHide: true,
  });
  let stderr = '';
  python.stderr?.on('data', (chunk: Buffer) => (stderr += chunk.toString()));
  python.on('error', (error) => {
    spawnError = error.message;
    pythonMissing = /ENOENT|not found/i.test(error.message);
  });
  started = await waitForHealth();
  if (!started) spawnError = `${spawnError ?? 'no spawn error'}; worker stderr: ${stderr.slice(0, 400) || '(empty)'}`;
});

afterAll(() => {
  python?.kill();
});

describe('python analysis worker', () => {
  it('starts and answers /healthz', () => {
    if (pythonMissing) return; // environment without python: nothing to verify here
    expect(started, `analysis worker failed to start (${spawnError})`).toBe(true);
  });

  it('analyses a real ffmpeg click track over HTTP', async (ctx) => {
    if (!started) return ctx.skip();
    const dir = await mkdtemp(join(tmpdir(), 'openmix-worker-'));
    const file = join(dir, 'clicks.wav');
    const generated = await new Promise<boolean>((resolve) => {
      const ffmpeg = spawn(
        'ffmpeg',
        ['-hide_banner', '-loglevel', 'error', '-f', 'lavfi', '-i', 'aevalsrc=0.7*sin(2*PI*100*t)*exp(-8*mod(t\\,0.5)):d=8', file],
        { stdio: 'ignore', windowsHide: true },
      );
      ffmpeg.on('error', () => resolve(false));
      ffmpeg.on('close', (code) => resolve(code === 0));
    });
    if (!generated) return ctx.skip();

    const client = new WorkerClient({ baseUrl: BASE_URL });
    const caps = await client.capabilities();
    expect(caps.numpy).toBe(true);
    expect(caps.ffmpeg).toBe(true);

    const analysis = await client.analyze(file);
    expect(analysis.bpm).toBeGreaterThan(110);
    expect(analysis.bpm).toBeLessThan(132);
    expect(analysis.beatsPerBar).toBe(4);
    expect(analysis.key.camelot).toMatch(/^\d{1,2}[AB]$/);

    // The analysis must be consumable by the core beat-grid maths unchanged.
    const grid = toBeatGrid(analysis);
    expect(grid).not.toBeNull();
    expect(createBeatGrid(grid!).beatsPerBar).toBe(4);

    // Beat spacing must track the grid instead of drifting.
    expect(analysis.beatTimes.length).toBeGreaterThan(4);
    const expected = 60 / analysis.bpm;
    const drift = analysis.beatTimes.slice(1).map((time, index) => Math.abs(time - analysis.beatTimes[index]! - expected));
    expect(Math.max(...drift)).toBeLessThan(0.02);
  });
});
