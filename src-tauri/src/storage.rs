use chrono::{DateTime, NaiveDateTime, SecondsFormat, Utc};
use rusqlite::{params, Connection};
use serde::{Deserialize, Serialize};
use std::path::Path;
use std::sync::Mutex;
use std::time::Duration;

use crate::error::{AppError, AppResult};

/// Parse a datetime string that may be RFC 3339 (with timezone) or naive (without timezone).
/// Naive datetimes are treated as UTC.
fn parse_datetime(s: &str) -> Result<DateTime<Utc>, String> {
    // Try RFC 3339 first (e.g. "2026-05-24T07:46:33.067665000Z" or "+00:00")
    if let Ok(dt) = DateTime::parse_from_rfc3339(s) {
        return Ok(dt.with_timezone(&Utc));
    }
    // Fall back to naive datetime (e.g. "2026-05-24T07:46:33.067665") — assume UTC
    NaiveDateTime::parse_from_str(s, "%Y-%m-%dT%H:%M:%S%.f")
        .map(|ndt| ndt.and_utc())
        .map_err(|e| format!("Failed to parse datetime '{}': {}", s, e))
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Clip {
    pub id: i64,
    pub video_path: String,
    pub clip_path: String,
    pub start_time: f64,
    pub end_time: f64,
    pub created_at: DateTime<Utc>,
}

/// Persisted v2 editor project row stored in SQLite (`editor_projects`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StoredEditorProjectRow {
    pub id: String,
    pub name: String,
    pub source_video_path: Option<String>,
    pub project_json: String,
    pub created_at: String,
    pub updated_at: String,
}

/// Persisted recent video session row stored in SQLite (`video_sessions`).
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct StoredVideoSession {
    pub video_path: String,
    pub last_position: f64,
    pub duration: f64,
    pub last_opened_at: String,
}

fn sanitize_non_negative_secs(val: f64) -> f64 {
    if val.is_finite() && val > 0.0 {
        val
    } else {
        0.0
    }
}

pub struct ClipStore {
    conn: Mutex<Connection>,
}

impl ClipStore {
    pub fn new() -> AppResult<Self> {
        Self::with_path(&crate::util::app_config_dir()?.join("clips.db"))
    }

    /// Create a ClipStore with a custom database path (useful for testing)
    pub fn with_path(db_path: &Path) -> AppResult<Self> {
        if let Some(parent) = db_path.parent() {
            if !parent.as_os_str().is_empty() {
                std::fs::create_dir_all(parent)?;
            }
        }

        let conn = Connection::open(db_path)?;
        conn.busy_timeout(Duration::from_millis(5000))?;
        conn.execute_batch("PRAGMA journal_mode = WAL;")?;

        let store = Self {
            conn: Mutex::new(conn),
        };
        store.init_schema_internal()?;

        Ok(store)
    }

    #[cfg(test)]
    pub fn init_schema(&self) -> AppResult<()> {
        self.init_schema_internal()
    }

