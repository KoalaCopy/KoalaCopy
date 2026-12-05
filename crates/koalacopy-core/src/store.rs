use std::collections::HashMap;
use std::path::Path;

use koalacopy_hash::{HashAlgorithm, HashDigestMap};
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};
use thiserror::Error;

#[derive(Debug, Error)]
pub enum StoreError {
    #[error("SQLite error: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("JSON serialization error: {0}")]
    Json(#[from] serde_json::Error),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
    #[error("persistent queue conflict: {0}")]
    QueueConflict(String),
    #[error("recovery validation failed: {0}")]
    Recovery(String),
    #[error("persistent task not found: {0}")]
    NotFound(String),
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn upgrading_legacy_database_preserves_checkpoints_without_inventing_new_evidence() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.db");
        let legacy = Connection::open(&path).unwrap();
        legacy
            .execute_batch(
                "CREATE TABLE verified_checkpoints (
            source_root TEXT NOT NULL, dest_root TEXT NOT NULL, rel_path TEXT NOT NULL,
            size_bytes INTEGER NOT NULL, mtime_secs INTEGER NOT NULL, hashes_json TEXT NOT NULL,
            PRIMARY KEY (source_root, dest_root, rel_path));",
            )
            .unwrap();
        legacy.execute("INSERT INTO verified_checkpoints VALUES ('source', 'target', 'clip.bin', 3, 100, ?1)",
            params![r#"{"md5":"900150983cd24fb0d6963f7d28e17f72"}"#]).unwrap();
        drop(legacy);
        let store = StateStore::open(&path).unwrap();
        assert_eq!(
            store.load_checkpoints_for_source("source").unwrap().len(),
            1
        );
        assert!(store.list_file_evidence("any-job").unwrap().is_empty());
    }

    #[test]
    fn corrupt_checkpoint_json_is_an_explicit_error() {
        let store = StateStore::open_in_memory().unwrap();
        store.conn.execute("INSERT INTO verified_checkpoints VALUES ('source', 'target', 'clip', 3, 100, 'invalid json')", []).unwrap();
        assert!(matches!(
            store.load_checkpoints_for_source("source"),
            Err(StoreError::Json(_))
        ));
    }

    #[test]
    fn clearing_transfer_history_is_atomic_and_preserves_saved_presets() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("legacy.db");
        let store = StateStore::open(&path).unwrap();
        let preset = WorkflowPreset {
            id: "saved-workflow".into(),
            name: "Daily offload".into(),
            naming_template: "{date}/{card_label}".into(),
            algorithms: vec![HashAlgorithm::Xxh3],
            verify_mode: "full_readback".into(),
            generate_asc_mhl: true,
            generate_html_report: true,
            webhook_url: None,
        };
        store.save_preset(&preset).unwrap();
        store.conn.execute_batch(r#"
            INSERT INTO verified_checkpoints VALUES ('source', 'target', 'clip.bin', 3, 100, '{}');
            INSERT INTO job_history VALUES ('attempt', 'Project', 'A001', 'source', 3, 0, '2026-12-05T00:00:00Z', '{}');
            INSERT INTO file_verification_evidence VALUES ('attempt', 'source', 'target', 'clip.bin', 1, '2026-12-05T00:00:00Z', '{}');
            INSERT INTO persistent_queue VALUES ('queued-job', 0, 'failed', NULL, '{}', '2026-12-05T00:00:00Z');
            INSERT INTO queue_attempts VALUES ('attempt', 'queued-job', 1, 'failed', '{}', '2026-12-05T00:00:00Z', '2026-12-05T00:00:01Z', 'Disconnected', '{}');
            CREATE TRIGGER prevent_history_clear BEFORE DELETE ON job_history
                BEGIN SELECT RAISE(ABORT, 'simulated migration failure'); END;
        "#).unwrap();
        let transfer_tables = [
            "queue_attempts",
            "persistent_queue",
            "job_history",
            "file_verification_evidence",
            "verified_checkpoints",
        ];

        assert!(store.clear_transfer_history().is_err());
        for table in transfer_tables {
            let count: i64 = store
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 1, "failed cleanup must roll back {table}");
        }
        store
            .conn
            .execute_batch("DROP TRIGGER prevent_history_clear")
            .unwrap();
        store.clear_transfer_history().unwrap();
        drop(store);

        let reopened = StateStore::open(&path).unwrap();
        for table in transfer_tables {
            let count: i64 = reopened
                .conn
                .query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |row| {
                    row.get(0)
                })
                .unwrap();
            assert_eq!(count, 0, "old transfer records remain in {table}");
        }
        assert_eq!(
            serde_json::to_value(reopened.list_presets().unwrap()).unwrap(),
            serde_json::to_value(vec![preset]).unwrap(),
        );
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkflowPreset {
    pub id: String,
    pub name: String,
    pub naming_template: String,
    pub algorithms: Vec<HashAlgorithm>,
    pub verify_mode: String,
    pub generate_asc_mhl: bool,
    pub generate_html_report: bool,
    pub webhook_url: Option<String>,
}

#[derive(Clone, Debug)]
pub struct PendingCheckpoint {
    pub dest_root: String,
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_secs: i64,
    pub hashes: HashDigestMap,
}

/// Embedded SQLite store (WAL mode) tracking workflow presets, job history,
/// and per-file verified checkpoints for instant crash/disconnect resume.
pub struct StateStore {
    pub(crate) conn: Connection,
    durable: bool,
}

impl StateStore {
    pub fn open(db_path: &Path) -> Result<Self, StoreError> {
        if let Some(parent) = db_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let conn = Connection::open(db_path)?;
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        let durable: bool = conn.query_row(
            "SELECT file != '' FROM pragma_database_list WHERE name = 'main'",
            [],
            |row| row.get(0),
        )?;
        let store = Self { conn, durable };
        store.init_schema()?;
        Ok(store)
    }

