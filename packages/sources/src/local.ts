/**
 * Local library source: the tracks the user already owns.
 *
 * This is the only source guaranteed to work for a commercial mainstream
 * catalogue, because the files are the user's own purchases. Metadata comes from
 * the filename plus an optional `ffprobe` duration probe; tag parsing (ID3/Vorbis)
 * is a planned upgrade and is deliberately not guessed at here.
 */

import { execFile } from 'node:child_process';
import { readdir, stat } from 'node:fs/promises';
import { basename, extname, join } from 'node:path';
import { promisify } from 'node:util';
import { pathToFileURL } from 'node:url';

import {
  makeTrackId,
  type LicenseInfo,
  type SearchQuery,
  type SearchResult,
  type SourceCapabilities,
  type StreamHandle,
  type TrackMetadata,
  type TrackSource,
} from '@openmix/core';

const execFileAsync = promisify(execFile);

const OWNED_LICENSE: LicenseInfo = {
  kind: 'user-owned',
  name: 'User-owned local file',
  allowsDownload: true,
  // Owning a copy does not grant distribution rights for derived acapellas.
  allowsRemix: false,
  allowsCommercial: false,
};

export const SUPPORTED_EXTENSIONS = ['.mp3', '.flac', '.wav', '.ogg', '.oga', '.opus', '.m4a', '.aac', '.aiff'] as const;

const MIME_BY_EXTENSION: Record<string, string> = {
  '.mp3': 'audio/mpeg',
  '.flac': 'audio/flac',
  '.wav': 'audio/wav',
  '.ogg': 'audio/ogg',
  '.oga': 'audio/ogg',
  '.opus': 'audio/ogg',
  '.m4a': 'audio/mp4',
  '.aac': 'audio/aac',
  '.aiff': 'audio/aiff',
};

/**
 * Best-effort "Artist - Title" reading of a filename.
 * Leading track numbers ("01 ", "03.") are dropped; a dash with no artist makes
 * the whole stem the title rather than inventing an artist.
 */
export function parseFilename(filePath: string): { artist: string; title: string } {
  const stem = basename(filePath, extname(filePath))
    .replace(/_/g, ' ')
    .replace(/^\s*\d{1,3}\s*[._-]?\s+/i, '')
    .trim();
  const parts = stem.split(/\s+[-–]\s+/);
  if (parts.length >= 2) {
    return { artist: parts[0]!.trim(), title: parts.slice(1).join(' - ').trim() };
  }
  return { artist: '', title: stem };
}

/** Duration via `ffprobe`; returns undefined when ffprobe is missing or fails. */
export async function ffprobeDuration(filePath: string, bin = 'ffprobe'): Promise<number | undefined> {
  try {
    const { stdout } = await execFileAsync(
      bin,
      ['-v', 'error', '-show_entries', 'format=duration', '-of', 'default=nw=1:nk=1', filePath],
      { windowsHide: true },
    );
    const seconds = Number.parseFloat(stdout.trim());
    return Number.isFinite(seconds) && seconds > 0 ? seconds : undefined;
  } catch {
    return undefined;
  }
}

export interface LocalFolderSourceOptions {
  /** Directory indexed on first use. */
  root: string;
  /** Only files below this many levels deep are indexed (0 = root only). */
  maxDepth?: number;
  /** Extension allowlist override. */
  extensions?: readonly string[];
  /** Injectable duration probe; defaults to ffprobe. Pass `async () => undefined` to skip probing. */
  probe?: (filePath: string) => Promise<number | undefined>;
}

interface IndexedEntry {
  sourceTrackId: string;
  absolutePath: string;
  metadata: TrackMetadata;
}

export class LocalFolderSource implements TrackSource {
  readonly id = 'local';
  readonly displayName = 'Local library';
  readonly capabilities: SourceCapabilities = {
    search: true,
    fullLength: true,
    previewsOnly: false,
    offlineDownload: true,
    requiresCredentials: false,
  };

  private index: Map<string, IndexedEntry> | null = null;
  private indexPromise: Promise<Map<string, IndexedEntry>> | null = null;

  constructor(private readonly options: LocalFolderSourceOptions) {
    if (!options.root.trim()) throw new Error('LocalFolderSource requires a root directory');
  }