    fn init_schema_internal(&self) -> AppResult<()> {
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "CREATE TABLE IF NOT EXISTS clips (
                id INTEGER PRIMARY KEY AUTOINCREMENT,
                video_path TEXT NOT NULL,
                clip_path TEXT NOT NULL,
                start_time REAL NOT NULL,
                end_time REAL NOT NULL,
                created_at TEXT NOT NULL
            )",
            [],
        )?;

        let user_version: i64 = conn.query_row("PRAGMA user_version", [], |row| row.get(0))?;
        if user_version < 1 {
            conn.execute(
                "CREATE INDEX IF NOT EXISTS idx_clips_video_path_created
                 ON clips(video_path, created_at DESC, id DESC)",
                [],
            )?;
            conn.pragma_update(None, "user_version", 1i64)?;
        }

        if user_version < 2 {
            // Older versions could reuse a missing file's path while its history
            // row still existed. Keep the newest record for that file and prevent
            // future aliases, without removing any files from disk.
            let tx = conn.transaction()?;
            tx.execute(
                "DELETE FROM clips WHERE id NOT IN
                 (SELECT MAX(id) FROM clips GROUP BY clip_path)",
                [],
            )?;
            tx.execute(
                "CREATE UNIQUE INDEX IF NOT EXISTS idx_clips_path ON clips(clip_path)",
                [],
            )?;
            tx.pragma_update(None, "user_version", 2i64)?;
            tx.commit()?;
        }

        if user_version < 3 {
            let tx = conn.transaction()?;
            tx.execute(
                "CREATE TABLE IF NOT EXISTS editor_drafts (
                    source_video_path TEXT PRIMARY KEY,
                    draft_json TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
                [],
            )?;
            tx.pragma_update(None, "user_version", 3i64)?;
            tx.commit()?;
        }

        if user_version < 4 {
            let tx = conn.transaction()?;
            tx.execute(
                "CREATE TABLE IF NOT EXISTS editor_projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    source_video_path TEXT,
                    project_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                )",
                [],
            )?;
            tx.execute(
                "CREATE INDEX IF NOT EXISTS idx_editor_projects_source_updated
                 ON editor_projects(source_video_path, updated_at DESC)",
                [],
            )?;
            tx.pragma_update(None, "user_version", 4i64)?;
            tx.commit()?;
        }

        if user_version < 5 {
            let tx = conn.transaction()?;
            tx.execute(
                "CREATE TABLE IF NOT EXISTS video_sessions (
                    video_path TEXT PRIMARY KEY,
                    last_position REAL NOT NULL DEFAULT 0.0,
                    duration REAL NOT NULL DEFAULT 0.0,
                    last_opened_at TEXT NOT NULL
                )",
                [],
            )?;
            tx.execute(
                "CREATE INDEX IF NOT EXISTS idx_video_sessions_opened
                 ON video_sessions(last_opened_at DESC)",
                [],
            )?;
            let mut latest_by_video: std::collections::BTreeMap<String, DateTime<Utc>> =
                std::collections::BTreeMap::new();
            {
                let mut stmt = tx.prepare("SELECT video_path, created_at FROM clips")?;
                let rows = stmt.query_map([], |row| {
                    Ok((row.get::<_, String>(0)?, row.get::<_, String>(1)?))
                })?;
                for row_res in rows {
                    match row_res {
                        Ok((video_path, created_str)) => match parse_datetime(&created_str) {
                            Ok(dt) => {
                                latest_by_video
                                    .entry(video_path)
                                    .and_modify(|existing| {
                                        if dt > *existing {
                                            *existing = dt;
                                        }
                                    })
                                    .or_insert(dt);
                            }
                            Err(e) => {
                                eprintln!(
                                    "[storage] Skipping corrupt created_at during v5 migration for '{}': {}",
                                    video_path, e
                                );
                            }
                        },
                        Err(e) => {
                            eprintln!(
                                "[storage] Skipping corrupt clip row during v5 migration: {}",
                                e
                            );
                        }
                    }
                }
            }
            {
                let mut insert = tx.prepare(
                    "INSERT OR IGNORE INTO video_sessions (video_path, last_position, duration, last_opened_at)
                     VALUES (?1, 0.0, 0.0, ?2)",
                )?;
                for (video_path, dt) in latest_by_video {
                    let ts = dt.to_rfc3339_opts(SecondsFormat::Nanos, true);
                    insert.execute(params![video_path, ts])?;
                }
            }
            tx.pragma_update(None, "user_version", 5i64)?;
            tx.commit()?;
        }

        Ok(())
    }

    /// A history row reserves its output path even if the file is temporarily
    /// missing. Query directly so corrupt timestamps cannot hide reservations.
    pub fn contains_clip_path(&self, clip_path: &str) -> AppResult<bool> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        Ok(conn.query_row(
            "SELECT EXISTS(SELECT 1 FROM clips WHERE clip_path = ?1)",
            params![clip_path],
            |row| row.get(0),
        )?)
    }

    pub fn add_clip(
        &self,
        video_path: &str,
        clip_path: &str,
        start_time: f64,
        end_time: f64,
    ) -> AppResult<Clip> {
        let created_at = Utc::now();
        let created_str = created_at.to_rfc3339_opts(SecondsFormat::Nanos, true);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        conn.execute(
            "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
             VALUES (?1, ?2, ?3, ?4, ?5)",
            params![video_path, clip_path, start_time, end_time, created_str],
        )?;

        let id = conn.last_insert_rowid();

        Ok(Clip {
            id,
            video_path: video_path.to_string(),
            clip_path: clip_path.to_string(),
            start_time,
            end_time,
            created_at,
        })
    }

    pub fn get_clip_by_id(&self, id: i64) -> AppResult<Option<Clip>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, video_path, clip_path, start_time, end_time, created_at
             FROM clips
             WHERE id = ?1",
        )?;

        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            let created_str: String = row.get(5)?;
            let created_at = parse_datetime(&created_str).unwrap_or_else(|e| {
                eprintln!(
                    "[storage] Clip id={} has unparseable created_at ({}); using UNIX_EPOCH fallback",
                    id, e
                );
                DateTime::<Utc>::UNIX_EPOCH
            });
            Ok(Some(Clip {
                id: row.get(0)?,
                video_path: row.get(1)?,
                clip_path: row.get(2)?,
                start_time: row.get(3)?,
                end_time: row.get(4)?,
                created_at,
            }))
        } else {
            Ok(None)
        }
    }

    pub fn get_clips_for_video(&self, video_path: &str) -> AppResult<Vec<Clip>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, video_path, clip_path, start_time, end_time, created_at
             FROM clips
             WHERE video_path = ?1
             ORDER BY created_at DESC, id DESC",
        )?;

        let rows = stmt.query_map(params![video_path], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;

        let mut result = Vec::new();
        for row_res in rows {
            match row_res {
                Ok((id, vp, clip_path, start_time, end_time, created_str)) => {
                    match parse_datetime(&created_str) {
                        Ok(created_at) => {
                            result.push(Clip {
                                id,
                                video_path: vp,
                                clip_path,
                                start_time,
                                end_time,
                                created_at,
                            });
                        }
                        Err(e) => {
                            eprintln!(
                                "[storage] Skipping clip id={} with corrupt created_at: {}",
                                id, e
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[storage] Skipping corrupt clip row: {}", e);
                }
            }
        }

        Ok(result)
    }

    /// Return all saved clips across all videos, newest first.
    pub fn get_all_clips(&self) -> AppResult<Vec<Clip>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, video_path, clip_path, start_time, end_time, created_at
             FROM clips
             ORDER BY created_at DESC, id DESC",
        )?;

        let rows = stmt.query_map([], |row| {
            Ok((
                row.get::<_, i64>(0)?,
                row.get::<_, String>(1)?,
                row.get::<_, String>(2)?,
                row.get::<_, f64>(3)?,
                row.get::<_, f64>(4)?,
                row.get::<_, String>(5)?,
            ))
        })?;

        let mut result = Vec::new();
        for row_res in rows {
            match row_res {
                Ok((id, vp, clip_path, start_time, end_time, created_str)) => {
                    match parse_datetime(&created_str) {
                        Ok(created_at) => {
                            result.push(Clip {
                                id,
                                video_path: vp,
                                clip_path,
                                start_time,
                                end_time,
                                created_at,
                            });
                        }
                        Err(e) => {
                            eprintln!(
                                "[storage] Skipping clip id={} with corrupt created_at: {}",
                                id, e
                            );
                        }
                    }
                }
                Err(e) => {
                    eprintln!("[storage] Skipping corrupt clip row: {}", e);
                }
            }
        }

        Ok(result)
    }

    /// Upsert an editor draft JSON payload keyed by `source_video_path`.
    pub fn save_editor_draft(
        &self,
        source_video_path: &str,
        draft_json: &str,
    ) -> AppResult<String> {
        let updated_at = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "INSERT INTO editor_drafts (source_video_path, draft_json, updated_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(source_video_path)
             DO UPDATE SET draft_json = excluded.draft_json, updated_at = excluded.updated_at",
            params![source_video_path, draft_json, updated_at],
        )?;
        Ok(updated_at)
    }

    /// Fetch the persisted editor draft JSON and `updated_at` timestamp for `source_video_path`.
    pub fn get_editor_draft(&self, source_video_path: &str) -> AppResult<Option<(String, String)>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT draft_json, updated_at
             FROM editor_drafts
             WHERE source_video_path = ?1",
        )?;
        let mut rows = stmt.query(params![source_video_path])?;
        if let Some(row) = rows.next()? {
            Ok(Some((row.get(0)?, row.get(1)?)))
        } else {
            Ok(None)
        }
    }

    /// Remove a persisted editor draft by `source_video_path`.
    pub fn delete_editor_draft(&self, source_video_path: &str) -> AppResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "DELETE FROM editor_drafts WHERE source_video_path = ?1",
            params![source_video_path],
        )?;
        Ok(())
    }

    /// List v2 editor projects, optionally filtered by `source_video_path`, newest first (`GE7`).
    pub fn list_editor_projects(
        &self,
        source_video_path: Option<&str>,
    ) -> AppResult<Vec<StoredEditorProjectRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;

        let map_row = |row: &rusqlite::Row<'_>| -> rusqlite::Result<StoredEditorProjectRow> {
            Ok(StoredEditorProjectRow {
                id: row.get(0)?,
                name: row.get(1)?,
                source_video_path: row.get(2)?,
                project_json: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            })
        };

        let mut result = Vec::new();
        if let Some(src) = source_video_path {
            let mut stmt = conn.prepare(
                "SELECT id, name, source_video_path, project_json, created_at, updated_at
                 FROM editor_projects
                 WHERE source_video_path = ?1
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map(params![src], map_row)?;
            for row in rows {
                result.push(row?);
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, name, source_video_path, project_json, created_at, updated_at
                 FROM editor_projects
                 ORDER BY updated_at DESC, id DESC",
            )?;
            let rows = stmt.query_map([], map_row)?;
            for row in rows {
                result.push(row?);
            }
        }
        Ok(result)
    }

    /// Fetch a single v2 editor project row by its `id`.
    pub fn get_editor_project(&self, id: &str) -> AppResult<Option<StoredEditorProjectRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, name, source_video_path, project_json, created_at, updated_at
             FROM editor_projects
             WHERE id = ?1",
        )?;
        let mut rows = stmt.query(params![id])?;
        if let Some(row) = rows.next()? {
            Ok(Some(StoredEditorProjectRow {
                id: row.get(0)?,
                name: row.get(1)?,
                source_video_path: row.get(2)?,
                project_json: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// Fetch the most recently updated v2 editor project across all projects
    /// regardless of `source_video_path`.
    pub fn get_latest_editor_project(&self) -> AppResult<Option<StoredEditorProjectRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT id, name, source_video_path, project_json, created_at, updated_at
             FROM editor_projects
             ORDER BY updated_at DESC, id DESC
             LIMIT 1",
        )?;
        let mut rows = stmt.query([])?;
        if let Some(row) = rows.next()? {
            Ok(Some(StoredEditorProjectRow {
                id: row.get(0)?,
                name: row.get(1)?,
                source_video_path: row.get(2)?,
                project_json: row.get(3)?,
                created_at: row.get(4)?,
                updated_at: row.get(5)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// Fetch the most recently updated v2 editor project for `source_video_path` (or global when `None`).
    pub fn get_latest_editor_project_for_source(
        &self,
        source_video_path: Option<&str>,
    ) -> AppResult<Option<StoredEditorProjectRow>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        if let Some(src) = source_video_path {
            let mut stmt = conn.prepare(
                "SELECT id, name, source_video_path, project_json, created_at, updated_at
                 FROM editor_projects
                 WHERE source_video_path = ?1
                 ORDER BY updated_at DESC, id DESC
                 LIMIT 1",
            )?;
            let mut rows = stmt.query(params![src])?;
            if let Some(row) = rows.next()? {
                return Ok(Some(StoredEditorProjectRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    source_video_path: row.get(2)?,
                    project_json: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                }));
            }
        } else {
            let mut stmt = conn.prepare(
                "SELECT id, name, source_video_path, project_json, created_at, updated_at
                 FROM editor_projects
                 WHERE source_video_path IS NULL
                 ORDER BY updated_at DESC, id DESC
                 LIMIT 1",
            )?;
            let mut rows = stmt.query([])?;
            if let Some(row) = rows.next()? {
                return Ok(Some(StoredEditorProjectRow {
                    id: row.get(0)?,
                    name: row.get(1)?,
                    source_video_path: row.get(2)?,
                    project_json: row.get(3)?,
                    created_at: row.get(4)?,
                    updated_at: row.get(5)?,
                }));
            }
        }
        Ok(None)
    }

    /// Upsert a v2 editor project row, preserving `created_at` on updates, and return `(created_at, updated_at)`.
    pub fn save_editor_project(
        &self,
        id: &str,
        name: &str,
        source_video_path: Option<&str>,
        project_json: &str,
    ) -> AppResult<(String, String)> {
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "INSERT INTO editor_projects (id, name, source_video_path, project_json, created_at, updated_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?5)
             ON CONFLICT(id)
             DO UPDATE SET
                name = excluded.name,
                source_video_path = excluded.source_video_path,
                project_json = excluded.project_json,
                updated_at = excluded.updated_at",
            params![id, name, source_video_path, project_json, now],
        )?;
        let created_at: String = conn.query_row(
            "SELECT created_at FROM editor_projects WHERE id = ?1",
            params![id],
            |row| row.get(0),
        )?;
        Ok((created_at, now))
    }

    /// Delete a v2 editor project row by `id`.
    pub fn delete_editor_project(&self, id: &str) -> AppResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute("DELETE FROM editor_projects WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Upsert a recent video session when a video is opened, preserving any
    /// previously saved `last_position` (clamped to `[0, duration]` when
    /// `duration > 0`) while updating `duration` and `last_opened_at`.
    pub fn upsert_video_session(
        &self,
        video_path: &str,
        duration: f64,
    ) -> AppResult<StoredVideoSession> {
        let clean_dur = sanitize_non_negative_secs(duration);
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let tx = conn.transaction()?;

        let existing: Option<(f64, f64)> = {
            let mut stmt = tx.prepare(
                "SELECT last_position, duration FROM video_sessions WHERE video_path = ?1",
            )?;
            let mut rows = stmt.query(params![video_path])?;
            if let Some(row) = rows.next()? {
                Some((row.get(0)?, row.get(1)?))
            } else {
                None
            }
        };

        let (prev_pos, prev_dur) = existing.unwrap_or((0.0, 0.0));
        let effective_dur = if clean_dur > 0.0 {
            clean_dur
        } else {
            sanitize_non_negative_secs(prev_dur)
        };
        let mut clamped_pos = sanitize_non_negative_secs(prev_pos);
        if effective_dur > 0.0 {
            clamped_pos = clamped_pos.min(effective_dur);
        }

        tx.execute(
            "INSERT INTO video_sessions (video_path, last_position, duration, last_opened_at)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT(video_path)
             DO UPDATE SET
                last_position = excluded.last_position,
                duration = excluded.duration,
                last_opened_at = excluded.last_opened_at",
            params![video_path, clamped_pos, effective_dur, now],
        )?;
        tx.commit()?;

        Ok(StoredVideoSession {
            video_path: video_path.to_string(),
            last_position: clamped_pos,
            duration: effective_dur,
            last_opened_at: now,
        })
    }

    /// Update the saved playback position (and optional duration) for a video session.
    pub fn update_video_position(
        &self,
        video_path: &str,
        position: f64,
        duration: f64,
    ) -> AppResult<()> {
        let clean_dur = sanitize_non_negative_secs(duration);
        let mut clean_pos = sanitize_non_negative_secs(position);
        if clean_dur > 0.0 {
            clean_pos = clean_pos.min(clean_dur);
        }
        let now = Utc::now().to_rfc3339_opts(SecondsFormat::Nanos, true);
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let updated = conn.execute(
            "UPDATE video_sessions
             SET last_position = CASE
                     WHEN ?3 > 0.0 THEN MIN(?2, ?3)
                     WHEN duration > 0.0 THEN MIN(?2, duration)
                     ELSE ?2
                 END,
                 duration = CASE WHEN ?3 > 0.0 THEN ?3 ELSE duration END
             WHERE video_path = ?1",
            params![video_path, clean_pos, clean_dur],
        )?;
        if updated == 0 {
            conn.execute(
                "INSERT INTO video_sessions (video_path, last_position, duration, last_opened_at)
                 VALUES (?1, ?2, ?3, ?4)",
                params![video_path, clean_pos, clean_dur, now],
            )?;
        }
        Ok(())
    }

    /// Fetch a single recent video session by `video_path`.
    pub fn get_video_session(&self, video_path: &str) -> AppResult<Option<StoredVideoSession>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let mut stmt = conn.prepare(
            "SELECT video_path, last_position, duration, last_opened_at
             FROM video_sessions
             WHERE video_path = ?1",
        )?;
        let mut rows = stmt.query(params![video_path])?;
        if let Some(row) = rows.next()? {
            Ok(Some(StoredVideoSession {
                video_path: row.get(0)?,
                last_position: sanitize_non_negative_secs(row.get(1)?),
                duration: sanitize_non_negative_secs(row.get(2)?),
                last_opened_at: row.get(3)?,
            }))
        } else {
            Ok(None)
        }
    }

    /// List recent video sessions ordered by `last_opened_at DESC`, capped at `limit`.
    pub fn list_video_sessions(&self, limit: usize) -> AppResult<Vec<StoredVideoSession>> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let limit_i64 = i64::try_from(limit).unwrap_or(i64::MAX);
        let mut stmt = conn.prepare(
            "SELECT video_path, last_position, duration, last_opened_at
             FROM video_sessions
             ORDER BY last_opened_at DESC, video_path ASC
             LIMIT ?1",
        )?;
        let rows = stmt.query_map(params![limit_i64], |row| {
            Ok(StoredVideoSession {
                video_path: row.get(0)?,
                last_position: sanitize_non_negative_secs(row.get(1)?),
                duration: sanitize_non_negative_secs(row.get(2)?),
                last_opened_at: row.get(3)?,
            })
        })?;
        let mut result = Vec::new();
        for row in rows {
            result.push(row?);
        }
        Ok(result)
    }

    /// Remove a recent video session row without touching saved clips or files.
    pub fn delete_video_session(&self, video_path: &str) -> AppResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute(
            "DELETE FROM video_sessions WHERE video_path = ?1",
            params![video_path],
        )?;
        Ok(())
    }

    pub fn delete_clip(&self, id: i64) -> AppResult<()> {
        let conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        conn.execute("DELETE FROM clips WHERE id = ?1", params![id])?;
        Ok(())
    }

    /// Delete multiple clip rows atomically inside a single SQLite transaction.
    pub fn delete_clips(&self, ids: &[i64]) -> AppResult<()> {
        if ids.is_empty() {
            return Ok(());
        }
        let mut conn = self
            .conn
            .lock()
            .map_err(|e| AppError::Storage(e.to_string()))?;
        let tx = conn.transaction()?;
        {
            let mut stmt = tx.prepare("DELETE FROM clips WHERE id = ?1")?;
            for &id in ids {
                stmt.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use chrono::Datelike;
    use tempfile::TempDir;

    #[test]
    fn test_add_and_retrieve_clip() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let clip = store
            .add_clip("/path/to/video.mp4", "/path/to/clip.mp4", 10.0, 20.0)
            .unwrap();

        assert_eq!(clip.start_time, 10.0);
        assert_eq!(clip.end_time, 20.0);

        let clips = store.get_clips_for_video("/path/to/video.mp4").unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].clip_path, "/path/to/clip.mp4");
    }

    #[test]
    fn test_get_clip_by_id() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        assert!(store.get_clip_by_id(999).unwrap().is_none());

        let clip = store
            .add_clip("/path/to/video.mp4", "/path/to/clip.mp4", 5.0, 15.0)
            .unwrap();
        let fetched = store.get_clip_by_id(clip.id).unwrap().unwrap();
        assert_eq!(fetched.id, clip.id);
        assert_eq!(fetched.video_path, "/path/to/video.mp4");
        assert_eq!(fetched.clip_path, "/path/to/clip.mp4");
        assert_eq!(fetched.start_time, 5.0);
        assert_eq!(fetched.end_time, 15.0);
    }

    #[test]
    fn test_delete_clip() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let clip = store
            .add_clip("/path/to/video.mp4", "/path/to/clip.mp4", 10.0, 20.0)
            .unwrap();

        store.delete_clip(clip.id).unwrap();

        let clips = store.get_clips_for_video("/path/to/video.mp4").unwrap();
        assert_eq!(clips.len(), 0);
    }

    #[test]
    fn test_delete_clips_transactional() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let c1 = store
            .add_clip("/test/video.mp4", "/test/clip1.mp4", 0.0, 5.0)
            .unwrap();
        let c2 = store
            .add_clip("/test/video.mp4", "/test/clip2.mp4", 5.0, 10.0)
            .unwrap();
        let c3 = store
            .add_clip("/test/video.mp4", "/test/clip3.mp4", 10.0, 15.0)
            .unwrap();

        store.delete_clips(&[]).unwrap();
        assert_eq!(
            store.get_clips_for_video("/test/video.mp4").unwrap().len(),
            3
        );

        store.delete_clips(&[c1.id, c3.id]).unwrap();
        let remaining = store.get_clips_for_video("/test/video.mp4").unwrap();
        assert_eq!(remaining.len(), 1);
        assert_eq!(remaining[0].id, c2.id);
    }

    #[test]
    fn test_wal_mode_index_and_user_version() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let conn = store.conn.lock().unwrap();
        let mode: String = conn
            .query_row("PRAGMA journal_mode", [], |r| r.get(0))
            .unwrap();
        assert_eq!(mode.to_lowercase(), "wal");

        let version: i64 = conn
            .query_row("PRAGMA user_version", [], |r| r.get(0))
            .unwrap();
        assert_eq!(version, 5);

        let idx_count: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master
                 WHERE type = 'index' AND name = 'idx_clips_video_path_created'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(idx_count, 1);
    }

    #[test]
    fn test_duplicate_clip_paths_are_rejected() {
        let temp_dir = TempDir::new().unwrap();
        let store = ClipStore::with_path(&temp_dir.path().join("test.db")).unwrap();
        let original = store.add_clip("/video.mp4", "/clip.mp4", 1.0, 2.0).unwrap();

        assert!(store.contains_clip_path("/clip.mp4").unwrap());
        assert!(!store.contains_clip_path("/unused.mp4").unwrap());
        assert!(store
            .add_clip("/other-video.mp4", "/clip.mp4", 3.0, 4.0)
            .is_err());
        assert_eq!(
            store
                .get_clip_by_id(original.id)
                .unwrap()
                .unwrap()
                .start_time,
            1.0
        );
    }

    #[test]
    fn test_migration_keeps_newest_record_for_reused_path() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("legacy.db");
        let clip_path = temp_dir.path().join("clip.mp4");
        std::fs::write(&clip_path, "new highlight").unwrap();
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    video_path TEXT NOT NULL,
                    clip_path TEXT NOT NULL,
                    start_time REAL NOT NULL,
                    end_time REAL NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX idx_clips_video_path_created
                    ON clips(video_path, created_at DESC, id DESC);
                PRAGMA user_version = 1;",
            )
            .unwrap();
            for start in [1.0, 30.0] {
                conn.execute(
                    "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                     VALUES ('/video.mp4', ?1, ?2, ?3, '2026-01-01T00:00:00Z')",
                    params![clip_path.to_str().unwrap(), start, start + 5.0],
                )
                .unwrap();
            }
        }

        let store = ClipStore::with_path(&db_path).unwrap();
        let clips = store.get_clips_for_video("/video.mp4").unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].id, 2);
        assert_eq!(clips[0].start_time, 30.0);
        assert!(store.get_clip_by_id(1).unwrap().is_none());
        assert_eq!(
            std::fs::read_to_string(&clip_path).unwrap(),
            "new highlight"
        );
        assert!(store
            .add_clip("/video.mp4", clip_path.to_str().unwrap(), 50.0, 55.0)
            .is_err());
    }

    #[test]
    fn test_get_clips_ordered_by_created_at_desc_and_id_desc() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        {
            let conn = store.conn.lock().unwrap();
            let rows = [
                (
                    "/test/video.mp4",
                    "/test/oldest.mp4",
                    "2026-05-24T07:00:00.000000000Z",
                ),
                (
                    "/test/video.mp4",
                    "/test/tie_a.mp4",
                    "2026-05-24T08:00:00.000000000Z",
                ),
                (
                    "/test/video.mp4",
                    "/test/tie_b.mp4",
                    "2026-05-24T08:00:00.000000000Z",
                ),
                (
                    "/test/video.mp4",
                    "/test/newest.mp4",
                    "2026-05-24T09:00:00.000000000Z",
                ),
            ];
            for (vp, cp, ts) in rows {
                conn.execute(
                    "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                     VALUES (?1, ?2, 0.0, 5.0, ?3)",
                    params![vp, cp, ts],
                )
                .unwrap();
            }
        }

        let clips = store.get_clips_for_video("/test/video.mp4").unwrap();
        let paths: Vec<&str> = clips.iter().map(|c| c.clip_path.as_str()).collect();
        assert_eq!(
            paths,
            vec![
                "/test/newest.mp4",
                "/test/tie_b.mp4",
                "/test/tie_a.mp4",
                "/test/oldest.mp4",
            ]
        );
    }

    #[test]
    fn test_parse_datetime_rfc3339() {
        let result = parse_datetime("2026-05-24T07:46:33.067665Z").unwrap();
        assert_eq!(result.year(), 2026);
        assert_eq!(result.month(), 5);
        assert_eq!(result.day(), 24);
    }

    #[test]
    fn test_parse_datetime_rfc3339_with_offset() {
        let result = parse_datetime("2026-05-24T07:46:33+00:00").unwrap();
        assert_eq!(result.year(), 2026);
    }

    #[test]
    fn test_parse_datetime_naive() {
        let result = parse_datetime("2026-05-24T07:46:33.067665").unwrap();
        assert_eq!(result.year(), 2026);
        assert_eq!(result.month(), 5);
        assert_eq!(result.day(), 24);
    }

    #[test]
    fn test_parse_datetime_invalid() {
        let result = parse_datetime("not a date");
        assert!(result.is_err());
    }

    #[test]
    fn test_parse_datetime_invalid_format() {
        let result = parse_datetime("2026/05/24 07:46:33");
        assert!(result.is_err());
    }

    #[test]
    fn test_get_clips_for_video_empty() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let clips = store.get_clips_for_video("/nonexistent/video.mp4").unwrap();
        assert_eq!(clips.len(), 0);
    }

    #[test]
    fn test_multiple_clips_same_video() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let video_path = "/test/video.mp4";
        for i in 0..5 {
            let clip_path = format!("/test/clip{}.mp4", i);
            store
                .add_clip(
                    video_path,
                    &clip_path,
                    i as f64 * 10.0,
                    i as f64 * 10.0 + 5.0,
                )
                .unwrap();
        }

        let clips = store.get_clips_for_video(video_path).unwrap();
        assert_eq!(clips.len(), 5);
    }

    #[test]
    fn test_delete_nonexistent_clip() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let result = store.delete_clip(999);
        assert!(result.is_ok());
    }

    #[test]
    fn test_clip_serialization() {
        let clip = Clip {
            id: 1,
            video_path: "/test/video.mp4".to_string(),
            clip_path: "/test/clip.mp4".to_string(),
            start_time: 10.5,
            end_time: 20.3,
            created_at: Utc::now(),
        };

        let json = serde_json::to_string(&clip).unwrap();
        let deserialized: Clip = serde_json::from_str(&json).unwrap();

        assert_eq!(deserialized.id, clip.id);
        assert_eq!(deserialized.video_path, clip.video_path);
        assert_eq!(deserialized.clip_path, clip.clip_path);
    }

    #[test]
    fn test_concurrent_store_access() {
        use std::sync::Arc;
        use std::thread;

        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = Arc::new(ClipStore::with_path(&db_path).unwrap());

        let mut handles = vec![];
        for i in 0..5 {
            let store_clone = Arc::clone(&store);
            let handle = thread::spawn(move || {
                let clip_path = format!("/test/clip{}.mp4", i);
                store_clone
                    .add_clip("/test/video.mp4", &clip_path, i as f64, i as f64 + 1.0)
                    .unwrap();
            });
            handles.push(handle);
        }

        for handle in handles {
            handle.join().unwrap();
        }

        let clips = store.get_clips_for_video("/test/video.mp4").unwrap();
        assert_eq!(clips.len(), 5);
    }

    #[test]
    fn test_storage_skips_corrupt_datetime_rows() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let valid = store
            .add_clip("/test/video.mp4", "/test/valid_clip.mp4", 0.0, 5.0)
            .unwrap();

        // Directly insert a clip with an invalid datetime format
        {
            let conn = store.conn.lock().unwrap();
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    "/test/video.mp4",
                    "/test/corrupt_clip.mp4",
                    0.0,
                    10.0,
                    "invalid-datetime-format",
                ],
            )
            .unwrap();
        }

        // Corrupt row should be skipped while valid rows still load cleanly
        let clips = store.get_clips_for_video("/test/video.mp4").unwrap();
        assert_eq!(clips.len(), 1);
        assert_eq!(clips[0].id, valid.id);
        assert_eq!(clips[0].clip_path, "/test/valid_clip.mp4");
        assert!(store.contains_clip_path("/test/corrupt_clip.mp4").unwrap());
    }

    #[test]
    fn test_init_schema_directly() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        assert!(store.init_schema().is_ok());
        assert!(store.init_schema().is_ok());
    }

    #[test]
    fn test_with_path_creates_parent_directories() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir
            .path()
            .join("level1")
            .join("level2")
            .join("test.db");

        let result = ClipStore::with_path(&db_path);
        assert!(result.is_ok());
        assert!(db_path.exists());
    }

    #[test]
    fn test_add_clip_returns_correct_clip() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let video_path = "/test/video.mp4";
        let clip_path = "/test/clip.mp4";
        let start_time = 10.5;
        let end_time = 20.3;

        let clip = store
            .add_clip(video_path, clip_path, start_time, end_time)
            .unwrap();

        assert_eq!(clip.video_path, video_path);
        assert_eq!(clip.clip_path, clip_path);
        assert_eq!(clip.start_time, start_time);
        assert_eq!(clip.end_time, end_time);
        assert!(clip.id > 0);
    }

    #[test]
    fn test_delete_clip_returns_ok_even_if_not_found() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        let result = store.delete_clip(999);
        assert!(result.is_ok());
    }

    #[test]
    fn test_get_all_clips_across_videos_and_editor_drafts() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("test.db");
        let store = ClipStore::with_path(&db_path).unwrap();

        store
            .add_clip("/game1.mp4", "/clips/g1_c1.mp4", 0.0, 5.0)
            .unwrap();
        store
            .add_clip("/game2.mp4", "/clips/g2_c1.mp4", 10.0, 15.0)
            .unwrap();

        let all = store.get_all_clips().unwrap();
        assert_eq!(all.len(), 2);

        assert!(store.get_editor_draft("/game1.mp4").unwrap().is_none());
        let ts1 = store.save_editor_draft("/game1.mp4", r#"{"v":1}"#).unwrap();
        let (json1, fetched_ts1) = store.get_editor_draft("/game1.mp4").unwrap().unwrap();
        assert_eq!(json1, r#"{"v":1}"#);
        assert_eq!(fetched_ts1, ts1);

        // Upsert overwrites cleanly
        store.save_editor_draft("/game1.mp4", r#"{"v":2}"#).unwrap();
        let (json2, _) = store.get_editor_draft("/game1.mp4").unwrap().unwrap();
        assert_eq!(json2, r#"{"v":2}"#);

        store.delete_editor_draft("/game1.mp4").unwrap();
        assert!(store.get_editor_draft("/game1.mp4").unwrap().is_none());
    }

    #[test]
    fn test_migration_v2_to_v3_preserves_clips_and_adds_editor_drafts() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("v2.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    video_path TEXT NOT NULL,
                    clip_path TEXT NOT NULL,
                    start_time REAL NOT NULL,
                    end_time REAL NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX idx_clips_video_path_created
                    ON clips(video_path, created_at DESC, id DESC);
                CREATE UNIQUE INDEX idx_clips_path ON clips(clip_path);
                PRAGMA user_version = 2;",
            )
            .unwrap();
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/game.mp4', '/clip.mp4', 1.0, 6.0, '2026-05-01T00:00:00Z')",
                [],
            )
            .unwrap();
        }

        let store = ClipStore::with_path(&db_path).unwrap();
        assert_eq!(store.get_all_clips().unwrap().len(), 1);
        store
            .save_editor_draft("/game.mp4", r#"{"items":[]}"#)
            .unwrap();
        assert!(store.get_editor_draft("/game.mp4").unwrap().is_some());
    }

    #[test]
    fn test_migration_v4_to_v5_skips_corrupt_timestamps_and_normalizes_max() {
        let temp_dir = TempDir::new().unwrap();
        let db_path = temp_dir.path().join("v4_corrupt.db");
        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "CREATE TABLE clips (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    video_path TEXT NOT NULL,
                    clip_path TEXT NOT NULL,
                    start_time REAL NOT NULL,
                    end_time REAL NOT NULL,
                    created_at TEXT NOT NULL
                );
                CREATE INDEX idx_clips_video_path_created
                    ON clips(video_path, created_at DESC, id DESC);
                CREATE UNIQUE INDEX idx_clips_path ON clips(clip_path);
                CREATE TABLE editor_drafts (
                    source_video_path TEXT PRIMARY KEY,
                    draft_json TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                CREATE TABLE editor_projects (
                    id TEXT PRIMARY KEY,
                    name TEXT NOT NULL,
                    source_video_path TEXT,
                    project_json TEXT NOT NULL,
                    created_at TEXT NOT NULL,
                    updated_at TEXT NOT NULL
                );
                PRAGMA user_version = 4;",
            )
            .unwrap();
            // Mixed valid + corrupt timestamps for /mixed.mp4; 'i' > '2' would have
            // wrongly won under raw SQL MAX(created_at).
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/mixed.mp4', '/mixed_1.mp4', 0.0, 5.0, '2026-05-24T07:46:33Z')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/mixed.mp4', '/mixed_2.mp4', 5.0, 10.0, '2026-05-24T07:46:33.500Z')",
                [],
            )
            .unwrap();
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/mixed.mp4', '/mixed_corrupt.mp4', 10.0, 15.0, 'invalid-datetime-format')",
                [],
            )
            .unwrap();
            // Only corrupt timestamp for /corrupt_only.mp4 — must not create a phantom session.
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/corrupt_only.mp4', '/corrupt_only_1.mp4', 0.0, 5.0, 'zzz-bad-ts')",
                [],
            )
            .unwrap();
            // Newer video with timezone offset (+02:00 => 07:00:00Z, earlier than 07:46:33.5Z)
            conn.execute(
                "INSERT INTO clips (video_path, clip_path, start_time, end_time, created_at)
                 VALUES ('/offset.mp4', '/offset_1.mp4', 0.0, 5.0, '2026-05-24T09:00:00+02:00')",
                [],
            )
            .unwrap();
        }

        let store = ClipStore::with_path(&db_path).unwrap();
        let sessions = store.list_video_sessions(20).unwrap();
        assert_eq!(sessions.len(), 2);
        assert_eq!(sessions[0].video_path, "/mixed.mp4");
        assert_eq!(sessions[0].last_opened_at, "2026-05-24T07:46:33.500000000Z");
        assert_eq!(sessions[1].video_path, "/offset.mp4");
        assert_eq!(sessions[1].last_opened_at, "2026-05-24T07:00:00.000000000Z");
        assert!(store
            .get_video_session("/corrupt_only.mp4")
            .unwrap()
            .is_none());
    }

    #[test]
    fn test_update_video_position_clamps_against_existing_duration_when_duration_is_zero() {
        let temp_dir = TempDir::new().unwrap();
        let store = ClipStore::with_path(&temp_dir.path().join("clamp.db")).unwrap();

        store.upsert_video_session("/game.mp4", 60.0).unwrap();
        store
            .update_video_position("/game.mp4", 120.0, 0.0)
            .unwrap();

        let session = store.get_video_session("/game.mp4").unwrap().unwrap();
        assert_eq!(session.duration, 60.0);
        assert_eq!(session.last_position, 60.0);

        // Positive duration updates both duration and clamps position.
        store
            .update_video_position("/game.mp4", 90.0, 45.0)
            .unwrap();
        let updated = store.get_video_session("/game.mp4").unwrap().unwrap();
        assert_eq!(updated.duration, 45.0);
        assert_eq!(updated.last_position, 45.0);
    }
}