    pub fn open_in_memory() -> Result<Self, StoreError> {
        let conn = Connection::open_in_memory()?;
        let store = Self {
            conn,
            durable: false,
        };
        store.init_schema()?;
        Ok(store)
    }

    pub fn is_durable(&self) -> bool {
        self.durable
    }

    fn init_schema(&self) -> Result<(), StoreError> {
        self.conn.execute_batch(
            r#"
            CREATE TABLE IF NOT EXISTS presets (
                id TEXT PRIMARY KEY,
                name TEXT NOT NULL,
                payload_json TEXT NOT NULL,
                updated_at INTEGER NOT NULL
            );

            CREATE TABLE IF NOT EXISTS verified_checkpoints (
                source_root TEXT NOT NULL,
                dest_root TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                size_bytes INTEGER NOT NULL,
                mtime_secs INTEGER NOT NULL,
                hashes_json TEXT NOT NULL,
                PRIMARY KEY (source_root, dest_root, rel_path)
            );

            CREATE TABLE IF NOT EXISTS job_history (
                job_id TEXT PRIMARY KEY,
                project_name TEXT NOT NULL,
                roll_name TEXT NOT NULL,
                source_path TEXT NOT NULL,
                total_bytes INTEGER NOT NULL,
                safe_to_format INTEGER NOT NULL,
                finished_at TEXT NOT NULL,
                report_json TEXT NOT NULL
            );

            CREATE TABLE IF NOT EXISTS file_verification_evidence (
                job_id TEXT NOT NULL,
                source_root TEXT NOT NULL,
                dest_root TEXT NOT NULL,
                rel_path TEXT NOT NULL,
                attempt INTEGER NOT NULL,
                recorded_at TEXT NOT NULL,
                evidence_json TEXT NOT NULL,
                PRIMARY KEY (job_id, dest_root, rel_path, attempt)
            );

            CREATE TABLE IF NOT EXISTS persistent_queue (
                id TEXT PRIMARY KEY,
                position INTEGER NOT NULL UNIQUE,
                state TEXT NOT NULL,
                active_attempt_id TEXT,
                record_json TEXT NOT NULL,
                updated_at TEXT NOT NULL
            );
            CREATE INDEX IF NOT EXISTS persistent_queue_state ON persistent_queue(state);
            CREATE TABLE IF NOT EXISTS queue_attempts (
                attempt_id TEXT PRIMARY KEY,
                queue_id TEXT NOT NULL,
                sequence INTEGER NOT NULL,
                state TEXT NOT NULL,
                config_json TEXT NOT NULL,
                started_at TEXT NOT NULL,
                finished_at TEXT,
                error TEXT,
                report_json TEXT,
                UNIQUE(queue_id, sequence)
            );
            CREATE INDEX IF NOT EXISTS queue_attempts_queue ON queue_attempts(queue_id, sequence);
            "#,
        )?;
        Ok(())
    }

    pub fn save_preset(&self, preset: &WorkflowPreset) -> Result<(), StoreError> {
        let json = serde_json::to_string(preset)?;
        let now = chrono::Utc::now().timestamp();
        self.conn.execute(
            "INSERT OR REPLACE INTO presets (id, name, payload_json, updated_at) VALUES (?1, ?2, ?3, ?4)",
            params![preset.id, preset.name, json, now],
        )?;
        Ok(())
    }

