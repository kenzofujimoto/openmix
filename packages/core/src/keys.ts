/**
 * Musical key parsing and Camelot wheel helpers (harmonic mixing).
 *
 * Canonical tonal names use sharps (C#, D#, F#, G#, A#). The Camelot wheel is
 * the standard 12-position wheel where the number is the position and the
 * letter is the mode: A = minor, B = major.
 */

export type Mode = 'major' | 'minor';

export interface MusicalKey {
  /** Canonical tonic, sharp spelling (e.g. "F#", "A"). */
  tonic: string;
  mode: Mode;
}

export interface CamelotKey {
  /** 1..12 */
  number: number;
  /** 'A' = minor, 'B' = major */
  letter: 'A' | 'B';
}

export type HarmonicRelation = 'same' | 'relative' | 'adjacent' | 'energy-boost' | 'none';

export interface HarmonicCompatibility {
  compatible: boolean;
  relation: HarmonicRelation;
}

const LETTER_SEMITONE: Record<string, number> = {
  C: 0,
  D: 2,
  E: 4,
  F: 5,
  G: 7,
  A: 9,
  B: 11,
};

const SHARP_NAMES = ['C', 'C#', 'D', 'D#', 'E', 'F', 'F#', 'G', 'G#', 'A', 'A#', 'B'] as const;

/** Camelot code indexed by pitch class (0 = C). */
const MAJOR_CAMELOT_BY_PC = ['8B', '3B', '10B', '5B', '12B', '7B', '2B', '9B', '4B', '11B', '6B', '1B'] as const;
const MINOR_CAMELOT_BY_PC = ['5A', '12A', '7A', '2A', '9A', '4A', '11A', '6A', '1A', '8A', '3A', '10A'] as const;

const KEY_PATTERN = /^([A-Ga-g])([#b♯♭]?)\s*(maj(?:or)?|min(?:or)?|[mM])?$/;

function accidentalOffset(accidental: string): number {
  if (accidental === '#' || accidental === '♯') return 1;
  if (accidental === 'b' || accidental === '♭') return -1;
  return 0;
}

function mod12(value: number): number {
  return ((value % 12) + 12) % 12;
}

function tonicPitchClass(tonic: string): number {
  const parsed = parseKey(`${tonic} major`);
  if (!parsed) throw new Error(`Invalid tonic: "${tonic}"`);
  return (LETTER_SEMITONE[parsed.tonic[0] as string] ?? 0) + accidentalOffset(parsed.tonic[1] ?? '');
}

/**
 * Parse common key spellings: "A minor", "Am", "A min", "C major", "Cmaj",
 * "F#m", "Gb minor", "C". A bare note name is treated as major.
 * Returns `null` when the input is not a recognizable key.
 */
export function parseKey(input: string): MusicalKey | null {
  const match = KEY_PATTERN.exec(input.trim());
  if (!match) return null;
  const letter = (match[1] as string).toUpperCase();
  const accidental = match[2] ?? '';
  const suffix = match[3];
  const mode: Mode =
    suffix === undefined ? 'major' : suffix === 'm' || suffix.toLowerCase().startsWith('min') ? 'minor' : 'major';
  const pc = mod12((LETTER_SEMITONE[letter] as number) + accidentalOffset(accidental));
  return { tonic: SHARP_NAMES[pc] as string, mode };
}

/** Format a musical key in canonical form, e.g. "A minor", "C major". */
export function formatKey(key: MusicalKey): string {
  return `${key.tonic} ${key.mode}`;
}

/** Parse a Camelot code such as "8A" or "8b". Throws on invalid codes. */
export function parseCamelot(code: string): CamelotKey {
  const match = /^([1-9]|1[0-2])([ABab])$/.exec(code.trim());
  if (!match) throw new Error(`Invalid Camelot code: "${code}"`);
  return { number: Number(match[1]), letter: (match[2] as string).toUpperCase() as 'A' | 'B' };
}

export function formatCamelot(key: CamelotKey): string {
  return `${key.number}${key.letter}`;
}

/** Convert a musical key to its Camelot wheel code. */
export function keyToCamelot(key: MusicalKey): string {
  const pc = mod12(tonicPitchClass(key.tonic));
  return (key.mode === 'major' ? MAJOR_CAMELOT_BY_PC[pc] : MINOR_CAMELOT_BY_PC[pc]) as string;
}

/** Convert a Camelot code to its musical key (sharp spelling). */
export function camelotToKey(code: string): MusicalKey {
  const camelot = parseCamelot(code);
  const table: readonly string[] = camelot.letter === 'B' ? MAJOR_CAMELOT_BY_PC : MINOR_CAMELOT_BY_PC;
  const pc = table.indexOf(formatCamelot(camelot));
  if (pc < 0) throw new Error(`Camelot code not on the wheel: "${code}"`);
  return { tonic: SHARP_NAMES[pc] as string, mode: camelot.letter === 'B' ? 'major' : 'minor' };
}

/** Parse a free-form key ("F#m", "A minor") straight to a Camelot code. */
export function keyNameToCamelot(input: string): string | null {
  const key = parseKey(input);
  return key ? keyToCamelot(key) : null;
}

function wrapNumber(value: number): number {
  return ((value - 1 + 12) % 12) + 1;
}

/**
 * Standard harmonic neighbours: the relative key (letter swap), the previous
 * and the next number on the wheel with the same letter.
 */
export function camelotNeighbors(code: string): string[] {
  const { number, letter } = parseCamelot(code);
  const other: 'A' | 'B' = letter === 'A' ? 'B' : 'A';
  return [`${number}${other}`, `${wrapNumber(number - 1)}${letter}`, `${wrapNumber(number + 1)}${letter}`];
}

/**
 * "Energy boost" move: +7 positions on the wheel keeping the mode
 * (e.g. 8A -> 3A). Directional by convention.
 */
export function energyBoostCode(code: string): string {
  const { number, letter } = parseCamelot(code);
  return `${wrapNumber(number + 7)}${letter}`;
}

/**
 * Classify the harmonic move from `a` to `b`.
 * Compatible: same key, relative key, adjacent number or a +7 energy boost.
 */
export function harmonicCompatibility(a: string, b: string): HarmonicCompatibility {
  const from = parseCamelot(a);
  const to = parseCamelot(b);
  const diff = ((to.number - from.number) % 12 + 12) % 12;
  if (from.number === to.number && from.letter === to.letter) return { compatible: true, relation: 'same' };
  if (from.number === to.number) return { compatible: true, relation: 'relative' };
  if (from.letter === to.letter && (diff === 1 || diff === 11)) return { compatible: true, relation: 'adjacent' };
  if (from.letter === to.letter && diff === 7) return { compatible: true, relation: 'energy-boost' };
  return { compatible: false, relation: 'none' };
}
