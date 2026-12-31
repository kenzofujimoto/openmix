import { mkdtemp, writeFile } from 'node:fs/promises';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import { describe, expect, it } from 'vitest';
import { LocalFolderSource, SUPPORTED_EXTENSIONS, ffprobeDuration, parseFilename } from '../src/local';

/** Minimal 16-bit PCM mono WAV, so the ffprobe tests need no ffmpeg encode. */
function pcmWav(seconds: number, sampleRate = 44_100): Buffer {
  const frames = Math.round(seconds * sampleRate);
  const data = Buffer.alloc(frames * 2);
  for (let frame = 0; frame < frames; frame += 1) {
    data.writeInt16LE(Math.round(8000 * Math.sin((2 * Math.PI * 440 * frame) / sampleRate)), frame * 2);
  }
  const header = Buffer.alloc(44);
  header.write('RIFF', 0);
  header.writeUInt32LE(36 + data.length, 4);
  header.write('WAVE', 8);
  header.write('fmt ', 12);
  header.writeUInt32LE(16, 16);
  header.writeUInt16LE(1, 20); // PCM
  header.writeUInt16LE(1, 22); // mono
  header.writeUInt32LE(sampleRate, 24);
  header.writeUInt32LE(sampleRate * 2, 28);
  header.writeUInt16LE(2, 32);
  header.writeUInt16LE(16, 34);
  header.write('data', 36);
  header.writeUInt32LE(data.length, 40);
  return Buffer.concat([header, data]);
}

describe('ffprobeDuration', () => {
  it('reads the duration of a real WAV', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-probe-'));
    const file = join(dir, 'tone.wav');
    await writeFile(file, pcmWav(2.5));
    const seconds = await ffprobeDuration(file);
    expect(seconds).toBeCloseTo(2.5, 1);
  });

  it('returns undefined instead of throwing when the file is unreadable', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-probe-'));
    await expect(ffprobeDuration(join(dir, 'ghost.wav'))).resolves.toBeUndefined();
    const garbage = join(dir, 'broken.wav');
    await writeFile(garbage, 'not a wav');
    await expect(ffprobeDuration(garbage)).resolves.toBeUndefined();
  });

  it('honours an explicit binary path', async () => {
    await expect(ffprobeDuration('/nope.wav', 'definitely-not-a-real-binary')).resolves.toBeUndefined();
  });
});

describe('LocalFolderSource probe integration', () => {
  it('fills durationSec from the default ffprobe path', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-local-probe-'));
    await writeFile(join(dir, 'Probe - Track.wav'), pcmWav(1.75));
    const local = new LocalFolderSource({ root: dir });
    const { tracks } = await local.search({ text: 'probe' });
    expect(tracks[0]?.durationSec).toBeCloseTo(1.75, 1);
  });

  it('stops at maxDepth 0 (root only)', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-depth-'));
    const { mkdir } = await import('node:fs/promises');
    await mkdir(join(dir, 'nested'));
    await writeFile(join(dir, 'Root - File.mp3'), 'x');
    await writeFile(join(dir, 'nested', 'Deep - File.mp3'), 'x');
    const shallow = new LocalFolderSource({ root: dir, maxDepth: 0, probe: async () => undefined });
    expect(await shallow.refresh()).toBe(1);
    const deep = new LocalFolderSource({ root: dir, probe: async () => undefined });
    expect(await deep.refresh()).toBe(2);
  });

  it('falls back to a generic mime type for an extension it does not know', async () => {
    const dir = await mkdtemp(join(tmpdir(), 'openmix-mime-'));
    await writeFile(join(dir, 'Weird - File.bin'), 'x');
    const local = new LocalFolderSource({ root: dir, extensions: ['.bin'], probe: async () => undefined });
    await local.refresh();
    const stream = await local.getStreamUrl(join(dir, 'Weird - File.bin'));
    expect(stream.mimeType).toBe('application/octet-stream');
  });

  it('lists the supported extensions without duplicates', () => {
    expect(new Set(SUPPORTED_EXTENSIONS).size).toBe(SUPPORTED_EXTENSIONS.length);
    expect(SUPPORTED_EXTENSIONS).toContain('.mp3');
  });

  it('keeps a filename with no separator as the title', () => {
    expect(parseFilename('interlude.mp3')).toEqual({ artist: '', title: 'interlude' });
    expect(parseFilename('unknown.flac').artist).toBe('');
  });
});
