//! SQLite-backed library: tracks, analyses, cues, crates, play history and the
//! cache bookkeeping the pipeline needs. Schema follows docs/ARCHITECTURE.md §7.
//!
//! `rusqlite` (bundled SQLite) is the desktop store. All methods are blocking
//! and cheap; the app wraps `Library` in its own concurrency as needed.

use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

use openmix_core::beatgrid::BeatGrid;
use openmix_core::types::{LicenseKind, TrackMetadata};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: i64 = 1;

pub fn now_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|since| since.as_millis() as i64)
        .unwrap_or(0)
}

const MIGRATIONS: &[(i64, &str)] = &[(
    1,
    r#"
    CREATE TABLE tracks(
      id TEXT PRIMARY KEY, source TEXT NOT NULL, source_track_id TEXT NOT NULL,
      title TEXT NOT NULL, artist TEXT NOT NULL DEFAULT '', album TEXT,
      duration_sec REAL, artwork_url TEXT, isrc TEXT,
      license_kind TEXT NOT NULL, license_name TEXT NOT NULL, license_url TEXT,
      allows_remix INTEGER NOT NULL DEFAULT 0, is_preview INTEGER NOT NULL DEFAULT 0,
      source_url TEXT, attribution TEXT, bpm_hint REAL, gain_hint_db REAL,
      added_at INTEGER NOT NULL
    );
    CREATE TABLE analyses(
      track_id TEXT PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
      bpm REAL NOT NULL, key_camelot TEXT NOT NULL, key_organic TEXT NOT NULL,
      key_strength REAL, beat_anchor_sec REAL NOT NULL, beats_per_bar INTEGER NOT NULL,
      confidence REAL, analyzer_version TEXT NOT NULL, analyzed_at INTEGER NOT NULL,
      alternatives TEXT
    );
    CREATE TABLE stem_sets(
      id INTEGER PRIMARY KEY AUTOINCREMENT, track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
      model TEXT NOT NULL, sample_rate INTEGER NOT NULL, created_at INTEGER NOT NULL, ready INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE stems(
      stem_set_id INTEGER NOT NULL REFERENCES stem_sets(id) ON DELETE CASCADE,
      name TEXT NOT NULL, path TEXT NOT NULL, gain_db REAL NOT NULL DEFAULT 0,
      PRIMARY KEY (stem_set_id, name)
    );
    CREATE TABLE cues(
      track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
      kind TEXT NOT NULL, idx INTEGER NOT NULL, label TEXT, position_sec REAL NOT NULL,
      length_sec REAL, color TEXT,
      PRIMARY KEY (track_id, kind, idx)
    );
    CREATE TABLE waveforms(
      track_id TEXT PRIMARY KEY REFERENCES tracks(id) ON DELETE CASCADE,
      path TEXT NOT NULL, columns INTEGER NOT NULL, created_at INTEGER NOT NULL,
      accessed_at INTEGER NOT NULL, bytes INTEGER NOT NULL DEFAULT 0
    );
    CREATE TABLE crates(
      id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE,
      position INTEGER NOT NULL, created_at INTEGER NOT NULL
    );
    CREATE TABLE crate_tracks(
      crate_id INTEGER NOT NULL REFERENCES crates(id) ON DELETE CASCADE,
      track_id TEXT NOT NULL REFERENCES tracks(id) ON DELETE CASCADE,
      position INTEGER NOT NULL, added_at INTEGER NOT NULL,
      PRIMARY KEY (crate_id, track_id)
    );
    CREATE TABLE play_history(
      id INTEGER PRIMARY KEY AUTOINCREMENT, track_id TEXT NOT NULL, deck TEXT NOT NULL,
      started_at INTEGER NOT NULL, ended_at INTEGER, mixed_in_track_id TEXT
    );
    CREATE TABLE jobs(
      id INTEGER PRIMARY KEY AUTOINCREMENT, track_id TEXT NOT NULL, kind TEXT NOT NULL,
      state TEXT NOT NULL, priority INTEGER NOT NULL DEFAULT 50, attempts INTEGER NOT NULL DEFAULT 0,
      last_error TEXT, payload TEXT, progress REAL NOT NULL DEFAULT 0, updated_at INTEGER NOT NULL
    );
    CREATE INDEX idx_tracks_isrc ON tracks(isrc);
    CREATE INDEX idx_jobs_state ON jobs(state, priority, id);
    "#,
)];

pub struct Library {
    conn: Connection,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct AnalysisRow {
    pub track_id: String,
    pub bpm: f64,
    pub key_camelot: String,
    pub key_organic: String,
    pub key_strength: Option<f64>,
    pub beat_anchor_sec: f64,
    pub beats_per_bar: u32,
    pub confidence: Option<f64>,
    pub analyzer_version: String,
    pub analyzed_at: i64,
    pub alternatives: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CueRow {
    pub track_id: String,
    pub kind: String,
    pub idx: i64,
    pub label: Option<String>,
    pub position_sec: f64,
    pub length_sec: Option<f64>,
    pub color: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct CrateRow {
    pub id: i64,
    pub name: String,
    pub position: i64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PlayRecord {
    pub id: i64,
    pub track_id: String,
    pub deck: String,
    pub started_at: i64,
    pub ended_at: Option<i64>,
    pub mixed_in_track_id: Option<String>,
}

impl Library {
    pub fn open(path: impl AsRef<Path>) -> Result<Self, rusqlite::Error> {
        // first run has no ~/.openmix yet; SQLite will not create parents
        let path = path.as_ref();
        if let Some(dir) = path.parent() {
            if !dir.as_os_str().is_empty() && !dir.exists() {
                std::fs::create_dir_all(dir).map_err(|error| {
                    rusqlite::Error::SqliteFailure(
                        rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_CANTOPEN),
                        Some(format!(
                            "cannot create database directory {}: {error}",
                            dir.display()
                        )),
                    )
                })?;
            }
        }
        let conn = Connection::open(path)?;
        Self::init(conn)
    }

    pub fn in_memory() -> Result<Self, rusqlite::Error> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, rusqlite::Error> {
        conn.execute_batch("PRAGMA foreign_keys = ON; PRAGMA journal_mode = WAL;")?;
        conn.execute_batch(
            "CREATE TABLE IF NOT EXISTS schema_meta(version INTEGER NOT NULL, applied_at INTEGER NOT NULL)",
        )?;
        let current: Option<i64> = conn
            .query_row("SELECT MAX(version) FROM schema_meta", [], |row| row.get(0))
            .optional()?
            .flatten();
        let current = current.unwrap_or(0);
        for (version, sql) in MIGRATIONS {
            if *version > current {
                let tx = conn.unchecked_transaction()?;
                tx.execute_batch(sql)?;
                tx.execute(
                    "INSERT INTO schema_meta(version, applied_at) VALUES(?1, ?2)",
                    params![version, now_ms()],
                )?;
                tx.commit()?;
            }
        }
        Ok(Self { conn })
    }

    pub fn version(&self) -> Result<i64, rusqlite::Error> {
        Ok(self
            .conn
            .query_row("SELECT COALESCE(MAX(version), 0) FROM schema_meta", [], |row| row.get(0))?)
    }

    pub fn conn(&self) -> &Connection {
        &self.conn
    }

    // --- tracks ------------------------------------------------------------

    pub fn upsert_track(&self, track: &TrackMetadata) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO tracks(id, source, source_track_id, title, artist, album, duration_sec,
                artwork_url, isrc, license_kind, license_name, license_url, allows_remix, is_preview,
                source_url, attribution, bpm_hint, gain_hint_db, added_at)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19)
             ON CONFLICT(id) DO UPDATE SET title=excluded.title, artist=excluded.artist,
                album=excluded.album, duration_sec=excluded.duration_sec,
                artwork_url=excluded.artwork_url, isrc=excluded.isrc,
                license_kind=excluded.license_kind, license_name=excluded.license_name,
                license_url=excluded.license_url, allows_remix=excluded.allows_remix,
                is_preview=excluded.is_preview, source_url=excluded.source_url,
                attribution=excluded.attribution, bpm_hint=excluded.bpm_hint,
                gain_hint_db=excluded.gain_hint_db",
            params![
                track.id, track.source, track.source_track_id, track.title, track.artist,
                track.album, track.duration_sec, track.artwork_url, track.isrc,
                license_kind_str(track.license.kind), track.license.name, track.license.url,
                track.license.allows_remix as i64, track.is_preview as i64, track.source_url,
                track.attribution, track.bpm_hint, track.gain_hint_db, now_ms()
            ],
        )?;
        Ok(())
    }

    pub fn track(&self, id: &str) -> Result<Option<TrackMetadata>, rusqlite::Error> {
        self.conn
            .query_row(
                "SELECT id, source, source_track_id, title, artist, album, duration_sec,
                        artwork_url, isrc, license_kind, license_name, license_url,
                        allows_remix, is_preview, source_url, attribution, bpm_hint, gain_hint_db
                 FROM tracks WHERE id = ?1",
                params![id],
                |row| {
                    let kind: String = row.get(9)?;
                    Ok((
                        row.get::<_, String>(0)?,
                        row.get::<_, String>(1)?,
                        row.get::<_, String>(2)?,
                        row.get::<_, String>(3)?,
                        row.get::<_, String>(4)?,
                        row.get::<_, Option<String>>(5)?,
                        row.get::<_, Option<f64>>(6)?,
                        row.get::<_, Option<String>>(7)?,
                        row.get::<_, Option<String>>(8)?,
                        kind,
                        row.get::<_, String>(10)?,
                        row.get::<_, Option<String>>(11)?,
                        row.get::<_, i64>(12)? != 0,
                        row.get::<_, i64>(13)? != 0,
                        row.get::<_, Option<String>>(14)?,
                        row.get::<_, Option<String>>(15)?,
                        row.get::<_, Option<f64>>(16)?,
                        row.get::<_, Option<f64>>(17)?,
                    ))
                },
            )
            .optional()
            .map(|maybe| maybe.map(build_track))
    }

    pub fn list_tracks(&self, limit: usize) -> Result<Vec<TrackMetadata>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT id, source, source_track_id, title, artist, album, duration_sec,
                    artwork_url, isrc, license_kind, license_name, license_url,
                    allows_remix, is_preview, source_url, attribution, bpm_hint, gain_hint_db
             FROM tracks ORDER BY added_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok((
                row.get::<_, String>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, String>(3)?,
                row.get::<_, String>(4)?,
                row.get::<_, Option<String>>(5)?,
                row.get::<_, Option<f64>>(6)?,
                row.get::<_, Option<String>>(7)?,
                row.get::<_, Option<String>>(8)?,
                row.get::<_, String>(9)?,
                row.get::<_, String>(10)?,
                row.get::<_, Option<String>>(11)?,
                row.get::<_, i64>(12)? != 0,
                row.get::<_, i64>(13)? != 0,
                row.get::<_, Option<String>>(14)?,
                row.get::<_, Option<String>>(15)?,
                row.get::<_, Option<f64>>(16)?,
                row.get::<_, Option<f64>>(17)?,
            ))
        })?;
        rows.map(|row| row.map(build_track)).collect()
    }

    // --- analyses -----------------------------------------------------------

    #[allow(clippy::too_many_arguments)]
    pub fn save_analysis(
        &self,
        track_id: &str,
        grid: &BeatGrid,
        key_camelot: &str,
        key_organic: &str,
        key_strength: Option<f64>,
        analyzer_version: &str,
        alternatives: Option<&str>,
    ) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO analyses(track_id, bpm, key_camelot, key_organic, key_strength,
                beat_anchor_sec, beats_per_bar, confidence, analyzer_version, analyzed_at, alternatives)
             VALUES(?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11)
             ON CONFLICT(track_id) DO UPDATE SET bpm=excluded.bpm, key_camelot=excluded.key_camelot,
                key_organic=excluded.key_organic, key_strength=excluded.key_strength,
                beat_anchor_sec=excluded.beat_anchor_sec, beats_per_bar=excluded.beats_per_bar,
                confidence=excluded.confidence, analyzer_version=excluded.analyzer_version,
                analyzed_at=excluded.analyzed_at, alternatives=excluded.alternatives",
            params![
                track_id, grid.bpm, key_camelot, key_organic, key_strength, grid.anchor_sec,
                grid.beats_per_bar as i64, grid.confidence, analyzer_version, now_ms(), alternatives
            ],
        )?;
        Ok(())
    }

    pub fn analysis(&self, track_id: &str) -> Result<Option<AnalysisRow>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT track_id, bpm, key_camelot, key_organic, key_strength, beat_anchor_sec,
                    beats_per_bar, confidence, analyzer_version, analyzed_at, alternatives
             FROM analyses WHERE track_id = ?1",
        )?;
        stmt.query_row(params![track_id], |row| {
            Ok(AnalysisRow {
                track_id: row.get(0)?,
                bpm: row.get(1)?,
                key_camelot: row.get(2)?,
                key_organic: row.get(3)?,
                key_strength: row.get(4)?,
                beat_anchor_sec: row.get(5)?,
                beats_per_bar: row.get::<_, i64>(6)? as u32,
                confidence: row.get(7)?,
                analyzer_version: row.get(8)?,
                analyzed_at: row.get(9)?,
                alternatives: row.get(10)?,
            })
        })
        .optional()
    }

    // --- cues -----------------------------------------------------------------

    /// Replace the full set of hot cues for a track in one transaction.
    pub fn replace_hot_cues(&self, track_id: &str, cues: &[Option<f64>]) -> Result<(), rusqlite::Error> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute("DELETE FROM cues WHERE track_id = ?1 AND kind = 'hot'", params![track_id])?;
        for (idx, position) in cues.iter().enumerate() {
            if let Some(position) = position {
                tx.execute(
                    "INSERT INTO cues(track_id, kind, idx, position_sec) VALUES(?1, 'hot', ?2, ?3)",
                    params![track_id, idx as i64, position],
                )?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn hot_cues(&self, track_id: &str, slots: usize) -> Result<Vec<Option<f64>>, rusqlite::Error> {
        let mut out = vec![None; slots];
        let mut stmt = self.conn.prepare(
            "SELECT idx, position_sec FROM cues WHERE track_id = ?1 AND kind = 'hot'",
        )?;
        let rows = stmt.query_map(params![track_id], |row| Ok((row.get::<_, i64>(0)?, row.get::<_, f64>(1)?)))?;
        for row in rows {
            let (idx, position) = row?;
            if let Some(slot) = out.get_mut(idx as usize) {
                *slot = Some(position);
            }
        }
        Ok(out)
    }

    // --- crates ---------------------------------------------------------------

    pub fn create_crate(&self, name: &str) -> Result<i64, rusqlite::Error> {
        let next: i64 = self
            .conn
            .query_row("SELECT COALESCE(MAX(position), -1) + 1 FROM crates", [], |row| row.get(0))?;
        self.conn.execute(
            "INSERT INTO crates(name, position, created_at) VALUES(?1, ?2, ?3)",
            params![name, next, now_ms()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn crates(&self) -> Result<Vec<CrateRow>, rusqlite::Error> {
        let mut stmt = self.conn.prepare("SELECT id, name, position FROM crates ORDER BY position")?;
        let rows = stmt.query_map([], |row| {
            Ok(CrateRow { id: row.get(0)?, name: row.get(1)?, position: row.get(2)? })
        })?;
        rows.collect()
    }

    pub fn rename_crate(&self, id: i64, name: &str) -> Result<bool, rusqlite::Error> {
        Ok(self.conn.execute("UPDATE crates SET name = ?2 WHERE id = ?1", params![id, name])? > 0)
    }

    pub fn delete_crate(&self, id: i64) -> Result<bool, rusqlite::Error> {
        Ok(self.conn.execute("DELETE FROM crates WHERE id = ?1", params![id])? > 0)
    }

    pub fn add_to_crate(&self, crate_id: i64, track_id: &str) -> Result<(), rusqlite::Error> {
        let next: i64 = self.conn.query_row(
            "SELECT COALESCE(MAX(position), -1) + 1 FROM crate_tracks WHERE crate_id = ?1",
            params![crate_id],
            |row| row.get(0),
        )?;
        self.conn.execute(
            "INSERT OR REPLACE INTO crate_tracks(crate_id, track_id, position, added_at) VALUES(?1, ?2, ?3, ?4)",
            params![crate_id, track_id, next, now_ms()],
        )?;
        Ok(())
    }

    pub fn crate_tracks(&self, crate_id: i64) -> Result<Vec<String>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT track_id FROM crate_tracks WHERE crate_id = ?1 ORDER BY position",
        )?;
        let rows = stmt.query_map(params![crate_id], |row| row.get::<_, String>(0))?;
        rows.collect()
    }

    pub fn remove_from_crate(&self, crate_id: i64, track_id: &str) -> Result<bool, rusqlite::Error> {
        Ok(self.conn.execute(
            "DELETE FROM crate_tracks WHERE crate_id = ?1 AND track_id = ?2",
            params![crate_id, track_id],
        )? > 0)
    }

    // --- play history ----------------------------------------------------------

    /// Start a playback record; returns its id for [Library::end_play].
    pub fn start_play(&self, track_id: &str, deck: &str) -> Result<i64, rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO play_history(track_id, deck, started_at) VALUES(?1, ?2, ?3)",
            params![track_id, deck, now_ms()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn end_play(&self, id: i64, mixed_in_track_id: Option<&str>) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "UPDATE play_history SET ended_at = ?2, mixed_in_track_id = ?3 WHERE id = ?1",
            params![id, now_ms(), mixed_in_track_id],
        )?;
        Ok(())
    }

    pub fn history(&self, limit: usize) -> Result<Vec<PlayRecord>, rusqlite::Error> {
        let mut stmt = self.conn.prepare(
            "SELECT id, track_id, deck, started_at, ended_at, mixed_in_track_id
             FROM play_history ORDER BY started_at DESC LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit as i64], |row| {
            Ok(PlayRecord {
                id: row.get(0)?,
                track_id: row.get(1)?,
                deck: row.get(2)?,
                started_at: row.get(3)?,
                ended_at: row.get(4)?,
                mixed_in_track_id: row.get(5)?,
            })
        })?;
        rows.collect()
    }

    // --- stem sets -----------------------------------------------------------

    /// Register a finished separation: one stem_sets row + one per stem.
    pub fn register_stem_set(
        &self,
        track_id: &str,
        model: &str,
        sample_rate: u32,
        stems: &[(String, String, f64)], // (name, path, gain_db)
        ready: bool,
    ) -> Result<i64, rusqlite::Error> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT INTO stem_sets(track_id, model, sample_rate, created_at, ready) VALUES(?1, ?2, ?3, ?4, ?5)",
            params![track_id, model, sample_rate as i64, now_ms(), ready as i64],
        )?;
        let set_id = tx.last_insert_rowid();
        for (name, path, gain_db) in stems {
            tx.execute(
                "INSERT INTO stems(stem_set_id, name, path, gain_db) VALUES(?1, ?2, ?3, ?4)",
                params![set_id, name, path, gain_db],
            )?;
        }
        tx.commit()?;
        Ok(set_id)
    }

    /// Latest registered stem set for a track, if any.
    pub fn stem_set(&self, track_id: &str) -> Result<Option<(i64, String, Vec<(String, String, f64)>)>, rusqlite::Error> {
        let found: Option<(i64, String)> = self
            .conn
            .query_row(
                "SELECT id, model FROM stem_sets WHERE track_id = ?1 ORDER BY id DESC LIMIT 1",
                params![track_id],
                |row| Ok((row.get(0)?, row.get(1)?)),
            )
            .optional()?;
        let Some((set_id, model)) = found else { return Ok(None) };
        let mut stmt = self
            .conn
            .prepare("SELECT name, path, gain_db FROM stems WHERE stem_set_id = ?1 ORDER BY name")?;
        let rows = stmt.query_map(params![set_id], |row| Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?, row.get::<_, f64>(2)?)))?;
        let mut stems = Vec::new();
        for row in rows {
            stems.push(row?);
        }
        Ok(Some((set_id, model, stems)))
    }

    // --- waveform cache bookkeeping ------------------------------------------------

    pub fn register_waveform(&self, track_id: &str, path: &str, columns: usize, bytes: u64) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "INSERT INTO waveforms(track_id, path, columns, created_at, accessed_at, bytes)
             VALUES(?1, ?2, ?3, ?4, ?4, ?5)
             ON CONFLICT(track_id) DO UPDATE SET path=excluded.path, columns=excluded.columns,
                created_at=excluded.created_at, accessed_at=excluded.accessed_at, bytes=excluded.bytes",
            params![track_id, path, columns as i64, now_ms(), bytes as i64],
        )?;
        Ok(())
    }

    pub fn touch_waveform(&self, track_id: &str) -> Result<(), rusqlite::Error> {
        self.conn.execute(
            "UPDATE waveforms SET accessed_at = ?2 WHERE track_id = ?1",
            params![track_id, now_ms()],
        )?;
        Ok(())
    }

    /// Delete the least-recently-used waveform rows until the tracked cache
    /// fits `quota_bytes`; returns the paths callers must unlink from disk.
    pub fn enforce_waveform_quota(&self, quota_bytes: u64) -> Result<Vec<String>, rusqlite::Error> {
        let mut removed = Vec::new();
        loop {
            let total: i64 = self
                .conn
                .query_row("SELECT COALESCE(SUM(bytes), 0) FROM waveforms", [], |row| row.get(0))?;
                if (total as u64) <= quota_bytes {
                return Ok(removed);
            }
            let oldest: Option<(String, String, i64)> = self
                .conn
                .query_row(
                    "SELECT track_id, path, bytes FROM waveforms ORDER BY accessed_at ASC LIMIT 1",
                    [],
                    |row| Ok((row.get(0)?, row.get(1)?, row.get(2)?)),
                )
                .optional()?;
            let Some((track_id, path, bytes)) = oldest else {
                return Ok(removed);
            };
            self.conn.execute("DELETE FROM waveforms WHERE track_id = ?1", params![track_id])?;
            let _ = bytes;
            removed.push(path);
        }
    }
}

