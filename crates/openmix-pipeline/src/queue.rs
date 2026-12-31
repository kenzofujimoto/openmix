//! Resumable job queue over SQLite (`jobs` table, see openmix-library schema).
//!
//! Deviation from the brief (documented in docs/ROADMAP.md): the plan named
//! BullMQ, which needs Redis — a heavy install for a desktop app. This is the
//! `QueuePort` the design calls for: same job semantics, default SQLite driver;
//! a Redis/BullMQ driver can be added later behind the same trait.

use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use std::sync::Mutex;

use openmix_library::now_ms;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum JobState {
    Queued,
    Running,
    Done,
    Failed,
    /// Intentionally not executed (e.g. worker has no stems backend).
    Skipped,
}

impl JobState {
    pub fn as_str(self) -> &'static str {
        match self {
            JobState::Queued => "queued",
            JobState::Running => "running",
            JobState::Done => "done",
            JobState::Failed => "failed",
            JobState::Skipped => "skipped",
        }
    }

    fn parse(value: &str) -> JobState {
        match value {
            "queued" => JobState::Queued,
            "running" => JobState::Running,
            "done" => JobState::Done,
            "skipped" => JobState::Skipped,
            _ => JobState::Failed,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Job {
    pub id: i64,
    pub track_id: String,
    pub kind: String,
    pub state: JobState,
    pub priority: i64,
    pub attempts: i64,
    pub last_error: Option<String>,
    pub payload: Option<String>,
    pub progress: f64,
    pub updated_at: i64,
}

pub trait QueuePort: Send + Sync {
    fn enqueue(&self, track_id: &str, kind: &str, priority: i64, payload: Option<&str>) -> Result<i64, rusqlite::Error>;
    fn claim_next(&self, stale_after_ms: i64) -> Result<Option<Job>, rusqlite::Error>;
    fn set_progress(&self, id: i64, progress: f64) -> Result<(), rusqlite::Error>;
    fn complete(&self, id: i64, payload: Option<&str>) -> Result<(), rusqlite::Error>;
    fn fail(&self, id: i64, error: &str) -> Result<(), rusqlite::Error>;
    fn skip(&self, id: i64, reason: &str) -> Result<(), rusqlite::Error>;
    fn get(&self, id: i64) -> Result<Option<Job>, rusqlite::Error>;
    fn list(&self, state: Option<JobState>, limit: usize) -> Result<Vec<Job>, rusqlite::Error>;
}

pub struct SqliteQueue {
    conn: Mutex<Connection>,
}

impl SqliteQueue {
    /// Takes the same connection the library uses (the `jobs` table ships in
    /// the library's schema version 1). The mutex keeps `QueuePort: Sync`
    /// honest: rusqlite's `Connection` is `Send` but not `Sync`.
    pub fn new(conn: Connection) -> Self {
        Self { conn: Mutex::new(conn) }
    }

    /// Retry / test helper: force a state and backdate `updated_at` by `age_ms`
    /// so the stale-claim recovery can be exercised deterministically.
    pub fn force_state(&self, id: i64, state: &str, age_ms: i64) -> Result<(), rusqlite::Error> {
        self.conn.lock().expect("queue connection poisoned").execute(
            "UPDATE jobs SET state = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, state, now_ms() - age_ms],
        )?;
        Ok(())
    }
}

fn row_to_job(row: &rusqlite::Row<'_>) -> rusqlite::Result<Job> {
    let state: String = row.get(3)?;
    Ok(Job {
        id: row.get(0)?,
        track_id: row.get(1)?,
        kind: row.get(2)?,
        state: JobState::parse(&state),
        priority: row.get(4)?,
        attempts: row.get(5)?,
        last_error: row.get(6)?,
        payload: row.get(7)?,
        progress: row.get(8)?,
        updated_at: row.get(9)?,
    })
}

const JOB_COLUMNS: &str = "id, track_id, kind, state, priority, attempts, last_error, payload, progress, updated_at";

impl QueuePort for SqliteQueue {
    fn enqueue(&self, track_id: &str, kind: &str, priority: i64, payload: Option<&str>) -> Result<i64, rusqlite::Error> {
        let conn = self.conn.lock().expect("queue connection poisoned");
        // One live job per (track, kind): re-enqueueing a queued/running job is
        // idempotent, which matters because deck-load triggers are fuzzy.
        conn.execute(
            "INSERT INTO jobs(track_id, kind, state, priority, payload, updated_at)
             SELECT ?1, ?2, 'queued', ?3, ?4, ?5
             WHERE NOT EXISTS (
               SELECT 1 FROM jobs WHERE track_id = ?1 AND kind = ?2 AND state IN ('queued', 'running'))",
            params![track_id, kind, priority, payload, now_ms()],
        )?;
        if let Some(existing) = conn.query_row(
            "SELECT id FROM jobs WHERE track_id = ?1 AND kind = ?2 ORDER BY id DESC LIMIT 1",
            params![track_id, kind],
            |row| row.get::<_, i64>(0),
        ).optional()? {
            Ok(existing)
        } else {
            Ok(conn.last_insert_rowid())
        }
    }

    fn claim_next(&self, stale_after_ms: i64) -> Result<Option<Job>, rusqlite::Error> {
        let conn = self.conn.lock().expect("queue connection poisoned");
        // Crash recovery first: anything still 'running' but stale goes back to
        // the queue, so a killed app resumes where it stopped.
        let cutoff = now_ms() - stale_after_ms.max(1);
        conn.execute(
            "UPDATE jobs SET state = 'queued', updated_at = ?1
             WHERE state = 'running' AND updated_at < ?2",
            params![now_ms(), cutoff],
        )?;
        let candidate = conn
            .query_row(
                &format!("SELECT {JOB_COLUMNS} FROM jobs WHERE state = 'queued' ORDER BY priority ASC, id ASC LIMIT 1"),
                [],
                row_to_job,
            )
            .optional()?;
        let Some(mut job) = candidate else { return Ok(None) };
        let won = conn.execute(
            "UPDATE jobs SET state = 'running', attempts = attempts + 1, updated_at = ?2
             WHERE id = ?1 AND state = 'queued'",
            params![job.id, now_ms()],
        )?;
        if won == 0 {
            return Ok(None); // lost a claim race (two processes) — caller retries
        }
        job.state = JobState::Running;
        job.attempts += 1;
        job.updated_at = now_ms();
        Ok(Some(job))
    }

    fn set_progress(&self, id: i64, progress: f64) -> Result<(), rusqlite::Error> {
        self.conn.lock().expect("queue connection poisoned").execute(
            "UPDATE jobs SET progress = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, progress, now_ms()],
        )?;
        Ok(())
    }

    fn complete(&self, id: i64, payload: Option<&str>) -> Result<(), rusqlite::Error> {
        self.conn.lock().expect("queue connection poisoned").execute(
            "UPDATE jobs SET state = 'done', progress = 1.0, last_error = NULL,
                payload = COALESCE(?2, payload), updated_at = ?3 WHERE id = ?1",
            params![id, payload, now_ms()],
        )?;
        Ok(())
    }

    fn fail(&self, id: i64, error: &str) -> Result<(), rusqlite::Error> {
        self.conn.lock().expect("queue connection poisoned").execute(
            "UPDATE jobs SET state = 'failed', last_error = ?2, updated_at = ?3 WHERE id = ?1",
            params![id, error, now_ms()],
        )?;
        Ok(())
    }

    fn skip(&self, id: i64, reason: &str) -> Result<(), rusqlite::Error> {
        self.conn.lock().expect("queue connection poisoned").execute(
            "UPDATE jobs SET state = 'skipped', last_error = ?2, progress = 1.0, updated_at = ?3 WHERE id = ?1",
            params![id, reason, now_ms()],
        )?;
        Ok(())
    }

    fn get(&self, id: i64) -> Result<Option<Job>, rusqlite::Error> {
        self.conn
            .lock()
            .expect("queue connection poisoned")
            .query_row(&format!("SELECT {JOB_COLUMNS} FROM jobs WHERE id = ?1"), params![id], row_to_job)
            .optional()
    }

    fn list(&self, state: Option<JobState>, limit: usize) -> Result<Vec<Job>, rusqlite::Error> {
        let conn = self.conn.lock().expect("queue connection poisoned");
        let mut stmt = conn.prepare(&format!(
            "SELECT {JOB_COLUMNS} FROM jobs WHERE (?1 IS NULL OR state = ?2) ORDER BY priority, id LIMIT ?3"
        ))?;
        let rows = stmt.query_map(
            params![state.map(JobState::as_str), state.map(JobState::as_str), limit as i64],
            row_to_job,
        )?;
        rows.collect()
    }
}
