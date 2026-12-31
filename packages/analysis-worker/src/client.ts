/**
 * HTTP client for the local analysis worker.
 *
 * The worker is an *optional* process: it reads the user's audio files, so it may
 * be missing, still booting, or killed. Every failure here is typed so the
 * pipeline can degrade ("no stems", "no analysis") instead of throwing into the UI.
 * Nothing in this client blocks playback.
 */

import type {
  AnalysisResult,
  SeparateRequest,
  SeparateResult,
  WorkerCapabilities,
  WorkerHealth,
} from './types';

export class WorkerError extends Error {
  readonly status?: number;

  constructor(message: string, options: { status?: number } = {}) {
    super(message);
    this.name = 'WorkerError';
    this.status = options.status;
  }
}

/** Worker is not reachable (not started, crashed, wrong port). */
export class WorkerUnavailableError extends WorkerError {}

/** Worker is up but stem separation cannot run (missing model, no torch). */
export class StemsUnavailableError extends WorkerError {}

export interface WorkerClientOptions {
  /** e.g. `http://127.0.0.1:8765`. */
  baseUrl: string;
  fetch?: typeof globalThis.fetch;
  /** Analysis is CPU-heavy; the default is generous. */
  timeoutMs?: number;
}

export class WorkerClient {
  private readonly baseUrl: string;
  private readonly fetchImpl: typeof globalThis.fetch;
  private readonly timeoutMs: number;

  constructor(options: WorkerClientOptions) {
    if (!/^https?:\/\/(127\.0\.0\.1|localhost|\[::1\])(:\d+)?(\/.*)?$/.test(options.baseUrl)) {
      throw new Error(`analysis worker must be reached over loopback, got ${options.baseUrl}`);
    }
    this.baseUrl = options.baseUrl.replace(/\/$/, '');
    this.fetchImpl = options.fetch ?? globalThis.fetch;
    this.timeoutMs = options.timeoutMs ?? 120_000;
  }

  async health(signal?: AbortSignal): Promise<WorkerHealth> {
    return this.requestJson<WorkerHealth>('/healthz', { method: 'GET', signal });
  }

  async capabilities(signal?: AbortSignal): Promise<WorkerCapabilities> {
    return this.requestJson<WorkerCapabilities>('/capabilities', { method: 'GET', signal });
  }

  /**
   * BPM, key, and the starting beat grid for a decoded file on disk.
   * `path` must be a local file the worker may read (the pipeline downloads first).
   */
  async analyze(path: string, options: { sampleRate?: number; maxDurationSec?: number; signal?: AbortSignal } = {}): Promise<AnalysisResult> {
    if (!path.trim()) throw new Error('analyze requires a file path');
    return this.requestJson<AnalysisResult>('/analyze', {
      method: 'POST',
      body: JSON.stringify({
        path,
        ...(options.sampleRate === undefined ? {} : { sampleRate: options.sampleRate }),
        ...(options.maxDurationSec === undefined ? {} : { maxDurationSec: options.maxDurationSec }),
      }),
      signal: options.signal,
    });
  }

  async separate(request: SeparateRequest, signal?: AbortSignal): Promise<SeparateResult> {
    if (!request.path.trim() || !request.outDir.trim()) {
      throw new Error('separate requires both path and outDir');
    }
    return this.requestJson<SeparateResult>('/separate', { method: 'POST', body: JSON.stringify(request), signal });
  }

  /** True only when the worker reports a runnable stem backend. */
  async stemsAvailable(signal?: AbortSignal): Promise<boolean> {
    try {
      return (await this.capabilities(signal)).stems;
    } catch {
      return false;
    }
  }

  private async requestJson<T>(path: string, init: RequestInit): Promise<T> {
    const external = init.signal;
    // Already cancelled: do not open a request the caller cannot use.
    if (external?.aborted) throw external.reason ?? new WorkerError('analysis request aborted');
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(new Error('analysis worker timeout')), this.timeoutMs);
    if (external) {
      external.addEventListener('abort', () => controller.abort(external.reason), { once: true });
    }
    let response: Response;
    try {
      response = await this.fetchImpl(`${this.baseUrl}${path}`, {
        ...init,
        signal: controller.signal,
        headers: { 'content-type': 'application/json', accept: 'application/json', ...(init.headers ?? {}) },
      });
    } catch (error) {
      // Surface the caller's cancel as-is, everything else is "worker down".
      if (external?.aborted) throw error;
      const detail = error instanceof Error ? error.message : String(error);
      throw new WorkerUnavailableError(`analysis worker unreachable: ${detail}`);
    } finally {
      clearTimeout(timer);
    }

    const text = await response.text();
    let body: unknown = null;
    if (text) {
      try {
        body = JSON.parse(text);
      } catch {
        body = null;
      }
    }
    const detail = extractDetail(body) ?? text.slice(0, 200) ?? response.statusText;

    if (response.status === 503) throw new StemsUnavailableError(detail, { status: 503 });
    if (!response.ok) throw new WorkerError(`analysis worker returned ${response.status}: ${detail}`, { status: response.status });
    if (body === null) throw new WorkerError('analysis worker returned an unreadable body');
    return body as T;
  }
}

function extractDetail(body: unknown): string | undefined {
  if (body && typeof body === 'object' && 'detail' in body) {
    const detail = (body as { detail: unknown }).detail;
    if (typeof detail === 'string') return detail;
    if (Array.isArray(detail) && detail.length > 0) return JSON.stringify(detail[0]);
  }
  return undefined;
}
