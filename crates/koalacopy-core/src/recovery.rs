//! Durable queue ownership and conservative device relocation. Loading never starts work.
use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};

use chrono::{DateTime, Utc};
use koalacopy_hash::HashDigestMap;
use koalacopy_report::{
    DeliveryStatus, DestinationSummary, FileDestinationEvidence, FileTransferRecord,
    OffloadJobReport, TransferOutcome, VerificationStatus,
};
use koalacopy_vfs::{capture_file_identity, reject_link_components, FileIdentity};
use rusqlite::{params, Connection, OptionalExtension, Transaction, TransactionBehavior};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use uuid::Uuid;

use crate::{resolve_naming_template, scan_job_source, OffloadJobConfig, StateStore, StoreError};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueueState {
    Queued,
    Running,
    Cancelling,
    Completed,
    PartialSuccess,
    Failed,
    Cancelled,
    Interrupted,
    Abandoned,
}

impl QueueState {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Queued => "queued",
            Self::Running => "running",
            Self::Cancelling => "cancelling",
            Self::Completed => "completed",
            Self::PartialSuccess => "partial_success",
            Self::Failed => "failed",
            Self::Cancelled => "cancelled",
            Self::Interrupted => "interrupted",
            Self::Abandoned => "abandoned",
        }
    }
    pub fn is_active(self) -> bool {
        matches!(self, Self::Running | Self::Cancelling)
    }
    pub fn is_terminal(self) -> bool {
        !matches!(self, Self::Queued | Self::Running | Self::Cancelling)
    }
    pub fn from_outcome(outcome: TransferOutcome) -> Option<Self> {
        Some(match outcome {
            TransferOutcome::Completed => Self::Completed,
            TransferOutcome::PartialSuccess => Self::PartialSuccess,
            TransferOutcome::Failed => Self::Failed,
            TransferOutcome::Cancelled => Self::Cancelled,
            TransferOutcome::Interrupted => Self::Interrupted,
            TransferOutcome::Pending => return None,
        })
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ResolvedDestination {
    pub label: String,
    pub resolved_path: String,
}

/// Identity is encoded as an opaque JSON string so JavaScript cannot round 128-bit file IDs.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PathBinding {
    pub path: String,
    pub anchor_path: String,
    pub anchor_identity: String,
    pub relative_suffix: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceFileSnapshot {
    pub rel_path: String,
    pub size_bytes: u64,
    pub mtime_unix_secs: i64,
    pub mtime_nanos: u32,
    pub identity: String,
    #[serde(default)]
    pub hashes: HashDigestMap,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct SourceSnapshot {
    pub root: PathBinding,
    pub files: Vec<SourceFileSnapshot>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct EnqueueQueueJob {
    pub id: String,
    pub config: OffloadJobConfig,
    #[serde(default)]
    pub depends_on_id: Option<String>,
    #[serde(default)]
    pub cascade_source_index: Option<usize>,
    #[serde(default)]
    pub ui_payload: Value,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DurableQueueRecord {
    pub id: String,
    pub position: i64,
    pub state: QueueState,
    pub config: OffloadJobConfig,
    pub resolved_destinations: Vec<ResolvedDestination>,
    pub depends_on_id: Option<String>,
    pub cascade_source_index: Option<usize>,
    pub ui_payload: Value,
    pub source_snapshot: Option<SourceSnapshot>,
    pub destination_bindings: Vec<PathBinding>,
    pub bound_dependency_attempt_id: Option<String>,
    pub active_attempt_id: Option<String>,
    pub last_attempt_id: Option<String>,
    pub attempt_count: u32,
    pub latest_report: Option<OffloadJobReport>,
    pub last_error: Option<String>,
    pub recovery_issues: Vec<String>,
    pub created_at: String,
    pub updated_at: String,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ClaimedQueueJob {
    pub record: DurableQueueRecord,
    pub attempt_id: String,
    pub config: OffloadJobConfig,
    pub target_indices: Vec<usize>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct QueueAttempt {
    pub attempt_id: String,
    pub queue_id: String,
    pub sequence: u32,
    pub state: QueueState,
    pub config: OffloadJobConfig,
    pub started_at: String,
    pub finished_at: Option<String>,
    pub error: Option<String>,
    pub report: Option<OffloadJobReport>,
}

fn recovery(message: impl Into<String>) -> StoreError {
    StoreError::Recovery(message.into())
}
fn conflict(message: impl Into<String>) -> StoreError {
    StoreError::QueueConflict(message.into())
}
fn validated_target_indices(
    selection: Option<&[usize]>,
    count: usize,
) -> Result<Vec<usize>, StoreError> {
    let indices = selection
        .map(<[usize]>::to_vec)
        .unwrap_or_else(|| (0..count).collect());
    let mut seen = HashSet::new();
    if indices.is_empty()
        || indices
            .iter()
            .any(|index| *index >= count || !seen.insert(*index))
    {
        return Err(conflict(
            "repair destination indices must be nonempty, distinct, and in range",
        ));
    }
    Ok(indices)
}
fn identity(value: &str) -> Result<FileIdentity, StoreError> {
    Ok(serde_json::from_str(value)?)
}
fn absolute(path: &Path) -> Result<PathBuf, StoreError> {
    if path.as_os_str().is_empty() {
        return Err(recovery("empty path"));
    }
    reject_link_components(path)?;
    Ok(std::path::absolute(path)?)
}
fn path_key(path: &str) -> String {
    let result = path.replace('\\', "/");
    if cfg!(windows) {
        result.to_lowercase()
    } else {
        result
    }
}

fn capture_binding(path: &Path) -> Result<PathBinding, StoreError> {
    let path = absolute(path)?;
    let mut anchor = path.clone();
    while !anchor.try_exists()? {
        if !anchor.pop() {
            return Err(recovery(format!(
                "no available device for {}",
                path.display()
            )));
        }
    }
    let observed = capture_file_identity(&anchor)?;
    let suffix = path
        .strip_prefix(&anchor)
        .map_err(|e| recovery(e.to_string()))?;
    Ok(PathBinding {
        path: path.to_string_lossy().to_string(),
        anchor_path: anchor.to_string_lossy().to_string(),
        anchor_identity: serde_json::to_string(&observed)?,
        relative_suffix: suffix.to_string_lossy().to_string(),
    })
}

fn verify_binding(binding: &PathBinding, candidate: &Path) -> Result<(), StoreError> {
    let candidate = absolute(candidate)?;
    let suffix = Path::new(&binding.relative_suffix);
    if suffix
        .components()
        .any(|c| !matches!(c, Component::Normal(_)))
    {
        return Err(recovery("invalid saved relocation suffix"));
    }
    if !suffix.as_os_str().is_empty() && !candidate.ends_with(suffix) {
        return Err(recovery(format!(
            "relocation must preserve the saved folder suffix '{}'",
            suffix.display()
        )));
    }
    let mut anchor = candidate;
    for _ in suffix.components() {
        anchor.pop();
    }
    let current = capture_file_identity(&anchor).map_err(|e| {
        recovery(format!(
            "device/path unavailable at '{}': {e}",
            anchor.display()
        ))
    })?;
    if current.stable_key() != identity(&binding.anchor_identity)?.stable_key() {
        return Err(recovery(format!("'{}' is not the original device and folder; matching drive letters or labels are not sufficient", anchor.display())));
    }
    Ok(())
}

/// Verify each destination independently at the engine boundary so an unavailable
/// drive cannot prevent healthy destinations from completing.
pub fn validate_destination_binding(
    binding: &PathBinding,
    base_path: &Path,
) -> Result<(), StoreError> {
    verify_binding(binding, base_path)
}

fn capture_source(config: &OffloadJobConfig) -> Result<SourceSnapshot, StoreError> {
    let root = capture_binding(&config.source_path)?;
    if !root.relative_suffix.is_empty() {
        return Err(recovery("source is not available"));
    }
    let files = scan_job_source(config).map_err(|e| recovery(e.to_string()))?;
    if files.is_empty() {
        return Err(recovery("source contains no selected files"));
    }
    let mut snapshot = Vec::with_capacity(files.len());
    for file in files {
        let current = capture_file_identity(&file.abs_path)?;
        if current.len != file.size_bytes
            || !current.matches_unix_modified_time(file.mtime_unix_secs, file.mtime_nanos)
        {
            return Err(recovery("source changed during queue snapshot"));
        }
        let hashes = config
            .cascade_source_records
            .as_ref()
            .and_then(|records| records.iter().find(|r| r.rel_path == file.rel_path))
            .map(|r| r.hashes.clone())
            .unwrap_or_default();
        snapshot.push(SourceFileSnapshot {
            rel_path: file.rel_path,
            size_bytes: file.size_bytes,
            mtime_unix_secs: file.mtime_unix_secs,
            mtime_nanos: file.mtime_nanos,
            identity: serde_json::to_string(&current)?,
            hashes,
        });
    }
    Ok(SourceSnapshot {
        root,
        files: snapshot,
    })
}

fn verify_source(snapshot: &SourceSnapshot, config: &OffloadJobConfig) -> Result<(), StoreError> {
    verify_binding(&snapshot.root, &config.source_path)?;
    let current = scan_job_source(config).map_err(|e| recovery(e.to_string()))?;
    if current.len() != snapshot.files.len() {
        return Err(recovery("selected source file inventory changed"));
    }
    let expected: HashMap<_, _> = snapshot
        .files
        .iter()
        .map(|f| (path_key(&f.rel_path), f))
        .collect();
    for file in current {
        let old = expected.get(&path_key(&file.rel_path)).ok_or_else(|| {
            recovery(format!(
                "source file '{}' was not in the saved inventory",
                file.rel_path
            ))
        })?;
        let observed = capture_file_identity(&file.abs_path)?;
        if observed != identity(&old.identity)? {
            return Err(recovery(format!(
                "source file identity or metadata changed: {}",
                file.rel_path
            )));
        }
    }
    Ok(())
}

fn resolved_destinations(config: &OffloadJobConfig) -> Vec<ResolvedDestination> {
    let subfolder = config.resolved_output_subfolder.as_deref().unwrap_or("");
    config
        .destinations
        .iter()
        .map(|d| ResolvedDestination {
            label: d.label.clone(),
            resolved_path: d
                .base_path
                .join(subfolder.replace('/', std::path::MAIN_SEPARATOR_STR))
                .to_string_lossy()
                .to_string(),
        })
        .collect()
}

fn read_record(conn: &Connection, id: &str) -> Result<DurableQueueRecord, StoreError> {
    let raw: Option<(String, String, Option<String>)> = conn
        .query_row(
            "SELECT record_json,state,active_attempt_id FROM persistent_queue WHERE id=?1",
            params![id],
            |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        )
        .optional()?;
    let (raw, state, active) = raw.ok_or_else(|| StoreError::NotFound(id.into()))?;
    decode_record(&raw, id, &state, active.as_deref())
}
fn decode_record(
    raw: &str,
    id: &str,
    state: &str,
    active: Option<&str>,
) -> Result<DurableQueueRecord, StoreError> {
    let mut record: DurableQueueRecord = serde_json::from_str(raw)?;
    if record.id != id
        || record.state.as_str() != state
        || record.active_attempt_id.as_deref() != active
        || record.state.is_active() != active.is_some()
    {
        return Err(recovery(
            "persistent queue row identity/state is inconsistent",
        ));
    }
    let count = record.config.destinations.len();
    if count == 0
        || record.destination_bindings.len() != count
        || record.resolved_destinations.len() != count
    {
        return Err(recovery(
            "persistent queue destination identity list is inconsistent",
        ));
    }
    if record.cascade_source_index.is_some() && record.depends_on_id.is_none()
        || record.source_snapshot.is_none() && record.cascade_source_index.is_none()
    {
        return Err(recovery(
            "persistent queue source/dependency snapshot is incomplete",
        ));
    }
    if let Some(report) = &mut record.latest_report {
        report.invalidate_safety_decision("恢复的任务结果属于历史证据，需要重新核验。");
    }
    Ok(record)
}
fn write_record(conn: &Connection, record: &DurableQueueRecord) -> Result<(), StoreError> {
    let changed = conn.execute("UPDATE persistent_queue SET state=?2,active_attempt_id=?3,record_json=?4,updated_at=?5 WHERE id=?1",
        params![record.id, record.state.as_str(), record.active_attempt_id, serde_json::to_string(record)?, record.updated_at])?;
    if changed != 1 {
        return Err(StoreError::NotFound(record.id.clone()));
    }
    Ok(())
}
fn raw_report(conn: &Connection, attempt_id: &str) -> Result<Option<OffloadJobReport>, StoreError> {
    let raw: Option<String> = conn
        .query_row(
            "SELECT report_json FROM job_history WHERE job_id=?1",
            params![attempt_id],
            |r| r.get(0),
        )
        .optional()?;
    raw.map(|v| {
        let mut report: OffloadJobReport = serde_json::from_str(&v)?;
        report.invalidate_safety_decision("磁盘恢复的终态结果属于历史证据，需要重新核验。");
        Ok(report)
    })
    .transpose()
}
fn save_report(conn: &Connection, report: &OffloadJobReport) -> Result<(), StoreError> {
    conn.execute("INSERT OR REPLACE INTO job_history (job_id,project_name,roll_name,source_path,total_bytes,safe_to_format,finished_at,report_json) VALUES (?1,?2,?3,?4,?5,?8,?6,?7)",
        params![report.job_id, report.project_name, report.camera_and_roll, report.source_path,
            report.total_bytes as i64, report.finished_at.to_rfc3339(), serde_json::to_string(report)?,i32::from(report.can_format_source())])?;
    Ok(())
}

impl StateStore {
    pub fn enqueue_queue_jobs(
        &self,
        jobs: Vec<EnqueueQueueJob>,
    ) -> Result<Vec<DurableQueueRecord>, StoreError> {
        let mut prepared = Vec::with_capacity(jobs.len());
        let mut seen = HashSet::new();
        for job in jobs {
            if job.id.trim().is_empty() || !seen.insert(job.id.clone()) {
                return Err(conflict("queue IDs must be nonempty and unique"));
            }
            if job.depends_on_id.as_ref() == Some(&job.id) {
                return Err(conflict("a job cannot depend on itself"));
            }
            if job.cascade_source_index.is_some() && job.depends_on_id.is_none() {
                return Err(conflict("cascade source requires an upstream job"));
            }
            let mut config = job.config;
            config.source_path = absolute(&config.source_path)?;
            config.queue_entry_id = Some(job.id.clone());
            config.resume_from_job_id = None;
            config.repair_destination_indices = None;
            config.destination_bindings = None;
            config.resolved_output_subfolder =
                Some(config.resolved_output_subfolder.clone().unwrap_or_else(|| {
                    resolve_naming_template(&config.naming_template, &config.naming_context)
                }));
            let subfolder = Path::new(config.resolved_output_subfolder.as_deref().unwrap());
            if subfolder
                .components()
                .any(|c| !matches!(c, Component::Normal(_)))
            {
                return Err(recovery(
                    "resolved output subfolder must be relative and contain no traversal",
                ));
            }
            if config.destinations.is_empty() {
                return Err(recovery("at least one destination is required"));
            }
            let mut destination_bindings = Vec::new();
            for target in &mut config.destinations {
                target.base_path = absolute(&target.base_path)?;
                destination_bindings.push(capture_binding(&target.base_path)?);
            }
            // Cascades bind to the upstream's successful current output at claim time.
            let source_snapshot = if job.cascade_source_index.is_some() {
                None
            } else {
                Some(capture_source(&config)?)
            };
            let now = Utc::now().to_rfc3339();
            prepared.push(DurableQueueRecord {
                id: job.id,
                position: 0,
                state: QueueState::Queued,
                resolved_destinations: resolved_destinations(&config),
                config,
                depends_on_id: job.depends_on_id,
                cascade_source_index: job.cascade_source_index,
                ui_payload: job.ui_payload,
                source_snapshot,
                destination_bindings,
                bound_dependency_attempt_id: None,
                active_attempt_id: None,
                last_attempt_id: None,
                attempt_count: 0,
                latest_report: None,
                last_error: None,
                recovery_issues: Vec::new(),
                created_at: now.clone(),
                updated_at: now,
            });
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut position: i64 = tx.query_row(
            "SELECT COALESCE(MAX(position),0) FROM persistent_queue",
            [],
            |r| r.get(0),
        )?;
        let dependencies: HashMap<_, _> = prepared
            .iter()
            .map(|record| (record.id.clone(), record.depends_on_id.clone()))
            .collect();
        for record in &prepared {
            let mut visited = HashSet::new();
            let mut current = Some(record.id.clone());
            while let Some(id) = current {
                if !visited.insert(id.clone()) {
                    return Err(conflict("queue dependency cycle"));
                }
                current = if let Some(parent) = dependencies.get(&id) {
                    parent.clone()
                } else {
                    read_record(&tx, &id)?.depends_on_id
                };
            }
        }
        for record in &mut prepared {
            position += 1;
            record.position = position;
            tx.execute("INSERT INTO persistent_queue (id,position,state,active_attempt_id,record_json,updated_at) VALUES (?1,?2,?3,NULL,?4,?5)",
                params![record.id, record.position, record.state.as_str(), serde_json::to_string(record)?, record.updated_at])?;
        }
        tx.commit()?;
        Ok(prepared)
    }

    pub fn get_queue_job(&self, id: &str) -> Result<DurableQueueRecord, StoreError> {
        read_record(&self.conn, id)
    }

    pub fn get_queue_job_for_attempt(
        &self,
        attempt_id: &str,
    ) -> Result<Option<DurableQueueRecord>, StoreError> {
        let id: Option<String> = self
            .conn
            .query_row(
                "SELECT queue_id FROM queue_attempts WHERE attempt_id=?1",
                params![attempt_id],
                |r| r.get(0),
            )
            .optional()?;
        id.map(|id| self.get_queue_job(&id)).transpose()
    }

    pub fn list_queue_jobs(&self) -> Result<Vec<DurableQueueRecord>, StoreError> {
        let mut statement = self.conn.prepare(
            "SELECT id,record_json,state,active_attempt_id FROM persistent_queue ORDER BY position",
        )?;
        let rows = statement.query_map([], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, Option<String>>(3)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            let (id, raw, state, active) = row?;
            let mut record = decode_record(&raw, &id, &state, active.as_deref())?;
            record.recovery_issues = queue_recovery_issues(&record);
            result.push(record);
        }
        Ok(result)
    }

    pub fn claim_queue_job(
        &self,
        id: &str,
        target_indices: Option<Vec<usize>>,
    ) -> Result<ClaimedQueueJob, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let active: i64 = tx.query_row(
            "SELECT COUNT(*) FROM persistent_queue WHERE state IN ('running','cancelling')",
            [],
            |r| r.get(0),
        )?;
        if active != 0 {
            return Err(conflict("another persistent task is running or cancelling"));
        }
        let mut record = read_record(&tx, id)?;
        let target_indices =
            target_indices.or_else(|| record.config.repair_destination_indices.clone());
        if target_indices.is_some() && record.last_attempt_id.is_none() {
            return Err(conflict("targeted repair requires an earlier attempt"));
        }
        if !matches!(
            record.state,
            QueueState::Queued
                | QueueState::Interrupted
                | QueueState::Failed
                | QueueState::PartialSuccess
                | QueueState::Cancelled
        ) {
            return Err(conflict(format!(
                "task '{}' cannot be claimed from {}",
                id,
                record.state.as_str()
            )));
        }
        let mut config = record.config.clone();
        if let Some(parent_id) = &record.depends_on_id {
            let parent = read_record(&tx, parent_id)?;
            if parent.state != QueueState::Completed {
                return Err(conflict("upstream task is not completed"));
            }
            let parent_attempt = parent
                .last_attempt_id
                .as_ref()
                .ok_or_else(|| recovery("upstream completion has no attempt identity"))?;
            let report = parent
                .latest_report
                .as_ref()
                .ok_or_else(|| recovery("upstream completion has no report"))?;
            if report.job_id != *parent_attempt || report.outcome != TransferOutcome::Completed {
                return Err(recovery(
                    "upstream report does not match its latest completed attempt",
                ));
            }
            if let Some(index) = record.cascade_source_index {
                if record
                    .bound_dependency_attempt_id
                    .as_ref()
                    .is_some_and(|old| old != parent_attempt)
                {
                    return Err(recovery("upstream attempt changed; enqueue a fresh cascade instead of reusing an earlier source snapshot"));
                }
                let target = report
                    .destinations
                    .get(index)
                    .ok_or_else(|| recovery("upstream destination index is invalid"))?;
                if target.outcome != TransferOutcome::Completed
                    || target.verification_status != VerificationStatus::ReadbackVerified
                {
                    return Err(recovery(
                        "upstream selected destination has no current completed read-back evidence",
                    ));
                }
                let parent_target = parent
                    .config
                    .destinations
                    .get(index)
                    .ok_or_else(|| recovery("upstream saved destination is missing"))?;
                let parent_binding = parent
                    .destination_bindings
                    .get(index)
                    .ok_or_else(|| recovery("upstream destination identity is missing"))?;
                verify_binding(parent_binding, &parent_target.base_path)?;
                let resolved = parent
                    .resolved_destinations
                    .get(index)
                    .ok_or_else(|| recovery("upstream resolved destination is missing"))?;
                config.source_path = PathBuf::from(&resolved.resolved_path);
                config.cascade_source_records = Some(report.files.clone());
                if record.source_snapshot.is_none() {
                    record.source_snapshot = Some(capture_source(&config)?);
                    record.bound_dependency_attempt_id = Some(parent_attempt.clone());
                    record.config.source_path = config.source_path.clone();
                    record.config.cascade_source_records = config.cascade_source_records.clone();
                }
            }
        }
        verify_source(
            record
                .source_snapshot
                .as_ref()
                .ok_or_else(|| recovery("source snapshot is not bound"))?,
            &config,
        )?;
        let indices =
            validated_target_indices(target_indices.as_deref(), config.destinations.len())?;
        let attempt_id = Uuid::new_v4().to_string();
        config.job_id = attempt_id.clone();
        config.queue_entry_id = Some(record.id.clone());
        config.destination_bindings = Some(record.destination_bindings.clone());
        config.resume_from_job_id = record.last_attempt_id.clone();
        config.repair_destination_indices = target_indices.clone();
        record.config.repair_destination_indices = target_indices;
        config.force_reverify = record.attempt_count > 0;
        record.state = QueueState::Running;
        record.active_attempt_id = Some(attempt_id.clone());
        record.attempt_count += 1;
        record.last_error = None;
        record.recovery_issues.clear();
        record.updated_at = Utc::now().to_rfc3339();
        tx.execute("INSERT INTO queue_attempts (attempt_id,queue_id,sequence,state,config_json,started_at) VALUES (?1,?2,?3,'running',?4,?5)",
            params![attempt_id, record.id, record.attempt_count, serde_json::to_string(&config)?, record.updated_at])?;
        write_record(&tx, &record)?;
        tx.commit()?;
        Ok(ClaimedQueueJob {
            record,
            attempt_id,
            config,
            target_indices: indices,
        })
    }

    /// Called by the worker boundary after frontend claim, never by frontend-supplied state writes.
    pub fn validate_claimed_config(
        &self,
        config: &OffloadJobConfig,
    ) -> Result<DurableQueueRecord, StoreError> {
        let id = config
            .queue_entry_id
            .as_deref()
            .ok_or_else(|| conflict("execution requires a persistent queue claim"))?;
        let record = read_record(&self.conn, id)?;
        if record.state != QueueState::Running
            || record.active_attempt_id.as_deref() != Some(&config.job_id)
        {
            return Err(conflict("execution claim is no longer active"));
        }
        let saved: String = self.conn.query_row("SELECT config_json FROM queue_attempts WHERE attempt_id=?1 AND queue_id=?2 AND state='running'", params![config.job_id, id], |r| r.get(0))?;
        if serde_json::from_str::<Value>(&saved)? != serde_json::to_value(config)? {
            return Err(conflict(
                "execution config differs from the persistent claimed snapshot",
            ));
        }
        verify_source(
            record
                .source_snapshot
                .as_ref()
                .ok_or_else(|| recovery("source snapshot missing"))?,
            config,
        )?;
        Ok(record)
    }

    pub fn request_queue_cancel(
        &self,
        id: &str,
        attempt_id: &str,
    ) -> Result<DurableQueueRecord, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut record = read_record(&tx, id)?;
        if !record.state.is_active() || record.active_attempt_id.as_deref() != Some(attempt_id) {
            return Err(conflict("cancel does not match an active attempt"));
        }
        record.state = QueueState::Cancelling;
        record.updated_at = Utc::now().to_rfc3339();
        tx.execute(
            "UPDATE queue_attempts SET state='cancelling' WHERE attempt_id=?1 AND state='running'",
            params![attempt_id],
        )?;
        write_record(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn finish_queue_attempt(
        &self,
        id: &str,
        attempt_id: &str,
        state: QueueState,
        report: Option<&OffloadJobReport>,
        error: Option<&str>,
    ) -> Result<DurableQueueRecord, StoreError> {
        if !state.is_terminal() || state == QueueState::Abandoned {
            return Err(conflict(
                "attempt completion requires an execution terminal state",
            ));
        }
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut record = read_record(&tx, id)?;
        if !record.state.is_active() || record.active_attempt_id.as_deref() != Some(attempt_id) {
            return Err(conflict(
                "completion does not match the current active attempt",
            ));
        }
        let mut state = state;
        let mut error = error;
        let owned_report;
        let report = if let Some(report) = report {
            report
        } else {
            // Cancellation or panic fallback must not overwrite a worker-confirmed
            // terminal result whose queue transition failed after report persistence.
            owned_report = if let Some(known) = raw_report(&tx, attempt_id)?
                .filter(|report| QueueState::from_outcome(report.outcome).is_some())
            {
                state = QueueState::from_outcome(known.outcome).unwrap();
                error = None;
                known
            } else {
                build_interrupted_report(&tx, &record, attempt_id, state, error)?
            };
            &owned_report
        };
        if report.job_id != attempt_id || QueueState::from_outcome(report.outcome) != Some(state) {
            return Err(conflict(
                "terminal report and attempt identity/outcome disagree",
            ));
        }
        save_report(&tx, report)?;
        finish_record(&tx, &mut record, attempt_id, state, report, error)?;
        tx.commit()?;
        Ok(record)
    }

    /// Must be called once by the application after acquiring its process-exclusive lock.
    /// Opening/listing a store never changes task state, and this never starts a worker.
    pub fn mark_startup_interrupted(&self) -> Result<Vec<DurableQueueRecord>, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let ids = {
            let mut statement = tx.prepare("SELECT id FROM persistent_queue WHERE state IN ('running','cancelling') ORDER BY position")?;
            let rows = statement.query_map([], |r| r.get::<_, String>(0))?;
            rows.collect::<Result<Vec<_>, _>>()?
        };
        let mut changed = Vec::new();
        for id in ids {
            let mut record = read_record(&tx, &id)?;
            let attempt_id = record
                .active_attempt_id
                .clone()
                .ok_or_else(|| recovery("active task has no attempt identity"))?;
            // A worker-confirmed terminal result wins over a stale cancellation request.
            let known = raw_report(&tx, &attempt_id)?;
            let known = known.filter(|r| QueueState::from_outcome(r.outcome).is_some());
            let report = if let Some(report) = known {
                report
            } else {
                build_interrupted_report(&tx, &record, &attempt_id, QueueState::Interrupted, Some("Application stopped before this attempt confirmed a terminal result; explicit recovery is required."))?
            };
            let state = QueueState::from_outcome(report.outcome).unwrap_or(QueueState::Interrupted);
            let error = (state == QueueState::Interrupted).then_some(
                "Previous process stopped; historical verification must be checked again.",
            );
            save_report(&tx, &report)?;
            finish_record(&tx, &mut record, &attempt_id, state, &report, error)?;
            changed.push(record);
        }
        tx.commit()?;
        Ok(changed)
    }

    /// Persist the user's recovery enqueue decision before dispatch. This never
    /// creates an attempt or accesses a source/target device.
    pub fn requeue_queue_job(
        &self,
        id: &str,
        target_indices: Option<Vec<usize>>,
    ) -> Result<DurableQueueRecord, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut record = read_record(&tx, id)?;
        if !matches!(
            record.state,
            QueueState::Failed
                | QueueState::PartialSuccess
                | QueueState::Cancelled
                | QueueState::Interrupted
        ) {
            return Err(conflict(
                "only recoverable terminal tasks can be enqueued again",
            ));
        }
        if record.last_attempt_id.is_none() {
            return Err(recovery("recovery task has no previous attempt"));
        }
        validated_target_indices(target_indices.as_deref(), record.config.destinations.len())?;
        record.state = QueueState::Queued;
        record.config.repair_destination_indices = target_indices;
        record.updated_at = Utc::now().to_rfc3339();
        write_record(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn abandon_queue_job(&self, id: &str) -> Result<DurableQueueRecord, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut record = read_record(&tx, id)?;
        if record.state.is_active() {
            return Err(conflict(
                "active work must be cancelled and acknowledged before abandoning recovery",
            ));
        }
        record.state = QueueState::Abandoned;
        record.updated_at = Utc::now().to_rfc3339();
        write_record(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn relocate_queue_job(
        &self,
        id: &str,
        source_path: Option<PathBuf>,
        destination_paths: Option<Vec<Option<PathBuf>>>,
    ) -> Result<DurableQueueRecord, StoreError> {
        let tx = Transaction::new_unchecked(&self.conn, TransactionBehavior::Immediate)?;
        let mut record = read_record(&tx, id)?;
        if record.state.is_active() || record.state == QueueState::Abandoned {
            return Err(conflict("active/abandoned task cannot be relocated"));
        }
        if let Some(path) = source_path {
            if record.cascade_source_index.is_some() {
                return Err(recovery("cascade source follows its upstream task; relocate the upstream destination instead"));
            }
            let mut candidate = record.config.clone();
            candidate.source_path = absolute(&path)?;
            verify_source(
                record
                    .source_snapshot
                    .as_ref()
                    .ok_or_else(|| recovery("source snapshot missing"))?,
                &candidate,
            )?;
            record.source_snapshot.as_mut().unwrap().root =
                capture_binding(&candidate.source_path)?;
            record.config.source_path = candidate.source_path;
        }
        if let Some(paths) = destination_paths {
            if paths.len() != record.config.destinations.len() {
                return Err(conflict("relocation must preserve destination indices"));
            }
            for (index, candidate) in paths.into_iter().enumerate() {
                if let Some(path) = candidate {
                    let path = absolute(&path)?;
                    verify_binding(&record.destination_bindings[index], &path)?;
                    record.destination_bindings[index] = capture_binding(&path)?;
                    record.config.destinations[index].base_path = path;
                }
            }
        }
        record.resolved_destinations = resolved_destinations(&record.config);
        record.updated_at = Utc::now().to_rfc3339();
        record.recovery_issues = queue_recovery_issues(&record);
        write_record(&tx, &record)?;
        tx.commit()?;
        Ok(record)
    }

    pub fn list_queue_attempts(&self, id: &str) -> Result<Vec<QueueAttempt>, StoreError> {
        read_record(&self.conn, id)?;
        let mut statement = self.conn.prepare("SELECT attempt_id,sequence,state,config_json,started_at,finished_at,error,report_json FROM queue_attempts WHERE queue_id=?1 ORDER BY sequence")?;
        let rows = statement.query_map(params![id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, u32>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
                r.get::<_, String>(4)?,
                r.get::<_, Option<String>>(5)?,
                r.get::<_, Option<String>>(6)?,
                r.get::<_, Option<String>>(7)?,
            ))
        })?;
        let mut result = Vec::new();
        for row in rows {
            let (attempt_id, sequence, state, config, started_at, finished_at, error, report) =
                row?;
            result.push(QueueAttempt {
                attempt_id,
                queue_id: id.to_string(),
                sequence,
                state: serde_json::from_value(Value::String(state))?,
                config: serde_json::from_str(&config)?,
                started_at,
                finished_at,
                error,
                report: report
                    .map(|r| -> Result<OffloadJobReport, StoreError> {
                        let mut report: OffloadJobReport = serde_json::from_str(&r)?;
                        report.invalidate_safety_decision("历史尝试仅供审计，需要重新核验。");
                        Ok(report)
                    })
                    .transpose()?,
            });
        }
        Ok(result)
    }

    pub fn get_attempt_report(
        &self,
        attempt_id: &str,
    ) -> Result<Option<OffloadJobReport>, StoreError> {
        let raw: Option<Option<String>> = self
            .conn
            .query_row(
                "SELECT report_json FROM queue_attempts WHERE attempt_id=?1",
                params![attempt_id],
                |r| r.get(0),
            )
            .optional()?;
        match raw.flatten() {
            Some(raw) => Ok(Some(serde_json::from_str(&raw)?)),
            None => self.get_job_report(attempt_id),
        }
    }
}

fn finish_record(
    conn: &Connection,
    record: &mut DurableQueueRecord,
    attempt_id: &str,
    state: QueueState,
    report: &OffloadJobReport,
    error: Option<&str>,
) -> Result<(), StoreError> {
    let now = Utc::now().to_rfc3339();
    let changed = conn.execute("UPDATE queue_attempts SET state=?2,finished_at=?3,error=?4,report_json=?5 WHERE attempt_id=?1 AND state IN ('running','cancelling')",
        params![attempt_id, state.as_str(), now, error, serde_json::to_string(report)?])?;
    if changed != 1 {
        return Err(conflict("attempt already finished or does not exist"));
    }
    record.state = state;
    record.active_attempt_id = None;
    record.last_attempt_id = Some(attempt_id.to_string());
    record.latest_report = Some(report.clone());
    record.last_error = error.map(str::to_string);
    record.updated_at = now;
    // Keep the first observed payload baseline through failures in later attempts.
    // A later report must never replace a known original digest with changed content.
    if let Some(snapshot) = &mut record.source_snapshot {
        for source in &mut snapshot.files {
            if source.hashes.is_empty() {
                if let Some(observed) = report.files.iter().find(|file| {
                    path_key(&file.rel_path) == path_key(&source.rel_path)
                        && file
                            .destinations
                            .iter()
                            .any(|target| target.outcome == TransferOutcome::Completed)
                }) {
                    source.hashes = observed.hashes.clone();
                }
            }
        }
    }
    for (index, target) in record.config.destinations.iter().enumerate() {
        // Refine a formerly missing output root after it was created on the same device.
        if verify_binding(&record.destination_bindings[index], &target.base_path).is_ok() {
            if let Ok(binding) = capture_binding(&target.base_path) {
                record.destination_bindings[index] = binding;
            }
        }
    }
    write_record(conn, record)
}

fn queue_recovery_issues(record: &DurableQueueRecord) -> Vec<String> {
    let mut issues = Vec::new();
    if let Some(snapshot) = &record.source_snapshot {
        if let Err(error) = verify_binding(&snapshot.root, &record.config.source_path) {
            issues.push(error.to_string());
        }
    } else if record.cascade_source_index.is_some() {
        issues.push(
            "Cascade source will bind only after the upstream attempt completes.".to_string(),
        );
    }
    for (index, binding) in record.destination_bindings.iter().enumerate() {
        if let Err(error) = verify_binding(binding, &record.config.destinations[index].base_path) {
            issues.push(format!("Target {}: {error}", index + 1));
        }
    }
    issues
}

fn build_interrupted_report(
    conn: &Connection,
    record: &DurableQueueRecord,
    attempt_id: &str,
    state: QueueState,
    error: Option<&str>,
) -> Result<OffloadJobReport, StoreError> {
    let started_at: String = conn.query_row(
        "SELECT started_at FROM queue_attempts WHERE attempt_id=?1",
        params![attempt_id],
        |r| r.get(0),
    )?;
    let started_at = DateTime::parse_from_rfc3339(&started_at)
        .map_err(|e| recovery(e.to_string()))?
        .with_timezone(&Utc);
    let stopped_stage = match state {
        QueueState::Cancelled => "cancelled",
        QueueState::Failed => "failed",
        _ => "interrupted",
    };
    let delivery_status = if record.config.generate_asc_mhl
        || record.config.export_html_report
        || record.config.export_csv_report
    {
        DeliveryStatus::Pending
    } else {
        DeliveryStatus::NotRequested
    };
    let mut evidence_map: HashMap<(String, String), FileDestinationEvidence> = HashMap::new();
    {
        let mut statement = conn.prepare("SELECT rel_path,dest_root,evidence_json FROM file_verification_evidence WHERE job_id=?1 ORDER BY attempt")?;
        let rows = statement.query_map(params![attempt_id], |r| {
            Ok((
                r.get::<_, String>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
            ))
        })?;
        for row in rows {
            let (relative, destination, value) = row?;
            evidence_map.insert(
                (path_key(&relative), path_key(&destination)),
                serde_json::from_str(&value)?,
            );
        }
    }
    let mut files = Vec::new();
    for source in record
        .source_snapshot
        .as_ref()
        .map(|s| s.files.as_slice())
        .unwrap_or_default()
    {
        let mut hashes = source.hashes.clone();
        let mut evidence = Vec::new();
        for (index, destination) in record.resolved_destinations.iter().enumerate() {
            let key = (
                path_key(&source.rel_path),
                path_key(&destination.resolved_path),
            );
            let mut item = evidence_map
                .remove(&key)
                .or_else(|| record.latest_report.as_ref().and_then(|report| report.files.iter().find(|file| path_key(&file.rel_path) == path_key(&source.rel_path)))
                    .and_then(|file| file.destinations.get(index)).filter(|old| !old.hashes.is_empty() || old.verified_at.is_some()).cloned().map(|mut old| {
                        old.outcome = TransferOutcome::Pending;
                        old.verification_status = VerificationStatus::HistoricalUnverified;
                        old.error_stage = Some("historical_not_rechecked".into());
                        old.error = Some("Previous evidence is retained; this attempt did not recheck this destination file.".into());
                        old
                    }))
                .unwrap_or_else(|| FileDestinationEvidence {
                    outcome: TransferOutcome::Pending,
                    destination_path: Path::new(&destination.resolved_path)
                        .join(&source.rel_path)
                        .to_string_lossy()
                        .to_string(),
                    verification_status: VerificationStatus::NotVerified,
                    verification_method: "not_completed".into(),
                    cache_method: "not_attempted".into(),
                    source_identity: Some(source.identity.clone()),
                    source_scope: Some(record.config.source_path.to_string_lossy().to_string()),
                    job_id: attempt_id.to_string(),
                    error_stage: Some(stopped_stage.into()),
                    error: Some(
                        "No completion evidence was persisted for this destination file.".into(),
                    ),
                    ..FileDestinationEvidence::default()
                });
            if item.outcome == TransferOutcome::Completed {
                item.verification_status = VerificationStatus::HistoricalUnverified;
                if hashes.is_empty() {
                    hashes = item.hashes.clone();
                }
            }
            evidence.push(item);
        }
        let complete = evidence
            .iter()
            .filter(|e| e.outcome == TransferOutcome::Completed)
            .count();
        let failed = evidence
            .iter()
            .any(|item| item.outcome == TransferOutcome::Failed);
        let historical = evidence
            .iter()
            .any(|item| item.verification_status == VerificationStatus::HistoricalUnverified);
        files.push(FileTransferRecord {
            outcome: if complete == evidence.len() && complete > 0 {
                TransferOutcome::Completed
            } else if complete > 0 {
                TransferOutcome::PartialSuccess
            } else if failed {
                TransferOutcome::Failed
            } else {
                TransferOutcome::Pending
            },
            rel_path: source.rel_path.clone(),
            size_bytes: source.size_bytes,
            hashes,
            retries: 0,
            verified: false,
            error: (complete < evidence.len())
                .then(|| format!("Attempt {stopped_stage} before all destinations completed.")),
            verification_status: if complete > 0 || historical {
                VerificationStatus::HistoricalUnverified
            } else if failed {
                VerificationStatus::Failed
            } else {
                VerificationStatus::NotVerified
            },
            destinations: evidence,
        });
    }
    let destinations = record
        .resolved_destinations
        .iter()
        .enumerate()
        .map(|(index, destination)| {
            let complete = files
                .iter()
                .filter(|f| f.destinations[index].outcome == TransferOutcome::Completed)
                .count();
            let failed = files
                .iter()
                .any(|file| file.destinations[index].outcome == TransferOutcome::Failed);
            let historical = files.iter().any(|file| {
                file.destinations[index].verification_status
                    == VerificationStatus::HistoricalUnverified
            });
            let verification_status = if complete > 0 || historical {
                VerificationStatus::HistoricalUnverified
            } else if failed {
                VerificationStatus::Failed
            } else {
                VerificationStatus::NotVerified
            };
            DestinationSummary {
                outcome: if complete == files.len() && complete > 0 {
                    TransferOutcome::Completed
                } else if complete > 0 {
                    TransferOutcome::PartialSuccess
                } else if failed {
                    TransferOutcome::Failed
                } else {
                    TransferOutcome::Pending
                },
                error: (complete < files.len())
                    .then(|| format!("Attempt {stopped_stage} before all files completed.")),
                delivery_status,
                delivery_errors: Vec::new(),
                label: destination.label.clone(),
                resolved_path: destination.resolved_path.clone(),
                mhl_manifest_path: None,
                html_report_path: None,
                cache_bypassed: false,
                status: verification_status.as_str().into(),
                verification_status,
            }
        })
        .collect();
    let finished_at = Utc::now();
    let outcome = match state {
        QueueState::Cancelled => TransferOutcome::Cancelled,
        QueueState::Failed => TransferOutcome::Failed,
        _ => TransferOutcome::Interrupted,
    };
    let verification_status = if files.iter().any(|file| {
        file.verification_status == VerificationStatus::HistoricalUnverified || {
            file.destinations
                .iter()
                .any(|item| item.outcome == TransferOutcome::Completed)
        }
    }) {
        VerificationStatus::HistoricalUnverified
    } else if files
        .iter()
        .any(|file| file.verification_status == VerificationStatus::Failed)
    {
        VerificationStatus::Failed
    } else {
        VerificationStatus::NotVerified
    };
    Ok(OffloadJobReport {
        performance: None,
        outcome, errors: error.into_iter().map(str::to_string).collect(), delivery_status, delivery_errors: Vec::new(),
        job_id: attempt_id.to_string(), project_name: record.config.naming_context.project.clone(), camera_and_roll: format!("{}_{}", record.config.naming_context.cam, record.config.naming_context.roll),
        operator_name: record.config.operator_name.clone(), detected_camera_format: None, source_path: record.config.source_path.to_string_lossy().to_string(),
        verify_mode: record.config.verify_mode.label().into(), algorithms: record.config.algorithms.clone(), started_at, finished_at,
        duration_secs: (finished_at - started_at).num_milliseconds().max(0) as f64 / 1000.0, total_files: files.len(), total_bytes: files.iter().map(|f| f.size_bytes).sum(),
        average_speed_mbps: 0.0, safe_to_format: false, verification_status,source_scope_evidence:None,safety_decision:None,
        safe_format_reasons: vec!["Recovered evidence is historical; explicitly resume to recheck the original source and destination contents.".into()], destinations, files,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{store::PendingCheckpoint, DestinationSpec};
    use koalacopy_hash::HashAlgorithm;
    use std::fs;

    struct Fixture {
        root: tempfile::TempDir,
        db: PathBuf,
        config: OffloadJobConfig,
    }
    impl Fixture {
        fn new(target_count: usize) -> Self {
            let root = tempfile::tempdir().unwrap();
            let source = root.path().join("card");
            fs::create_dir(&source).unwrap();
            fs::write(source.join("clip.bin"), b"original camera bytes").unwrap();
            let destinations = (0..target_count)
                .map(|index| {
                    let base_path = root.path().join(format!("drive-{index}"));
                    fs::create_dir(&base_path).unwrap();
                    DestinationSpec {
                        label: format!("Drive {index}"),
                        base_path,
                    }
                })
                .collect();
            let db = root.path().join("state.db");
            let config = OffloadJobConfig {
                source_path: source,
                destinations,
                naming_template: "{date}/camera-{seq}".into(),
                ..OffloadJobConfig::default()
            };
            Self { root, db, config }
        }
        fn job(&self, id: &str) -> EnqueueQueueJob {
            EnqueueQueueJob {
                id: id.into(),
                config: self.config.clone(),
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::json!({"sourceLabel":"A001", "webhookUrl":null}),
            }
        }
        fn store(&self) -> StateStore {
            StateStore::open(&self.db).unwrap()
        }
    }

    fn persist_success_evidence(
        store: &StateStore,
        claim: &ClaimedQueueJob,
        target: usize,
    ) -> FileDestinationEvidence {
        let source = &claim.record.source_snapshot.as_ref().unwrap().files[0];
        let hashes = [(HashAlgorithm::Xxh3, "ac98f23b".into())]
            .into_iter()
            .collect();
        let evidence = FileDestinationEvidence {
            outcome: TransferOutcome::Completed,
            destination_path: Path::new(&claim.record.resolved_destinations[target].resolved_path)
                .join(&source.rel_path)
                .to_string_lossy()
                .to_string(),
            verification_status: VerificationStatus::ReadbackVerified,
            verification_method: "destination_readback".into(),
            cache_bypassed: true,
            cache_method: "test_direct".into(),
            hashes,
            verified_at: Some(Utc::now()),
            attempt: 1,
            source_identity: Some(source.identity.clone()),
            source_scope: Some(claim.config.source_path.to_string_lossy().to_string()),
            destination_identity: Some("test destination identity".into()),
            job_id: claim.attempt_id.clone(),
            ..Default::default()
        };
        store
            .record_file_evidence(
                &claim.config.source_path.to_string_lossy(),
                &PendingCheckpoint {
                    dest_root: claim.record.resolved_destinations[target]
                        .resolved_path
                        .clone(),
                    rel_path: source.rel_path.clone(),
                    size_bytes: source.size_bytes,
                    mtime_secs: source.mtime_unix_secs,
                    hashes: evidence.hashes.clone(),
                },
                &evidence,
            )
            .unwrap();
        evidence
    }

    fn completed_report(store: &StateStore, claim: &ClaimedQueueJob) -> OffloadJobReport {
        let mut report = build_interrupted_report(
            &store.conn,
            &claim.record,
            &claim.attempt_id,
            QueueState::Interrupted,
            None,
        )
        .unwrap();
        report.outcome = TransferOutcome::Completed;
        report.verification_status = VerificationStatus::ReadbackVerified;
        for file in &mut report.files {
            file.outcome = TransferOutcome::Completed;
            file.error = None;
            file.hashes = [(HashAlgorithm::Xxh3, "ac98f23b".into())]
                .into_iter()
                .collect();
            file.verification_status = VerificationStatus::ReadbackVerified;
            for evidence in &mut file.destinations {
                evidence.outcome = TransferOutcome::Completed;
                evidence.error = None;
                evidence.verification_status = VerificationStatus::ReadbackVerified;
            }
        }
        for target in &mut report.destinations {
            target.outcome = TransferOutcome::Completed;
            target.error = None;
            target.verification_status = VerificationStatus::ReadbackVerified;
        }
        report
    }

    #[test]
    fn enqueued_order_dependencies_ui_and_output_path_survive_reopen_without_starting() {
        let fixture = Fixture::new(1);
        let mut dependent = fixture.job("second");
        dependent.depends_on_id = Some("first".into());
        let expected = resolve_naming_template(
            &fixture.config.naming_template,
            &fixture.config.naming_context,
        );
        fixture
            .store()
            .enqueue_queue_jobs(vec![fixture.job("first"), dependent])
            .unwrap();
        let store = fixture.store();
        let records = store.list_queue_jobs().unwrap();
        assert_eq!(
            records.iter().map(|r| r.id.as_str()).collect::<Vec<_>>(),
            vec!["first", "second"]
        );
        assert!(records
            .iter()
            .all(|r| r.state == QueueState::Queued && r.attempt_count == 0));
        assert_eq!(records[1].depends_on_id.as_deref(), Some("first"));
        assert_eq!(
            records[0].config.resolved_output_subfolder.as_deref(),
            Some(expected.as_str())
        );
        assert_eq!(records[0].ui_payload["sourceLabel"], "A001");
        assert!(store.claim_queue_job("second", None).is_err());
        assert_eq!(
            store.list_queue_jobs().unwrap()[0].state,
            QueueState::Queued
        );
    }

    #[test]
    fn concurrent_connections_claim_only_one_attempt_and_config_cannot_be_changed() {
        let fixture = Fixture::new(1);
        fixture
            .store()
            .enqueue_queue_jobs(vec![fixture.job("one"), fixture.job("two")])
            .unwrap();
        let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));
        let handles = (0..2)
            .map(|_| {
                let db = fixture.db.clone();
                let barrier = barrier.clone();
                std::thread::spawn(move || {
                    let store = StateStore::open(&db).unwrap();
                    barrier.wait();
                    store.claim_queue_job("one", None)
                })
            })
            .collect::<Vec<_>>();
        let results = handles
            .into_iter()
            .map(|h| h.join().unwrap())
            .collect::<Vec<_>>();
        assert_eq!(results.iter().filter(|r| r.is_ok()).count(), 1);
        let claim = results.into_iter().find_map(Result::ok).unwrap();
        let store = fixture.store();
        assert!(store.claim_queue_job("two", None).is_err());
        assert!(store.validate_claimed_config(&claim.config).is_ok());
        let mut changed = claim.config.clone();
        changed.destinations[0].base_path = fixture.root.path().join("different");
        assert!(store.validate_claimed_config(&changed).is_err());
        assert_eq!(store.list_queue_attempts("one").unwrap().len(), 1);
    }

    #[test]
    fn interrupted_report_keeps_each_destination_evidence_and_retry_appends_history() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let claim = store.claim_queue_job("one", None).unwrap();
        let evidence = persist_success_evidence(&store, &claim, 0);
        drop(store);
        let store = fixture.store();
        assert_eq!(
            store.list_queue_jobs().unwrap()[0].state,
            QueueState::Running
        );
        let restored = store.mark_startup_interrupted().unwrap();
        assert_eq!(restored[0].state, QueueState::Interrupted);
        let report = store
            .get_attempt_report(&claim.attempt_id)
            .unwrap()
            .unwrap();
        assert_eq!(report.outcome, TransferOutcome::Interrupted);
        assert_eq!(
            report.files[0].destinations[0].outcome,
            TransferOutcome::Completed
        );
        assert_eq!(
            report.files[0].destinations[0].verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert_eq!(report.files[0].destinations[0].hashes, evidence.hashes);
        assert_eq!(
            report.files[0].destinations[0].verified_at,
            evidence.verified_at
        );
        assert_eq!(
            report.files[0].destinations[1].outcome,
            TransferOutcome::Pending
        );
        assert_eq!(
            report.files[0].destinations[1].error_stage.as_deref(),
            Some("interrupted")
        );
        assert!(!report.can_format_source());
        assert!(store.mark_startup_interrupted().unwrap().is_empty());
        let retry = store.claim_queue_job("one", Some(vec![1])).unwrap();
        assert_ne!(retry.attempt_id, claim.attempt_id);
        assert_eq!(
            retry.config.resume_from_job_id.as_deref(),
            Some(claim.attempt_id.as_str())
        );
        assert_eq!(retry.config.repair_destination_indices, Some(vec![1]));
        assert_eq!(
            retry.config.resolved_output_subfolder,
            claim.config.resolved_output_subfolder
        );
        let attempts = store.list_queue_attempts("one").unwrap();
        assert_eq!(attempts.len(), 2);
        assert!(attempts[0].report.is_some());
        assert!(attempts[1].report.is_none());
        assert_eq!(
            store
                .get_queue_job_for_attempt(&claim.attempt_id)
                .unwrap()
                .unwrap()
                .id,
            "one"
        );
    }

    #[test]
    fn cancellation_is_distinct_from_abandonment_and_confirmed_terminal_wins_restart_race() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store
            .enqueue_queue_jobs(vec![fixture.job("cancel"), fixture.job("race")])
            .unwrap();
        let claim = store.claim_queue_job("cancel", None).unwrap();
        assert!(store.abandon_queue_job("cancel").is_err());
        store
            .request_queue_cancel("cancel", &claim.attempt_id)
            .unwrap();
        let record = store
            .finish_queue_attempt(
                "cancel",
                &claim.attempt_id,
                QueueState::Cancelled,
                None,
                Some("User cancelled before worker start"),
            )
            .unwrap();
        assert_eq!(
            record.latest_report.unwrap().outcome,
            TransferOutcome::Cancelled
        );
        assert_eq!(
            store.abandon_queue_job("cancel").unwrap().state,
            QueueState::Abandoned
        );
        assert!(store.claim_queue_job("cancel", None).is_err());
        let claim = store.claim_queue_job("race", None).unwrap();
        store
            .request_queue_cancel("race", &claim.attempt_id)
            .unwrap();
        let report = completed_report(&store, &claim);
        store.record_job_report(&report).unwrap();
        assert_eq!(
            store.mark_startup_interrupted().unwrap()[0].state,
            QueueState::Completed
        );
        assert_eq!(
            store
                .get_attempt_report(&claim.attempt_id)
                .unwrap()
                .unwrap()
                .outcome,
            TransferOutcome::Completed
        );
    }

    #[test]
    fn source_inventory_and_file_replacement_are_rejected_before_claim() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let source = fixture.config.source_path.join("clip.bin");
        let old_metadata = fs::metadata(&source).unwrap();
        fs::rename(&source, fixture.root.path().join("saved-original")).unwrap();
        fs::write(&source, b"original camera bytes").unwrap();
        fs::File::options()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(old_metadata.modified().unwrap())
            .unwrap();
        assert!(store
            .claim_queue_job("one", None)
            .unwrap_err()
            .to_string()
            .contains("identity"));
        fs::remove_file(&source).unwrap();
        fs::rename(fixture.root.path().join("saved-original"), &source).unwrap();
        fs::write(fixture.config.source_path.join("new.bin"), b"new").unwrap();
        assert!(store
            .claim_queue_job("one", None)
            .unwrap_err()
            .to_string()
            .contains("inventory"));
        assert!(store.list_queue_attempts("one").unwrap().is_empty());
    }

    #[test]
    fn relocating_original_folders_preserves_suffix_and_rejects_replacement_device() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let old_suffix = store
            .get_queue_job("one")
            .unwrap()
            .config
            .resolved_output_subfolder;
        let moved_source = fixture.root.path().join("moved-card");
        fs::rename(&fixture.config.source_path, &moved_source).unwrap();
        let moved_target = fixture.root.path().join("moved-drive");
        fs::rename(&fixture.config.destinations[0].base_path, &moved_target).unwrap();
        fs::create_dir(&fixture.config.destinations[0].base_path).unwrap();
        let saved = store.get_queue_job("one").unwrap();
        assert!(validate_destination_binding(
            &saved.destination_bindings[0],
            &fixture.config.destinations[0].base_path
        )
        .is_err());
        assert!(store
            .relocate_queue_job(
                "one",
                None,
                Some(vec![Some(fixture.config.destinations[0].base_path.clone())])
            )
            .is_err());
        let relocated = store
            .relocate_queue_job(
                "one",
                Some(moved_source.clone()),
                Some(vec![Some(moved_target.clone())]),
            )
            .unwrap();
        assert_eq!(relocated.config.source_path, moved_source);
        assert_eq!(relocated.config.resolved_output_subfolder, old_suffix);
        assert!(
            Path::new(&relocated.resolved_destinations[0].resolved_path).starts_with(&moved_target)
        );
        assert!(store.claim_queue_job("one", None).is_ok());
    }

    #[test]
    fn unavailable_target_does_not_block_claim_but_keeps_identity_for_engine_isolation() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        fs::rename(
            &fixture.config.destinations[1].base_path,
            fixture.root.path().join("offline-drive"),
        )
        .unwrap();
        let claim = store.claim_queue_job("one", None).unwrap();
        assert!(store.validate_claimed_config(&claim.config).is_ok());
        let bindings = claim.config.destination_bindings.as_ref().unwrap();
        assert!(validate_destination_binding(
            &bindings[0],
            &claim.config.destinations[0].base_path
        )
        .is_ok());
        assert!(validate_destination_binding(
            &bindings[1],
            &claim.config.destinations[1].base_path
        )
        .is_err());
    }

    #[test]
    fn cascades_enqueue_missing_source_then_bind_only_original_completed_upstream_target() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        let mut child = fixture.job("child");
        child.depends_on_id = Some("parent".into());
        child.cascade_source_index = Some(0);
        child.config.source_path = fixture.root.path().join("not-created-yet");
        store
            .enqueue_queue_jobs(vec![fixture.job("parent"), child])
            .unwrap();
        assert!(store
            .get_queue_job("child")
            .unwrap()
            .source_snapshot
            .is_none());
        assert!(store.claim_queue_job("child", None).is_err());
        let parent = store.claim_queue_job("parent", None).unwrap();
        let output = PathBuf::from(&parent.record.resolved_destinations[0].resolved_path);
        fs::create_dir_all(&output).unwrap();
        fs::copy(
            fixture.config.source_path.join("clip.bin"),
            output.join("clip.bin"),
        )
        .unwrap();
        let report = completed_report(&store, &parent);
        store
            .finish_queue_attempt(
                "parent",
                &parent.attempt_id,
                QueueState::Completed,
                Some(&report),
                None,
            )
            .unwrap();
        let old = fixture.config.destinations[0].base_path.clone();
        let moved = fixture.root.path().join("moved-original");
        fs::rename(&old, &moved).unwrap();
        fs::create_dir(&old).unwrap();
        assert!(store.claim_queue_job("child", None).is_err());
        store
            .relocate_queue_job("parent", None, Some(vec![Some(moved.clone())]))
            .unwrap();
        let child = store.claim_queue_job("child", None).unwrap();
        assert!(child.config.source_path.starts_with(&moved));
        assert_eq!(
            child.record.bound_dependency_attempt_id.as_deref(),
            Some(parent.attempt_id.as_str())
        );
        assert_eq!(child.record.source_snapshot.unwrap().files.len(), 1);
    }

    #[test]
    fn malformed_persistent_queue_and_unavailable_database_fail_explicitly() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        store
            .conn
            .execute(
                "UPDATE persistent_queue SET record_json='broken json' WHERE id='one'",
                [],
            )
            .unwrap();
        assert!(matches!(store.list_queue_jobs(), Err(StoreError::Json(_))));
        assert!(store.mark_startup_interrupted().unwrap().is_empty());
        let file = fixture.root.path().join("not-a-directory");
        fs::write(&file, b"x").unwrap();
        assert!(StateStore::open(&file.join("state.db")).is_err());
    }

    #[test]
    fn failed_and_pending_evidence_never_create_verified_checkpoint() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        let checkpoint = PendingCheckpoint {
            dest_root: "target".into(),
            rel_path: "clip.bin".into(),
            size_bytes: 1,
            mtime_secs: 0,
            hashes: [(HashAlgorithm::Xxh3, "abc".into())].into_iter().collect(),
        };
        for outcome in [TransferOutcome::Pending, TransferOutcome::Failed] {
            let evidence = FileDestinationEvidence {
                job_id: format!("{outcome:?}"),
                outcome,
                hashes: checkpoint.hashes.clone(),
                ..Default::default()
            };
            store
                .record_file_evidence("source", &checkpoint, &evidence)
                .unwrap();
            assert_eq!(store.list_file_evidence(&evidence.job_id).unwrap().len(), 1);
        }
        assert!(store
            .load_checkpoints_for_source("source")
            .unwrap()
            .is_empty());
    }

    #[test]
    fn multiple_interruptions_keep_original_hash_baseline_and_historical_target_proof() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let first = store.claim_queue_job("one", None).unwrap();
        let evidence = persist_success_evidence(&store, &first, 0);
        store.mark_startup_interrupted().unwrap();
        assert_eq!(
            store
                .get_queue_job("one")
                .unwrap()
                .source_snapshot
                .unwrap()
                .files[0]
                .hashes,
            evidence.hashes
        );
        let second = store.claim_queue_job("one", Some(vec![1])).unwrap();
        store
            .finish_queue_attempt(
                "one",
                &second.attempt_id,
                QueueState::Failed,
                None,
                Some("Worker stopped before source read"),
            )
            .unwrap();
        let report = store
            .get_attempt_report(&second.attempt_id)
            .unwrap()
            .unwrap();
        assert_eq!(report.files[0].hashes, evidence.hashes);
        assert_eq!(report.files[0].destinations[0].job_id, first.attempt_id);
        assert_eq!(
            report.files[0].destinations[0].verified_at,
            evidence.verified_at
        );
        assert_eq!(
            report.files[0].destinations[0].outcome,
            TransferOutcome::Pending
        );
        assert_eq!(
            report.files[0].destinations[0].verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert_eq!(
            report.files[0].destinations[1].verification_status,
            VerificationStatus::NotVerified
        );
        let third = store.claim_queue_job("one", Some(vec![1])).unwrap();
        assert_eq!(
            third.record.source_snapshot.as_ref().unwrap().files[0].hashes,
            evidence.hashes
        );
        let mut changed = completed_report(&store, &third);
        changed.outcome = TransferOutcome::Failed;
        changed.files[0].hashes = [(HashAlgorithm::Xxh3, "changed source content".into())]
            .into_iter()
            .collect();
        store
            .finish_queue_attempt(
                "one",
                &third.attempt_id,
                QueueState::Failed,
                Some(&changed),
                Some("Source changed"),
            )
            .unwrap();
        assert_eq!(
            store
                .get_queue_job("one")
                .unwrap()
                .source_snapshot
                .unwrap()
                .files[0]
                .hashes,
            evidence.hashes
        );
        assert_eq!(store.list_queue_attempts("one").unwrap().len(), 3);
    }

    #[test]
    fn unordered_batch_dependencies_are_atomic_and_cycles_are_rejected() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        let mut child = fixture.job("child");
        child.depends_on_id = Some("parent".into());
        let records = store
            .enqueue_queue_jobs(vec![child, fixture.job("parent")])
            .unwrap();
        assert_eq!(
            records
                .iter()
                .map(|record| record.id.as_str())
                .collect::<Vec<_>>(),
            vec!["child", "parent"]
        );
        assert!(store.claim_queue_job("child", None).is_err());
        let mut first = fixture.job("cycle-a");
        first.depends_on_id = Some("cycle-b".into());
        let mut second = fixture.job("cycle-b");
        second.depends_on_id = Some("cycle-a".into());
        assert!(store
            .enqueue_queue_jobs(vec![first, second])
            .unwrap_err()
            .to_string()
            .contains("cycle"));
        assert_eq!(store.list_queue_jobs().unwrap().len(), 2);
    }

    #[test]
    fn corrupt_structured_queue_is_an_error_and_repair_requires_prior_attempt() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        assert!(store
            .claim_queue_job("one", Some(vec![0]))
            .unwrap_err()
            .to_string()
            .contains("earlier attempt"));
        assert!(store.list_queue_attempts("one").unwrap().is_empty());
        let mut record = store.get_queue_job("one").unwrap();
        record.destination_bindings.clear();
        store
            .conn
            .execute(
                "UPDATE persistent_queue SET record_json=?1 WHERE id='one'",
                params![serde_json::to_string(&record).unwrap()],
            )
            .unwrap();
        assert!(matches!(
            store.list_queue_jobs(),
            Err(StoreError::Recovery(_))
        ));
        assert!(matches!(
            store.relocate_queue_job(
                "one",
                None,
                Some(vec![Some(fixture.config.destinations[0].base_path.clone())])
            ),
            Err(StoreError::Recovery(_))
        ));
    }

    #[test]
    fn cancellation_without_worker_does_not_overwrite_already_confirmed_terminal_report() {
        let fixture = Fixture::new(1);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let claim = store.claim_queue_job("one", None).unwrap();
        let report = completed_report(&store, &claim);
        store.record_job_report(&report).unwrap();
        // Model a failed queue transition followed by cleanup of the active worker.
        let final_record = store
            .finish_queue_attempt(
                "one",
                &claim.attempt_id,
                QueueState::Cancelled,
                None,
                Some("No active worker; user requested cancellation"),
            )
            .unwrap();
        assert_eq!(final_record.state, QueueState::Completed);
        assert!(final_record.last_error.is_none());
        assert_eq!(
            store
                .get_job_report(&claim.attempt_id)
                .unwrap()
                .unwrap()
                .outcome,
            TransferOutcome::Completed
        );
        assert_eq!(
            store.list_queue_attempts("one").unwrap()[0].state,
            QueueState::Completed
        );
    }

    #[test]
    fn persisted_recovery_enqueue_survives_restart_and_claim_inherits_target_selection() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let first = store.claim_queue_job("one", None).unwrap();
        let proof = persist_success_evidence(&store, &first, 0);
        store.mark_startup_interrupted().unwrap();
        let previous = store.get_queue_job("one").unwrap();
        let queued = store.requeue_queue_job("one", Some(vec![1])).unwrap();
        assert_eq!(queued.state, QueueState::Queued);
        assert_eq!(queued.attempt_count, 1);
        assert_eq!(queued.last_attempt_id, previous.last_attempt_id);
        assert_eq!(
            queued.latest_report.as_ref().unwrap().job_id,
            first.attempt_id
        );
        assert_eq!(
            queued.config.resolved_output_subfolder,
            previous.config.resolved_output_subfolder
        );
        assert_eq!(
            queued.source_snapshot.as_ref().unwrap().files[0].hashes,
            proof.hashes
        );
        drop(store);
        let store = fixture.store();
        assert!(store.mark_startup_interrupted().unwrap().is_empty());
        let restored = store.list_queue_jobs().unwrap().remove(0);
        assert_eq!(restored.state, QueueState::Queued);
        assert_eq!(restored.config.repair_destination_indices, Some(vec![1]));
        assert_eq!(store.list_queue_attempts("one").unwrap().len(), 1);
        let claimed = store.claim_queue_job("one", None).unwrap();
        assert_eq!(claimed.target_indices, vec![1]);
        assert_eq!(claimed.config.repair_destination_indices, Some(vec![1]));
        assert_eq!(
            claimed.config.resume_from_job_id.as_deref(),
            Some(first.attempt_id.as_str())
        );
        assert_eq!(
            claimed.config.resolved_output_subfolder,
            first.config.resolved_output_subfolder
        );
        assert_eq!(
            claimed.record.source_snapshot.unwrap().files[0].hashes,
            proof.hashes
        );
        assert!(store.validate_claimed_config(&claimed.config).is_ok());
    }

    #[test]
    fn recovery_enqueue_validates_selection_atomically_and_all_targets_clear_previous_choice() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        assert!(store.requeue_queue_job("one", None).is_err());
        let first = store.claim_queue_job("one", None).unwrap();
        assert!(store.requeue_queue_job("one", Some(vec![1])).is_err());
        store
            .finish_queue_attempt(
                "one",
                &first.attempt_id,
                QueueState::Failed,
                None,
                Some("Failure"),
            )
            .unwrap();
        for indices in [vec![], vec![0, 0], vec![2]] {
            assert!(store.requeue_queue_job("one", Some(indices)).is_err());
            let unchanged = store.get_queue_job("one").unwrap();
            assert_eq!(unchanged.state, QueueState::Failed);
            assert!(unchanged.config.repair_destination_indices.is_none());
            assert_eq!(unchanged.attempt_count, 1);
        }
        store.requeue_queue_job("one", Some(vec![1])).unwrap();
        assert!(store.requeue_queue_job("one", None).is_err());
        let second = store.claim_queue_job("one", None).unwrap();
        assert_eq!(second.target_indices, vec![1]);
        store
            .finish_queue_attempt(
                "one",
                &second.attempt_id,
                QueueState::Cancelled,
                None,
                Some("Cancelled"),
            )
            .unwrap();
        store.requeue_queue_job("one", None).unwrap();
        let third = store.claim_queue_job("one", None).unwrap();
        assert_eq!(third.target_indices, vec![0, 1]);
        assert!(third.config.repair_destination_indices.is_none());
        let completed = completed_report(&store, &third);
        store
            .finish_queue_attempt(
                "one",
                &third.attempt_id,
                QueueState::Completed,
                Some(&completed),
                None,
            )
            .unwrap();
        assert!(store.requeue_queue_job("one", None).is_err());
        store.abandon_queue_job("one").unwrap();
        assert!(store.requeue_queue_job("one", None).is_err());
    }

    #[test]
    fn partial_success_can_be_requeued_without_changing_its_previous_report() {
        let fixture = Fixture::new(2);
        let store = fixture.store();
        store.enqueue_queue_jobs(vec![fixture.job("one")]).unwrap();
        let first = store.claim_queue_job("one", None).unwrap();
        persist_success_evidence(&store, &first, 0);
        let mut report = build_interrupted_report(
            &store.conn,
            &first.record,
            &first.attempt_id,
            QueueState::Interrupted,
            None,
        )
        .unwrap();
        report.outcome = TransferOutcome::PartialSuccess;
        store
            .finish_queue_attempt(
                "one",
                &first.attempt_id,
                QueueState::PartialSuccess,
                Some(&report),
                None,
            )
            .unwrap();
        let queued = store.requeue_queue_job("one", Some(vec![1])).unwrap();
        assert_eq!(queued.state, QueueState::Queued);
        assert_eq!(
            queued.latest_report.unwrap().outcome,
            TransferOutcome::PartialSuccess
        );
        assert_eq!(
            store
                .get_attempt_report(&first.attempt_id)
                .unwrap()
                .unwrap()
                .outcome,
            TransferOutcome::PartialSuccess
        );
    }
}
