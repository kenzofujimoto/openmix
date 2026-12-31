import { mkdtemp, mkdir, utimes, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { pathToFileURL } from 'node:url';
import { describe, expect, it } from 'vitest';
import { LocalFolderSource, parseFilename } from '../src/local';

const noProbe = async (): Promise<number | undefined> => undefined;

async function tempLibrary(): Promise<string> {
  const root = await mkdtemp(join(tmpdir(), 'openmix-local-'));
  await mkdir(join(root, 'Artist B'), { recursive: true });
  await writeFile(join(root, '01. Alpha - First Track.mp3'), 'x');
  await writeFile(join(root, 'beta_second_song.flac'), 'x');
  await writeFile(join(root, 'Artist B', 'Artist B - Live.wav'), 'x');
  await writeFile(join(root, 'notes.txt'), 'not audio');
  await writeFile(join(root, '.hidden.mp3'), 'hidden');
  await writeFile(join(root, 'Recent.mp3'), 'x');
  await utimes(join(root, 'Recent.mp3'), new Date('2026-01-01T00:00:00Z'), new Date('2026-01-01T00:00:00Z'));
  return root;
}

describe('parseFilename', () => {
  it.each([
    ['Artist - Title.mp3', { artist: 'Artist', title: 'Title' }],
    ['01. Artist - Title.mp3', { artist: 'Artist', title: 'Title' }],
    ['No separator.flac', { artist: '', title: 'No separator' }],
    ['Only_Title.ogg', { artist: '', title: 'Only Title' }],
    ['A - B - C.mp3', { artist: 'A', title: 'B - C' }],
    ['Artist – Title.wav', { artist: 'Artist', title: 'Title' }],
    ['Title.mp3', { artist: '', title: 'Title' }],
  ])('parses %s', (input, expected) => {
    expect(parseFilename(input)).toEqual(expected);
  });
});

describe('LocalFolderSource', () => {
  it('indexes audio files recursively, ignoring non-audio and dotfiles', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    expect(await local.refresh()).toBe(4);
    const result = await local.search({ text: '' });
    expect(result.total).toBe(4);
    expect(result.tracks.map((track) => track.title).sort()).toEqual(['First Track', 'Live', 'Recent', 'beta second song']);
    const hidden = await local.search({ text: 'hidden' });
    expect(hidden.tracks).toEqual([]);
    const notAudio = await local.search({ text: 'notes' });
    expect(notAudio.tracks).toEqual([]);
  });

  it('requires a root directory', () => {
    expect(() => new LocalFolderSource({ root: '  ', probe: noProbe })).toThrow(/requires a root directory/);
  });

  it('resolves metadata from the path and never guesses a missing artist', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    const { tracks } = await local.search({ text: 'alpha' });
    expect(tracks).toHaveLength(1);
    const [track] = tracks;
    expect(track).toMatchObject({
      source: 'local',
      artist: 'Alpha',
      title: 'First Track',
      isPreview: false,
      license: { kind: 'user-owned', allowsRemix: false },
    });
    const byId = await local.getMetadata(track!.sourceTrackId);
    expect(byId.id).toBe(track!.id);
  });

  it('searches across artist, title and path with a token AND match', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    expect((await local.search({ text: 'artist b live' })).tracks).toHaveLength(1);
    expect((await local.search({ text: 'live artist b' })).tracks).toHaveLength(1);
    expect((await local.search({ text: 'first missing' })).tracks).toHaveLength(0);
  });

  it('paginates with limit and offset', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    const first = await local.search({ text: '', limit: 2, offset: 0 });
    expect(first.tracks).toHaveLength(2);
    expect(first.nextOffset).toBe(2);
    const second = await local.search({ text: '', limit: 2, offset: 2 });
    expect(second.tracks).toHaveLength(2);
    expect(second.nextOffset).toBeUndefined();
  });

  it('honours an extension allowlist', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, extensions: ['.mp3'], probe: noProbe });
    const result = await local.search({ text: '' });
    expect(result.total).toBe(2);
  });
  it('uses the probe duration when it returns one', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: async () => 123.5 });
    const { tracks } = await local.search({ text: 'recent' });
    expect(tracks[0]).toMatchObject({ durationSec: 123.5 });
  });

  it('serves a file:// URL with a real mime type', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    const { tracks } = await local.search({ text: 'recent' });
    const stream = await local.getStreamUrl(tracks[0]!.sourceTrackId);
    expect(stream).toEqual({
      url: pathToFileURL(join(root, 'Recent.mp3')).href,
      mimeType: 'audio/mpeg',
      isPreview: false,
    });
    const flac = await local.getStreamUrl(join(root, 'beta_second_song.flac'));
    expect(flac.mimeType).toBe('audio/flac');
  });

  it('fails loudly for unknown ids', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    await expect(local.getMetadata(join(root, 'ghost.mp3'))).rejects.toThrow(/not found in index/);
    await expect(local.getStreamUrl(join(root, 'ghost.mp3'))).rejects.toThrow(/not found in index/);
  });

  it('re-indexes after the folder changes', async () => {
    const root = await tempLibrary();
    const local = new LocalFolderSource({ root, probe: noProbe });
    expect((await local.search({ text: '' })).total).toBe(4);
    await writeFile(join(root, 'New - Entry.mp3'), 'x');
    expect(await local.refresh()).toBe(5);
    expect((await local.search({ text: 'new entry' })).total).toBe(1);
  });

  it('survives an unreadable root', async () => {
    const local = new LocalFolderSource({ root: join(tmpdir(), 'openmix-does-not-exist-xyz'), probe: noProbe });
    expect(await local.refresh()).toBe(0);
    expect((await local.search({ text: '' })).tracks).toEqual([]);
  });
});
