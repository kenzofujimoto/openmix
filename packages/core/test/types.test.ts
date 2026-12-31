import { describe, expect, it } from 'vitest';
import { STEM_NAMES, makeTrackId, parseTrackId } from '../src/index';

describe('track ids', () => {
  it('builds and parses a provider track id', () => {
    const id = makeTrackId('deezer', '3135556');
    expect(id).toBe('deezer:3135556');
    expect(parseTrackId(id)).toEqual({ source: 'deezer', sourceTrackId: '3135556' });
  });

  it('keeps colons inside the source track id (Windows drive letters)', () => {
    const id = makeTrackId('local', 'C:\\Music\\Artist - Title.mp3');
    expect(parseTrackId(id)).toEqual({ source: 'local', sourceTrackId: 'C:\\Music\\Artist - Title.mp3' });
  });

  it('rejects invalid source ids and empty track ids', () => {
    expect(() => makeTrackId('', 'x')).toThrow(/Invalid source id/);
    expect(() => makeTrackId('bad:source', 'x')).toThrow(/Invalid source id/);
    expect(() => makeTrackId('local', '')).toThrow(/must not be empty/);
  });

  it('rejects malformed global track ids', () => {
    for (const bad of ['', 'nocolon', ':abc', 'abc:']) {
      expect(() => parseTrackId(bad)).toThrow(/Invalid track id/);
    }
  });
});

describe('stem names', () => {
  it('lists the four stems of the 4-stem model', () => {
    expect(STEM_NAMES).toEqual(['vocals', 'drums', 'bass', 'other']);
  });
});
