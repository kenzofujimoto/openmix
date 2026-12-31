import { describe, expect, it } from 'vitest';
import {
  camelotNeighbors,
  camelotToKey,
  energyBoostCode,
  formatCamelot,
  formatKey,
  harmonicCompatibility,
  keyNameToCamelot,
  keyToCamelot,
  parseCamelot,
  parseKey,
} from '../src/index';

describe('parseKey', () => {
  it.each([
    ['A minor', 'A', 'minor'],
    ['Am', 'A', 'minor'],
    ['A min', 'A', 'minor'],
    ['  a minor  ', 'A', 'minor'],
    ['C major', 'C', 'major'],
    ['Cmaj', 'C', 'major'],
    ['C', 'C', 'major'],
    ['F#m', 'F#', 'minor'],
    ['Gb minor', 'F#', 'minor'],
    ['Bbm', 'A#', 'minor'],
    ['D♭ major', 'C#', 'major'],
    ['g#m', 'G#', 'minor'],
  ])('parses %j into %s %s (canonical sharp spelling)', (input, tonic, mode) => {
    expect(parseKey(input)).toEqual({ tonic, mode });
  });

  it.each(['', 'H minor', 'Am7', 'A something', 'minor', 'A##'])('rejects %j', (input) => {
    expect(parseKey(input)).toBeNull();
  });

  it('formats canonical keys', () => {
    expect(formatKey({ tonic: 'A', mode: 'minor' })).toBe('A minor');
    expect(formatKey({ tonic: 'C', mode: 'major' })).toBe('C major');
  });
});

describe('Camelot wheel', () => {
  it.each([
    ['A minor', '8A'],
    ['E minor', '9A'],
    ['B minor', '10A'],
    ['F# minor', '11A'],
    ['C# minor', '12A'],
    ['G# minor', '1A'],
    ['D# minor', '2A'],
    ['A# minor', '3A'],
    ['F minor', '4A'],
    ['C minor', '5A'],
    ['G minor', '6A'],
    ['D minor', '7A'],
    ['C major', '8B'],
    ['G major', '9B'],
    ['D major', '10B'],
    ['A major', '11B'],
    ['E major', '12B'],
    ['B major', '1B'],
    ['F# major', '2B'],
    ['Db major', '3B'],
    ['Ab major', '4B'],
    ['Eb major', '5B'],
    ['Bb major', '6B'],
    ['F major', '7B'],
  ])('maps %s to %s', (key, code) => {
    expect(keyToCamelot(parseKey(key)!)).toBe(code);
  });

  it('maps all 24 Camelot codes back to keys that round-trip', () => {
    for (let number = 1; number <= 12; number++) {
      for (const letter of ['A', 'B'] as const) {
        const code = `${number}${letter}`;
        const key = camelotToKey(code);
        expect(keyToCamelot(key)).toBe(code);
        expect(camelotToKey(code.toLowerCase())).toEqual(key);
      }
    }
    expect(camelotToKey('8A')).toEqual({ tonic: 'A', mode: 'minor' });
    expect(camelotToKey('8B')).toEqual({ tonic: 'C', mode: 'major' });
    expect(camelotToKey('3B')).toEqual({ tonic: 'C#', mode: 'major' });
  });

  it('parses and formats Camelot codes', () => {
    expect(parseCamelot(' 8a ')).toEqual({ number: 8, letter: 'A' });
    expect(formatCamelot({ number: 12, letter: 'B' })).toBe('12B');
    for (const bad of ['0A', '13A', '8C', 'A8', '', '8 A']) {
      expect(() => parseCamelot(bad)).toThrow(/Invalid Camelot code/);
    }
  });

  it('converts free-form key names straight to Camelot', () => {
    expect(keyNameToCamelot('F#m')).toBe('11A');
    expect(keyNameToCamelot('Bbm')).toBe('3A');
    expect(keyNameToCamelot('not a key')).toBeNull();
  });

  it('lists harmonic neighbours with wraparound', () => {
    expect(camelotNeighbors('8A')).toEqual(['8B', '7A', '9A']);
    expect(camelotNeighbors('1A')).toEqual(['1B', '12A', '2A']);
    expect(camelotNeighbors('12B')).toEqual(['12A', '11B', '1B']);
  });

  it('computes the directional energy boost (+7 positions)', () => {
    expect(energyBoostCode('8A')).toBe('3A');
    expect(energyBoostCode('12A')).toBe('7A');
  });

  it('classifies harmonic moves', () => {
    expect(harmonicCompatibility('8A', '8A')).toEqual({ compatible: true, relation: 'same' });
    expect(harmonicCompatibility('8A', '8B')).toEqual({ compatible: true, relation: 'relative' });
    expect(harmonicCompatibility('8A', '9A')).toEqual({ compatible: true, relation: 'adjacent' });
    expect(harmonicCompatibility('8A', '7A')).toEqual({ compatible: true, relation: 'adjacent' });
    expect(harmonicCompatibility('8A', '3A')).toEqual({ compatible: true, relation: 'energy-boost' });
    expect(harmonicCompatibility('3A', '8A')).toEqual({ compatible: false, relation: 'none' });
    expect(harmonicCompatibility('8A', '3B')).toEqual({ compatible: false, relation: 'none' });
    expect(harmonicCompatibility('1A', '12A')).toEqual({ compatible: true, relation: 'adjacent' });
    expect(harmonicCompatibility('12B', '1B')).toEqual({ compatible: true, relation: 'adjacent' });
  });
});