fn license_kind_str(kind: LicenseKind) -> &'static str {
    match kind {
        LicenseKind::Cc => "cc",
        LicenseKind::PublicDomain => "public-domain",
        LicenseKind::Preview => "preview",
        LicenseKind::UserOwned => "user-owned",
        LicenseKind::Unknown => "unknown",
    }
}

fn parse_license_kind(kind: &str) -> LicenseKind {
    match kind {
        "cc" => LicenseKind::Cc,
        "public-domain" => LicenseKind::PublicDomain,
        "preview" => LicenseKind::Preview,
        "user-owned" => LicenseKind::UserOwned,
        _ => LicenseKind::Unknown,
    }
}

fn build_track(
    (id, source, source_track_id, title, artist, album, duration_sec, artwork_url, isrc, license_kind,
     license_name, license_url, allows_remix, is_preview, source_url, attribution, bpm_hint, gain_hint_db): (
        String, String, String, String, String, Option<String>, Option<f64>, Option<String>, Option<String>,
        String, String, Option<String>, bool, bool, Option<String>, Option<String>, Option<f64>, Option<f64>,
    ),
) -> TrackMetadata {
    TrackMetadata {
        id,
        source,
        source_track_id,
        title,
        artist,
        album,
        duration_sec,
        artwork_url,
        isrc,
        license: openmix_core::types::LicenseInfo {
            kind: parse_license_kind(&license_kind),
            name: license_name,
            url: license_url,
            allows_download: !is_preview,
            allows_remix,
            allows_commercial: None,
        },
        is_preview,
        source_url,
        attribution,
        explicit: None,
        bpm_hint,
        gain_hint_db,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use openmix_core::types::{LicenseInfo, LicenseKind};

    fn track(id: &str) -> TrackMetadata {
        TrackMetadata {
            id: id.to_string(),
            source: "jamendo".into(),
            source_track_id: id[8..].to_string(),
            title: "Deep House Cut".into(),
            artist: "Aero".into(),
            album: Some("Bloom".into()),
            duration_sec: Some(194.0),
            artwork_url: None,
            isrc: Some("QZKEH2201234".into()),
            license: LicenseInfo {
                kind: LicenseKind::Cc,
                name: "CC BY-NC 4.0".into(),
                url: Some("https://creativecommons.org/licenses/by-nc/4.0/".into()),
                allows_download: true,
                allows_remix: false,
                allows_commercial: Some(false),
            },
            is_preview: false,
            source_url: Some("https://www.jamendo.com/track/1".into()),
            attribution: Some("credit".into()),
            explicit: None,
            bpm_hint: None,
            gain_hint_db: None,
        }
    }

    #[test]
    fn open_creates_missing_parent_directories() {
        let root = std::env::temp_dir().join(format!("openmix-lib-first-run-{}", std::process::id()));
        let fresh = root.join("nested").join("library.sqlite");
        std::fs::remove_dir_all(&root).ok();
        let lib = Library::open(&fresh).expect("first-run open should create the directory");
        assert_eq!(lib.version().unwrap(), 1);
        assert!(fresh.exists());
        std::fs::remove_dir_all(&root).ok();
    }

    #[test]
    fn migrates_once_and_reports_version() {
        let library = Library::in_memory().unwrap();
        assert_eq!(library.version().unwrap(), SCHEMA_VERSION);
        // re-running migrations on the same file must be a no-op
        let file = std::env::temp_dir().join(format!("openmix-lib-{}.sqlite", std::process::id()));
        let _ = std::fs::remove_file(&file);
        {
            let first = Library::open(&file).unwrap();
            first.upsert_track(&track("jamendo:1")).unwrap();
        }
        let second = Library::open(&file).unwrap();
        assert_eq!(second.version().unwrap(), SCHEMA_VERSION);
        assert!(second.track("jamendo:1").unwrap().is_some());
        drop(second); // release the sqlite handle before deleting the temp db
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn track_round_trip_preserves_licence_semantics() {
        let library = Library::in_memory().unwrap();
        let original = track("jamendo:42");
        library.upsert_track(&original).unwrap();
        let loaded = library.track("jamendo:42").unwrap().unwrap();
        assert_eq!(loaded.id, original.id);
        assert_eq!(loaded.title, original.title);
        assert_eq!(loaded.license.kind, LicenseKind::Cc);
        assert_eq!(loaded.license.name, "CC BY-NC 4.0");
        assert_eq!(loaded.isrc.as_deref(), Some("QZKEH2201234"));
        // update in place, not duplicate
        let mut changed = original.clone();
        changed.title = "Renamed".into();
        library.upsert_track(&changed).unwrap();
        assert_eq!(library.list_tracks(10).unwrap().len(), 1);
        assert_eq!(library.track("jamendo:42").unwrap().unwrap().title, "Renamed");
    }

    #[test]
    fn analysis_and_cues_round_trip() {
        let library = Library::in_memory().unwrap();
        library.upsert_track(&track("jamendo:7")).unwrap();
        library
            .save_analysis("jamendo:7", &BeatGrid { anchor_sec: 1.25, bpm: 123.5, beats_per_bar: 4, confidence: Some(0.8) },
                "3A", "E minor", Some(0.62), "openmix-analysis-1", Some("[]"))
            .unwrap();
        let row = library.analysis("jamendo:7").unwrap().unwrap();
        assert!((row.bpm - 123.5).abs() < 1e-9);
        assert_eq!(row.key_camelot, "3A");
        assert_eq!(row.beats_per_bar, 4);
        assert!((row.beat_anchor_sec - 1.25).abs() < 1e-9);
        assert!(library.analysis("missing").unwrap().is_none());

        library.replace_hot_cues("jamendo:7", &[Some(0.0), None, Some(8.125)]).unwrap();
        let cues = library.hot_cues("jamendo:7", 8).unwrap();
        assert_eq!(cues, vec![Some(0.0), None, Some(8.125), None, None, None, None, None]);
        library.replace_hot_cues("jamendo:7", &[None, Some(2.0)]).unwrap();
        assert_eq!(library.hot_cues("jamendo:7", 8).unwrap()[1], Some(2.0));
        assert_eq!(library.hot_cues("jamendo:7", 8).unwrap()[0], None);
    }

    #[test]
    fn crates_membership_and_order() {
        let library = Library::in_memory().unwrap();
        library.upsert_track(&track("jamendo:1")).unwrap();
        library.upsert_track(&track("jamendo:2")).unwrap();
        let warm = library.create_crate("warm up").unwrap();
        let peak = library.create_crate("peak").unwrap();
        assert_eq!(library.crates().unwrap().len(), 2);
        library.add_to_crate(warm, "jamendo:1").unwrap();
        library.add_to_crate(warm, "jamendo:2").unwrap();
        library.add_to_crate(peak, "jamendo:2").unwrap();
        assert_eq!(library.crate_tracks(warm).unwrap(), vec!["jamendo:1", "jamendo:2"]);
        assert!(library.remove_from_crate(warm, "jamendo:1").unwrap());
        assert_eq!(library.crate_tracks(warm).unwrap(), vec!["jamendo:2"]);
        assert!(library.rename_crate(peak, "peak time").unwrap());
        assert_eq!(library.crates().unwrap()[1].name, "peak time");
        // unique name
        assert!(library.create_crate("warm up").is_err());
        assert!(library.delete_crate(warm).unwrap());
        assert!(library.crate_tracks(warm).unwrap().is_empty());
    }

    #[test]
    fn play_history_links_the_mixed_in_track() {
        let library = Library::in_memory().unwrap();
        let id = library.start_play("jamendo:1", "deck-1").unwrap();
        library.end_play(id, Some("jamendo:2")).unwrap();
        let history = library.history(10).unwrap();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].track_id, "jamendo:1");
        assert_eq!(history[0].deck, "deck-1");
        assert_eq!(history[0].mixed_in_track_id.as_deref(), Some("jamendo:2"));
        assert!(history[0].ended_at.is_some());
    }

    #[test]
    fn waveform_quota_evicts_least_recently_used() {
        let library = Library::in_memory().unwrap();
        library.upsert_track(&track("jamendo:1")).unwrap();
        library.upsert_track(&track("jamendo:2")).unwrap();
        library.register_waveform("jamendo:1", "/cache/a.json", 800, 600).unwrap();
        // 20 ms clears Windows' ~15 ms clock tick so accessed_at ordering is strict
        std::thread::sleep(std::time::Duration::from_millis(20));
        library.register_waveform("jamendo:2", "/cache/b.json", 800, 600).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(20));
        library.touch_waveform("jamendo:1").unwrap(); // keep a, drop b
        let removed = library.enforce_waveform_quota(1000).unwrap();
        assert_eq!(removed, vec!["/cache/b.json".to_string()]);
        assert_eq!(library.enforce_waveform_quota(5000).unwrap(), Vec::<String>::new());
    }
}