    pub fn list_presets(&self) -> Result<Vec<WorkflowPreset>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT payload_json FROM presets ORDER BY updated_at DESC")?;
        let rows = stmt.query_map([], |row| row.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            let json = r?;
            out.push(serde_json::from_str(&json)?);
        }
        Ok(out)
    }

    /// Remove previous transfer records when migrating to session-only history.
    /// The caller must own the runtime lease and have no active transfers.
    /// Workflow presets are retained; opening a store alone never clears history.
    pub fn clear_transfer_history(&self) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute_batch(
            "DELETE FROM queue_attempts;
             DELETE FROM persistent_queue;
             DELETE FROM job_history;
             DELETE FROM file_verification_evidence;
             DELETE FROM verified_checkpoints;",
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Preloads all previously verified checkpoints for `source_root` in a single query
    /// (`(dest_root, rel_path) -> (size_bytes, mtime_secs, hashes)`), eliminating per-file SELECTs.
    pub fn load_checkpoints_for_source(
        &self,
        source_root: &str,
    ) -> Result<HashMap<(String, String), (u64, i64, HashDigestMap)>, StoreError> {
        let mut stmt = self.conn.prepare(
            r#"
            SELECT dest_root, rel_path, size_bytes, mtime_secs, hashes_json
            FROM verified_checkpoints
            WHERE source_root = ?1
            "#,
        )?;
        let rows = stmt.query_map(params![source_root], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, i64>(2)? as u64,
                r.get::<_, i64>(3)?,
                r.get::<_, String>(4)?,
            ))
        })?;

        let mut map = HashMap::new();
        for row in rows {
            let (dest_root, rel_path, size_bytes, mtime_secs, hashes_json) = row?;
            // A damaged ledger is an error, never a reason to silently discard history.
            let hashes = serde_json::from_str::<HashDigestMap>(&hashes_json)?;
            map.insert((dest_root, rel_path), (size_bytes, mtime_secs, hashes));
        }
        Ok(map)
    }

    /// Persist current, observed evidence and its recovery hint in one transaction.
    /// Legacy checkpoints remain readable but never establish current verification.
    pub fn record_file_evidence(
        &self,
        source_root: &str,
        checkpoint: &PendingCheckpoint,
        evidence: &koalacopy_report::FileDestinationEvidence,
    ) -> Result<(), StoreError> {
        let tx = self.conn.unchecked_transaction()?;
        tx.execute(
            "INSERT OR REPLACE INTO file_verification_evidence
             (job_id, source_root, dest_root, rel_path, attempt, recorded_at, evidence_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
            params![
                evidence.job_id,
                source_root,
                checkpoint.dest_root,
                checkpoint.rel_path,
                evidence.attempt,
                chrono::Utc::now().to_rfc3339(),
                serde_json::to_string(evidence)?
            ],
        )?;
        if evidence.outcome == koalacopy_report::TransferOutcome::Completed
            && !evidence.hashes.is_empty()
            && !checkpoint.hashes.is_empty()
            && evidence.error.is_none()
        {
            tx.execute(
                "INSERT OR REPLACE INTO verified_checkpoints
             (source_root, dest_root, rel_path, size_bytes, mtime_secs, hashes_json)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![
                    source_root,
                    checkpoint.dest_root,
                    checkpoint.rel_path,
                    checkpoint.size_bytes as i64,
                    checkpoint.mtime_secs,
                    serde_json::to_string(&checkpoint.hashes)?
                ],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn list_file_evidence(
        &self,
        job_id: &str,
    ) -> Result<Vec<koalacopy_report::FileDestinationEvidence>, StoreError> {
        let mut stmt = self.conn.prepare(
            "SELECT evidence_json FROM file_verification_evidence
             WHERE job_id = ?1 ORDER BY rel_path, dest_root, attempt",
        )?;
        let rows = stmt.query_map(params![job_id], |row| row.get::<_, String>(0))?;
        rows.map(|row| Ok(serde_json::from_str(&row?)?)).collect()
    }

    /// Commits a batch of verified checkpoints inside a single SQLite transaction,
    /// eliminating per-file WAL fsync overhead when offloading hundreds of RAW photos.
    pub fn record_verified_checkpoints_batch(
        &self,
        source_root: &str,
        batch: &[PendingCheckpoint],
    ) -> Result<(), StoreError> {
        if batch.is_empty() {
            return Ok(());
        }
        let tx = self.conn.unchecked_transaction()?;
        {
            let mut stmt = tx.prepare_cached(
                r#"
                INSERT OR REPLACE INTO verified_checkpoints
                (source_root, dest_root, rel_path, size_bytes, mtime_secs, hashes_json)
                VALUES (?1, ?2, ?3, ?4, ?5, ?6)
                "#,
            )?;
            for item in batch {
                let hashes_json = serde_json::to_string(&item.hashes)?;
                stmt.execute(params![
                    source_root,
                    item.dest_root,
                    item.rel_path,
                    item.size_bytes as i64,
                    item.mtime_secs,
                    hashes_json
                ])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    pub fn record_verified_checkpoint(
        &self,
        source_root: &str,
        dest_root: &str,
        rel_path: &str,
        size_bytes: u64,
        mtime_secs: i64,
        hashes: &HashDigestMap,
    ) -> Result<(), StoreError> {
        let hashes_json = serde_json::to_string(hashes)?;
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO verified_checkpoints
            (source_root, dest_root, rel_path, size_bytes, mtime_secs, hashes_json)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6)
            "#,
            params![
                source_root,
                dest_root,
                rel_path,
                size_bytes as i64,
                mtime_secs,
                hashes_json
            ],
        )?;
        Ok(())
    }

    /// Returns cached verified digests if this exact file (`size + mtime`) was already
    /// physically verified onto `dest_root` in an interrupted run.
    pub fn lookup_verified_checkpoint(
        &self,
        source_root: &str,
        dest_root: &str,
        rel_path: &str,
        size_bytes: u64,
        mtime_secs: i64,
    ) -> Result<Option<HashDigestMap>, StoreError> {
        let row: Option<String> = self
            .conn
            .query_row(
                r#"
                SELECT hashes_json FROM verified_checkpoints
                WHERE source_root = ?1 AND dest_root = ?2 AND rel_path = ?3
                  AND size_bytes = ?4 AND mtime_secs = ?5
                "#,
                params![
                    source_root,
                    dest_root,
                    rel_path,
                    size_bytes as i64,
                    mtime_secs
                ],
                |r| r.get(0),
            )
            .optional()?;

        match row {
            Some(json) => Ok(Some(serde_json::from_str(&json)?)),
            None => Ok(None),
        }
    }

    pub fn record_job_report(
        &self,
        report: &koalacopy_report::OffloadJobReport,
    ) -> Result<(), StoreError> {
        let json = serde_json::to_string(report)?;
        self.conn.execute(
            r#"
            INSERT OR REPLACE INTO job_history
            (job_id, project_name, roll_name, source_path, total_bytes, safe_to_format, finished_at, report_json)
            VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)
            "#,
            params![
                report.job_id,
                report.project_name,
                report.camera_and_roll,
                report.source_path,
                report.total_bytes as i64,
                i32::from(report.can_format_source()),
                report.finished_at.to_rfc3339(),
                json,
            ],
        )?;
        Ok(())
    }

    pub fn get_job_report(
        &self,
        job_id: &str,
    ) -> Result<Option<koalacopy_report::OffloadJobReport>, StoreError> {
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT report_json FROM job_history WHERE job_id = ?1",
                params![job_id],
                |row| row.get(0),
            )
            .optional()?;
        value
            .map(|value| {
                let mut report: koalacopy_report::OffloadJobReport = serde_json::from_str(&value)?;
                report.invalidate_safety_decision("历史报告仅供审计；格式化资格需要本次重新核验。");
                Ok(report)
            })
            .transpose()
    }

    pub fn list_recent_reports(
        &self,
        limit: usize,
    ) -> Result<Vec<koalacopy_report::OffloadJobReport>, StoreError> {
        let mut stmt = self
            .conn
            .prepare("SELECT report_json FROM job_history ORDER BY finished_at DESC LIMIT ?1")?;
        let rows = stmt.query_map(params![limit as i64], |r| r.get::<_, String>(0))?;
        let mut out = Vec::new();
        for r in rows {
            let mut report: koalacopy_report::OffloadJobReport = serde_json::from_str(&r?)?;
            report.invalidate_safety_decision("历史报告仅供审计；格式化资格需要本次重新核验。");
            for file in &mut report.files {
                file.verified = file.verification_status
                    == koalacopy_report::VerificationStatus::ReadbackVerified;
            }
            for destination in &mut report.destinations {
                destination.status = destination.verification_status.as_str().to_string();
            }
            out.push(report);
        }
        Ok(out)
    }
}
