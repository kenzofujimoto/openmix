//! Musical key parsing and Camelot wheel helpers (harmonic mixing).
//!
//! Canonical tonal names use sharps (C#, D#, F#, G#, A#). The Camelot wheel is
//! the standard 12-position wheel: number = position, letter A = minor, B = major.

use serde::{Deserialize, Serialize};

use crate::types::SourceError;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Mode {
    Major,
    Minor,
}

impl Mode {
    pub fn as_str(self) -> &'static str {
        match self {
            Mode::Major => "major",
            Mode::Minor => "minor",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MusicalKey {
    /// Canonical tonic, sharp spelling (e.g. "F#", "A").
    pub tonic: String,
    pub mode: Mode,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CamelotKey {
    /// 1..=12
    pub number: u8,
    /// true = B (major), false = A (minor)
    pub letter: char,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum HarmonicRelation {
    Same,
    Relative,
    Adjacent,
    EnergyBoost,
    None,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HarmonicCompatibility {
    pub compatible: bool,
    pub relation: HarmonicRelation,
}

const SHARP_NAMES: [&str; 12] =
    ["C", "C#", "D", "D#", "E", "F", "F#", "G", "G#", "A", "A#", "B"];

/// Camelot code indexed by pitch class (0 = C).
const MAJOR_CAMELOT_BY_PC: [&str; 12] =
    ["8B", "3B", "10B", "5B", "12B", "7B", "2B", "9B", "4B", "11B", "6B", "1B"];
const MINOR_CAMELOT_BY_PC: [&str; 12] =
    ["5A", "12A", "7A", "2A", "9A", "4A", "11A", "6A", "1A", "8A", "3A", "10A"];

fn letter_semitone(letter: char) -> Option<usize> {
    match letter {
        'C' => Some(0),
        'D' => Some(2),
        'E' => Some(4),
        'F' => Some(5),
        'G' => Some(7),
        'A' => Some(9),
        'B' => Some(11),
        _ => None,
    }
}

fn accidental_offset(accidental: Option<char>) -> i32 {
    match accidental {
        Some('#') | Some('♯') => 1,
        Some('b') | Some('♭') => -1,
        _ => 0,
    }
}

fn mod12(value: i32) -> usize {
    ((value % 12) + 12) as usize % 12
}

/// Parse common key spellings: "A minor", "Am", "A min", "C major", "Cmaj",
/// "F#m", "Gb minor", "C". A bare note name is major; "AM" (capital M) is major
/// too, matching the m-minor / M-major convention.
pub fn parse_key(input: &str) -> Option<MusicalKey> {
    let text = input.trim();
    let mut chars = text.chars();
    let letter = chars.next()?.to_ascii_uppercase();
    let base = letter_semitone(letter)?;
    let rest: String = chars.collect();
    let mut it = rest.chars().peekable();
    let acc = match it.peek() {
        Some(c) if matches!(c, '#' | '♯' | 'b' | '♭') => {
            if matches!(c, 'b') {
                // A trailing bare 'b' with nothing else is not an accidental
                // ("B" handled before), but "Bb" is: consume it.
            }
            Some(it.next().unwrap())
        }
        _ => None,
    };
    while it.peek().is_some_and(|c| c.is_whitespace()) {
        it.next();
    }
    let suffix: String = it.collect();
    let mode = if suffix.is_empty() {
        Mode::Major
    } else if suffix == "m" || suffix.to_lowercase().starts_with("min") {
        Mode::Minor
    } else if suffix == "M" || suffix.to_lowercase().starts_with("maj") {
        Mode::Major
    } else {
        return None;
    };
    let pc = mod12(base as i32 + accidental_offset(acc));
    Some(MusicalKey { tonic: SHARP_NAMES[pc].to_string(), mode })
}

/// Format a musical key in canonical form, e.g. "A minor", "C major".
pub fn format_key(key: &MusicalKey) -> String {
    format!("{} {}", key.tonic, key.mode.as_str())
}

/// Parse a Camelot code such as "8A" or "8b".
pub fn parse_camelot(code: &str) -> Result<CamelotKey, SourceError> {
    let text = code.trim();
    let invalid = || SourceError::new("core", format!("Invalid Camelot code: \"{code}\""));
    let (digits, letter) = text.split_at(text.len() - 1);
    let letter = letter.chars().next().ok_or_else(invalid)?.to_ascii_uppercase();
    if !matches!(letter, 'A' | 'B') {
        return Err(invalid());
    }
    let number: u8 = digits.parse().map_err(|_| invalid())?;
    if !(1..=12).contains(&number) {
        return Err(invalid());
    }
    Ok(CamelotKey { number, letter })
}

pub fn format_camelot(key: CamelotKey) -> String {
    format!("{}{}", key.number, key.letter)
}

fn tonic_pitch_class(tonic: &str) -> Result<usize, SourceError> {
    let key = parse_key(&format!("{tonic} major"))
        .ok_or_else(|| SourceError::new("core", format!("Invalid tonic: \"{tonic}\"")))?;
    let first = key.tonic.chars().next().unwrap_or('C');
    Ok(mod12(
        letter_semitone(first).unwrap_or(0) as i32
            + accidental_offset(if key.tonic.len() > 1 { key.tonic.chars().nth(1) } else { None }),
    ))
}

/// Convert a musical key to its Camelot wheel code.
pub fn key_to_camelot(key: &MusicalKey) -> Result<String, SourceError> {
    let pc = tonic_pitch_class(&key.tonic)?;
    Ok(match key.mode {
        Mode::Major => MAJOR_CAMELOT_BY_PC[pc],
        Mode::Minor => MINOR_CAMELOT_BY_PC[pc],
    }
    .to_string())
}

/// Convert a Camelot code to its musical key (sharp spelling).
pub fn camelot_to_key(code: &str) -> Result<MusicalKey, SourceError> {
    let camelot = parse_camelot(code)?;
    let formatted = format_camelot(camelot);
    let table: &[&str; 12] = if camelot.letter == 'B' { &MAJOR_CAMELOT_BY_PC } else { &MINOR_CAMELOT_BY_PC };
    let pc = table
        .iter()
        .position(|entry| *entry == formatted)
        .ok_or_else(|| SourceError::new("core", format!("Camelot code not on the wheel: \"{code}\"")))?;
    Ok(MusicalKey {
        tonic: SHARP_NAMES[pc].to_string(),
        mode: if camelot.letter == 'B' { Mode::Major } else { Mode::Minor },
    })
}

/// Parse a free-form key ("F#m", "A minor") straight to a Camelot code.
pub fn key_name_to_camelot(input: &str) -> Option<String> {
    parse_key(input).and_then(|key| key_to_camelot(&key).ok())
}

fn wrap_number(value: i32) -> u8 {
    ((value - 1 + 12) % 12 + 1) as u8
}

/// Standard harmonic neighbours: the relative key (letter swap), then the
/// previous and next number on the wheel with the same letter.
pub fn camelot_neighbors(code: &str) -> Vec<String> {
    let key = parse_camelot(code).expect("neighbors called with a valid code");
    let other = if key.letter == 'A' { 'B' } else { 'A' };
    vec![
        format!("{}{}", key.number, other),
        format!("{}{}", wrap_number(key.number as i32 - 1), key.letter),
        format!("{}{}", wrap_number(key.number as i32 + 1), key.letter),
    ]
}

/// "Energy boost" move: +7 positions keeping the mode (8A -> 3A).
pub fn energy_boost_code(code: &str) -> String {
    let key = parse_camelot(code).expect("energy boost called with a valid code");
    format!("{}{}", wrap_number(key.number as i32 + 7), key.letter)
}

/// Classify the harmonic move from `a` to `b`. Compatible: same key, relative
/// key, adjacent number or the +7 energy boost.
pub fn harmonic_compatibility(a: &str, b: &str) -> HarmonicCompatibility {
    let from = parse_camelot(a).expect("compatibility called with valid codes");
    let to = parse_camelot(b).expect("compatibility called with valid codes");
    let diff = ((to.number as i32 - from.number as i32) % 12 + 12) % 12;
    if from.number == to.number && from.letter == to.letter {
        return HarmonicCompatibility { compatible: true, relation: HarmonicRelation::Same };
    }
    if from.number == to.number {
        return HarmonicCompatibility { compatible: true, relation: HarmonicRelation::Relative };
    }
    if from.letter == to.letter && (diff == 1 || diff == 11) {
        return HarmonicCompatibility { compatible: true, relation: HarmonicRelation::Adjacent };
    }
    if from.letter == to.letter && diff == 7 {
        return HarmonicCompatibility { compatible: true, relation: HarmonicRelation::EnergyBoost };
    }
    HarmonicCompatibility { compatible: false, relation: HarmonicRelation::None }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_common_spellings() {
        let cases = [
            ("A minor", "A", Mode::Minor),
            ("Am", "A", Mode::Minor),
            ("A min", "A", Mode::Minor),
            ("C major", "C", Mode::Major),
            ("Cmaj", "C", Mode::Major),
            ("F#m", "F#", Mode::Minor),
            ("Gb minor", "F#", Mode::Minor),
            ("C", "C", Mode::Major),
            ("AM", "A", Mode::Major),
        ];
        for (input, tonic, mode) in cases {
            let key = parse_key(input).unwrap_or_else(|| panic!("failed to parse {input}"));
            assert_eq!(key.tonic, tonic, "{input} tonic");
            assert_eq!(key.mode, mode, "{input} mode");
        }
        assert_eq!(parse_key("H major"), None);
        assert_eq!(parse_key(""), None);
        assert_eq!(parse_key("Cm7"), None);
    }

    #[test]
    fn camelot_round_trip() {
        assert_eq!(key_to_camelot(&MusicalKey { tonic: "A".into(), mode: Mode::Minor }).unwrap(), "8A");
        assert_eq!(key_to_camelot(&MusicalKey { tonic: "C".into(), mode: Mode::Major }).unwrap(), "8B");
        assert_eq!(camelot_to_key("8A").unwrap(), MusicalKey { tonic: "A".into(), mode: Mode::Minor });
        assert_eq!(key_name_to_camelot("F#m").as_deref(), Some("2A"));
        for code in ["1A", "6A", "12A", "1B", "8B", "12B"] {
            let key = camelot_to_key(code).unwrap();
            assert_eq!(key_to_camelot(&key).unwrap(), code, "round trip {code}");
        }
    }

    #[test]
    fn rejects_invalid_codes() {
        assert!(parse_camelot("13A").is_err());
        assert!(parse_camelot("0A").is_err());
        assert!(parse_camelot("8C").is_err());
        assert!(parse_camelot("A8").is_err());
        assert_eq!(format_camelot(parse_camelot("8b").unwrap()), "8B");
    }

    #[test]
    fn neighbours_and_boost() {
        assert_eq!(camelot_neighbors("8A"), vec!["8B", "7A", "9A"]);
        assert_eq!(camelot_neighbors("12B"), vec!["12A", "11B", "1B"]);
        assert_eq!(energy_boost_code("8A"), "3A");
        assert_eq!(energy_boost_code("6B"), "1B");
    }

    #[test]
    fn compatibility_classification() {
        let cases = [
            ("8A", "8A", HarmonicRelation::Same, true),
            ("8A", "8B", HarmonicRelation::Relative, true),
            ("8A", "9A", HarmonicRelation::Adjacent, true),
            ("8A", "7A", HarmonicRelation::Adjacent, true),
            ("8A", "3A", HarmonicRelation::EnergyBoost, true),
            ("8A", "1A", HarmonicRelation::None, false),
            ("8A", "9B", HarmonicRelation::None, false),
        ];
        for (a, b, relation, compatible) in cases {
            let result = harmonic_compatibility(a, b);
            assert_eq!(result.relation, relation, "{a}->{b}");
            assert_eq!(result.compatible, compatible, "{a}->{b}");
        }
    }

    #[test]
    fn wheel_is_consistent_with_pitch_classes() {
        // A (pc 9) minor is 8A; the +7 boost (3A) is E minor (pc 4).
        assert_eq!(key_name_to_camelot("E minor").as_deref(), Some("3A"));
        // Relative pair shares the number.
        assert_eq!(key_name_to_camelot("C major").as_deref(), Some("8B"));
    }
}
