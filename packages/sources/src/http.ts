/**
 * Minimal JSON-over-HTTP helper used by every networked TrackSource.
 *
 * `fetch` and `sleep` are injected so providers are testable without network
 * access and retries do not slow the suite down. Requests always run in the
 * Electron main process (Node), never in the renderer: Deezer and Jamendo send
 * no CORS headers, so a browser-origin fetch would fail.
 */

export type FetchLike = (input: string, init?: RequestInit) => Promise<Response>;

export class SourceHttpError extends Error {
  readonly status?: number;
  readonly retryable: boolean;

  constructor(message: string, options: { status?: number; retryable?: boolean } = {}) {
    super(message);
    this.name = 'SourceHttpError';
    this.status = options.status;
    this.retryable = options.retryable ?? false;
  }
}

export interface HttpOptions {
  fetch?: FetchLike;
  /** Per-attempt timeout. 0 disables it. Default 15s. */
  timeoutMs?: number;
  /** Retries after a 429/5xx or a network failure. Default 1. */
  retries?: number;
  /** Base backoff for exponential retry delay. Default 300ms. */
  retryBaseMs?: number;
  /** Injectable delay, used by tests. */
  sleep?: (ms: number) => Promise<void>;
  headers?: Record<string, string>;
}

export type QueryParams = Record<string, string | number | boolean | undefined | null>;

const DEFAULT_TIMEOUT_MS = 15_000;
const DEFAULT_RETRIES = 1;
const DEFAULT_RETRY_BASE_MS = 300;

const defaultSleep = (ms: number): Promise<void> => new Promise((resolve) => setTimeout(resolve, ms));

/** Join a base URL, a path and query params into a request URL. */
export function buildUrl(base: string, path: string, params?: QueryParams): string {
  const url = new URL(path, base);
  if (params) {
    for (const [key, value] of Object.entries(params)) {
      if (value === undefined || value === null) continue;
      url.searchParams.set(key, String(value));
    }
  }
  return url.toString();
}

function retryAfterMs(res: Response): number | undefined {
  const header = res.headers.get('retry-after');
  if (!header) return undefined;
  const seconds = Number(header);
  return Number.isFinite(seconds) && seconds >= 0 ? seconds * 1000 : undefined;
}

export interface RequestJsonOptions extends HttpOptions {
  params?: QueryParams;
  signal?: AbortSignal;
}

/**
 * GET a URL and parse JSON, retrying once by default on 429/5xx/network errors.
 * Throws SourceHttpError for HTTP, network, timeout and malformed-JSON failures.
 */
export async function requestJson<T>(url: string, options: RequestJsonOptions = {}): Promise<T> {
  const {
    fetch: fetchImpl = globalThis.fetch,
    timeoutMs = DEFAULT_TIMEOUT_MS,
    retries = DEFAULT_RETRIES,
    retryBaseMs = DEFAULT_RETRY_BASE_MS,
    sleep = defaultSleep,
    headers,
    params,
    signal,
  } = options;
  const finalUrl = buildUrl(url, '', params);
  let attempt = 0;

  for (;;) {
    const signals: AbortSignal[] = [];
    if (signal) signals.push(signal);
    if (timeoutMs > 0) signals.push(AbortSignal.timeout(timeoutMs));
    const activeSignal = signals.length === 0 ? undefined : AbortSignal.any(signals);

    let res: Response;
    try {
      res = await fetchImpl(finalUrl, { signal: activeSignal, headers: { accept: 'application/json', ...headers } });
    } catch (error) {
      // A caller-initiated cancel is not a failure worth retrying: surface the reason.
      if (signal?.aborted) throw signal.reason ?? error;
      if (attempt < retries) {
        attempt += 1;
        await sleep(retryBaseMs * 2 ** (attempt - 1));
        continue;
      }
      const message = error instanceof Error ? error.message : String(error);
      throw new SourceHttpError(`request failed: ${message}`, { retryable: true });
    }

    if (res.ok) {
      const text = await res.text();
      try {
        return JSON.parse(text) as T;
      } catch {
        throw new SourceHttpError('response was not valid JSON', { status: res.status });
      }
    }

    const retryable = res.status === 429 || res.status >= 500;
    if (retryable && attempt < retries) {
      attempt += 1;
      await sleep(retryAfterMs(res) ?? retryBaseMs * 2 ** (attempt - 1));
      continue;
    }
    throw new SourceHttpError(`HTTP ${res.status} for ${finalUrl}`, { status: res.status, retryable });
  }
}