  private get extensions(): readonly string[] {
    return this.options.extensions ?? SUPPORTED_EXTENSIONS;
  }

  /** Rebuild the in-memory index. Cheap enough to call after the folder changes. */
  async refresh(): Promise<number> {
    this.index = null;
    this.indexPromise = this.buildIndex();
    const built = await this.indexPromise;
    this.index = built;
    return built.size;
  }

  private async ensureIndex(): Promise<Map<string, IndexedEntry>> {
    if (this.index) return this.index;
    this.indexPromise ??= this.buildIndex();
    this.index = await this.indexPromise;
    return this.index;
  }

  private async walk(dir: string, depth: number, out: string[]): Promise<void> {
    const maxDepth = this.options.maxDepth ?? Infinity;
    let entries;
    try {
      entries = await readdir(dir, { withFileTypes: true });
    } catch {
      // An unreadable folder (permissions, deleted mid-scan) yields no files.
      return;
    }
    for (const entry of entries) {
      if (entry.name.startsWith('.')) continue;
      const full = join(dir, entry.name);
      if (entry.isDirectory()) {
        if (depth < maxDepth) await this.walk(full, depth + 1, out);
      } else if (entry.isFile()) {
        const ext = extname(entry.name).toLowerCase();
        if (this.extensions.includes(ext)) out.push(full);
      }
    }
  }

  private async buildIndex(): Promise<Map<string, IndexedEntry>> {
    const files: string[] = [];
    await this.walk(this.options.root, 0, files);
    files.sort((a, b) => a.localeCompare(b));
    const probe = this.options.probe ?? ((path: string) => ffprobeDuration(path));
    const index = new Map<string, IndexedEntry>();
    for (const absolutePath of files) {
      const sourceTrackId = absolutePath;
      const { artist, title } = parseFilename(absolutePath);
      const durationSec = await probe(absolutePath);
      index.set(sourceTrackId, {
        sourceTrackId,
        absolutePath,
        metadata: {
          id: makeTrackId(this.id, sourceTrackId),
          source: this.id,
          sourceTrackId,
          title: title || basename(absolutePath),
          artist,
          ...(durationSec === undefined ? {} : { durationSec }),
          license: OWNED_LICENSE,
          isPreview: false,
        },
      });
    }
    return index;
  }

  /** Case-insensitive substring match on title, artist and path. */
  async search(query: SearchQuery, signal?: AbortSignal): Promise<SearchResult> {
    const index = await this.ensureIndex();
    signal?.throwIfAborted();
    const text = query.text.trim().toLowerCase();
    const offset = Math.max(0, Math.trunc(query.offset ?? 0));
    const limit = Math.max(1, Math.trunc(query.limit ?? 50));
    const matches = [...index.values()].filter((entry) => {
      if (!text) return true;
      const haystack = `${entry.metadata.artist} ${entry.metadata.title} ${entry.sourceTrackId}`.toLowerCase();
      return text.split(/\s+/).every((token) => haystack.includes(token));
    });
    const page = matches.slice(offset, offset + limit).map((entry) => entry.metadata);
    return {
      tracks: page,
      total: matches.length,
      nextOffset: offset + page.length < matches.length ? offset + page.length : undefined,
    };
  }

  async getMetadata(sourceTrackId: string): Promise<TrackMetadata> {
    const entry = await this.lookup(sourceTrackId);
    return entry.metadata;
  }

  async getStreamUrl(sourceTrackId: string): Promise<StreamHandle> {
    const entry = await this.lookup(sourceTrackId);
    const ext = extname(entry.absolutePath).toLowerCase();
    // Verify the file still exists before handing a URL to the audio engine.
    await stat(entry.absolutePath);
    return { url: pathToFileURL(entry.absolutePath).href, mimeType: MIME_BY_EXTENSION[ext] ?? 'application/octet-stream', isPreview: false };
  }

  private async lookup(sourceTrackId: string): Promise<IndexedEntry> {
    const index = await this.ensureIndex();
    const entry = index.get(sourceTrackId);
    if (entry) return entry;
    throw new Error(`Local track not found in index: ${sourceTrackId}`);
  }
}
