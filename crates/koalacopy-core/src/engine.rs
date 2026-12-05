use std::fs::{self, File};
use std::io::{Read, Write};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::Arc;
use std::time::{Duration, Instant};

use chrono::Utc;
use crossbeam_channel::{bounded, Receiver, SendTimeoutError};
use koalacopy_hash::{HashAlgorithm, HashDigestMap, MultiHasher};
use koalacopy_mhl::{
    load_latest_generation_records, parse_chain_file, validate_source_mhl_metadata,
    write_or_append_generation, MhlCreatorInfo, MhlFileRecord,
};
use koalacopy_report::{
    DeliveryStatus, DestinationSummary, FileDestinationEvidence, FileTransferRecord,
    MhlSafetyStatus, OffloadJobReport, TransferOutcome, VerificationStatus,
};
use koalacopy_vfs::{
    canonicalize_with_missing, capture_file_identity, capture_open_file_identity,
    commit_new_file_no_replace_guarded, commit_replace_if_unchanged_guarded,
    compute_readback_hashes_with_control, protect_file_for_commit, reject_hardlinked_file,
    reject_link_components, scan_source_directory, sync_file_physical, validate_destination_path,
    volume_for_path, BufferPool, FileIdentity, ScannedFileEntry, SharedChunk,
};
use serde::{Deserialize, Serialize};
use thiserror::Error;
use uuid::Uuid;

use crate::camera::detect_camera_card;
use crate::source_prefetch::{PrefetchedFile, SourcePrefetcher};
use crate::store::{PendingCheckpoint, StateStore};
use crate::telemetry::{JobControlAndTelemetry, JobPhase, TelemetrySnapshot};
use crate::template::{resolve_naming_template, NamingContext};

/// Safety headroom required on every destination drive (50 MB).
const SAFETY_HEADROOM_BYTES: u64 = 50 * 1_000_000;
/// FAT32 maximum single-file size (4 GiB - 1 byte).
const FAT32_MAX_FILE_BYTES: u64 = 4_294_967_295;

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum VerifyMode {
    /// Default gold standard: stream source hash + physical fsync + OS-cache-bypassed read-back hash.
    #[default]
    FullReadback,
    /// Compares source read stream hash with destination write stream hash without re-reading disk.
    InFlightStream,
    /// Unverified copy (fast, not eligible for "Safe to Format" green badge).
    None,
}

impl VerifyMode {
    pub const fn label(&self) -> &'static str {
        match self {
            Self::FullReadback => "Source + Destination Read-back",
            Self::InFlightStream => "In-Flight Stream Hash",
            Self::None => "Unverified Copy",
        }
    }
}

#[derive(Copy, Clone, Debug, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ConflictPolicy {
    /// If existing file matches source size & readback hash, skip; otherwise fail safely without overwriting.
    #[default]
    VerifyOrAbort,
    /// Overwrite existing destination file atomically via `.part` rename.
    Overwrite,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct DestinationSpec {
    pub label: String,
    pub base_path: PathBuf,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct OffloadJobConfig {
    pub job_id: String,
    pub source_path: PathBuf,
    pub destinations: Vec<DestinationSpec>,
    pub naming_template: String,
    pub naming_context: NamingContext,
    pub algorithms: Vec<HashAlgorithm>,
    pub verify_mode: VerifyMode,
    pub conflict_policy: ConflictPolicy,
    pub ignore_system_junk: bool,
    /// Explicit retries must read source and destination data again, not trust checkpoints.
    #[serde(default)]
    pub force_reverify: bool,
    /// Exact successful upstream payload for a cascade; unrelated files are excluded.
    #[serde(default)]
    pub cascade_source_records: Option<Vec<FileTransferRecord>>,
    /// Persisted, already-resolved relative output path. Recovery never reevaluates date/sequence.
    #[serde(default)]
    pub resolved_output_subfolder: Option<String>,
    /// Original terminal/interrupted task whose source snapshot and unselected evidence are retained.
    #[serde(default)]
    pub resume_from_job_id: Option<String>,
    /// Original destination indices selected for repair. Other destinations remain visible as history.
    #[serde(default)]
    pub repair_destination_indices: Option<Vec<usize>>,
    #[serde(default)]
    pub queue_entry_id: Option<String>,
    #[serde(default)]
    pub destination_bindings: Option<Vec<crate::recovery::PathBinding>>,
    pub generate_asc_mhl: bool,
    pub export_html_report: bool,
    pub export_csv_report: bool,
    pub min_verified_copies_for_safe_format: usize,
    pub max_retries: u32,
    pub mobile_memory_profile: bool,
    pub operator_name: Option<String>,
}

impl Default for OffloadJobConfig {
    fn default() -> Self {
        Self {
            job_id: Uuid::new_v4().to_string(),
            source_path: PathBuf::new(),
            destinations: Vec::new(),
            naming_template: "{date}_{project}/{cam}_{roll}".to_string(),
            naming_context: NamingContext::default(),
            algorithms: vec![HashAlgorithm::Xxh3],
            verify_mode: VerifyMode::FullReadback,
            conflict_policy: ConflictPolicy::VerifyOrAbort,
            ignore_system_junk: true,
            force_reverify: false,
            cascade_source_records: None,
            resolved_output_subfolder: None,
            resume_from_job_id: None,
            repair_destination_indices: None,
            queue_entry_id: None,
            destination_bindings: None,
            generate_asc_mhl: true,
            export_html_report: true,
            export_csv_report: true,
            min_verified_copies_for_safe_format: 1,
            max_retries: 3,
            mobile_memory_profile: false,
            operator_name: None,
        }
    }
}

#[derive(Debug, Error)]
pub enum EngineError {
    #[error("invalid job configuration: {0}")]
    InvalidConfig(String),
    #[error("at least one destination path is required")]
    NoDestinations,
    #[error("source directory contains no files to offload")]
    EmptySource,
    #[error("destination '{dest}' is nested inside source '{src}' (infinite recursion blocked)")]
    NestedDestination { src: PathBuf, dest: PathBuf },
    #[error("insufficient space on '{dest}': need {needed} bytes, available {available} bytes")]
    InsufficientSpace {
        dest: PathBuf,
        needed: u64,
        available: u64,
    },
    #[error(
        "destination '{dest}' uses FAT32 which cannot store >4GB file '{file}' ({size} bytes)"
    )]
    Fat32FileTooLarge {
        dest: PathBuf,
        file: String,
        size: u64,
    },
    #[error("existing destination file '{dest_file}' conflicts with source and failed hash match")]
    ConflictMismatch { dest_file: PathBuf },
    #[error("source file '{rel_path}' changed: {reason}")]
    SourceChanged { rel_path: String, reason: String },
    #[error("source read failed for '{rel_path}': {reason}")]
    SourceRead { rel_path: String, reason: String },
    #[error("destination file '{dest_file}' changed before commit; existing data was preserved")]
    DestinationChanged { dest_file: PathBuf },
    #[error("destination file '{dest_file}' did not match the source read-back hash")]
    ReadbackMismatch { dest_file: PathBuf },
    #[error("unsafe source/destination layout: {0}")]
    UnsafeDestination(String),
    #[error("destination binding for '{path}' is unavailable or changed: {reason}")]
    DestinationBinding { path: PathBuf, reason: String },
    #[error("source file '{rel_path}' failed upstream ASC MHL integrity check: {reason}")]
    SourceChainCorrupted { rel_path: String, reason: String },
    #[error("cascade source '{rel_path}' no longer matches the upstream copy: {reason}")]
    CascadeSourceChanged { rel_path: String, reason: String },
    #[error("job cancelled by operator")]
    Cancelled,
    #[error("file '{rel_path}' failed verification after {attempts} attempts: {last_error}")]
    VerificationExhausted {
        rel_path: String,
        attempts: u32,
        last_error: String,
    },
    #[error("VFS error: {0}")]
    Vfs(#[from] koalacopy_vfs::VfsError),
    #[error("hash error: {0}")]
    Hash(#[from] koalacopy_hash::HashError),
    #[error("MHL error: {0}")]
    Mhl(#[from] koalacopy_mhl::MhlError),
    #[error("report error: {0}")]
    Report(#[from] koalacopy_report::ReportError),
    #[error("state store error: {0}")]
    Store(#[from] crate::store::StoreError),
    #[error("I/O error: {0}")]
    Io(#[from] std::io::Error),
}

/// Chaos-testing hook used to inject deterministic bit-flips or transient disk drops
/// after physical write and before read-back verification.
pub trait FaultInjector: Send + Sync {
    /// Source-reading fault hooks normally require synchronous reads. A harness
    /// may explicitly opt in when it also tests the read-ahead path.
    fn supports_source_prefetch(&self) -> bool {
        false
    }
    fn before_final_source_recheck(&self, _source: &Path) {}
    fn before_final_destination_recheck(&self, _source: &Path) {}
    fn before_report_export(&self, _destination: usize, _after_decision: bool) {}
    fn before_destination_chunk(
        &self,
        _dest_index: usize,
        _rel_path: &str,
        _attempt: u32,
        _bytes_written: u64,
    ) -> std::io::Result<()> {
        Ok(())
    }
    fn before_source_read(
        &self,
        _path: &Path,
        _bytes_read: u64,
        _attempt: u32,
    ) -> std::io::Result<()> {
        Ok(())
    }
    fn before_destination_commit(
        &self,
        _dest_index: usize,
        _rel_path: &str,
        _attempt: u32,
        _temp_path: &Path,
        _final_path: &Path,
    ) {
    }
    fn after_destination_write(
        &self,
        _dest_index: usize,
        _rel_path: &str,
        _attempt: u32,
        _dest_file_path: &Path,
    ) {
    }
}

pub struct NoopFaultInjector;
impl FaultInjector for NoopFaultInjector {
    fn supports_source_prefetch(&self) -> bool {
        true
    }
}

fn cascade_error(path: &str, reason: impl ToString) -> EngineError {
    EngineError::CascadeSourceChanged {
        rel_path: path.into(),
        reason: reason.to_string(),
    }
}

fn is_source_link(metadata: &fs::Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return true;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        if metadata.file_attributes() & 0x400 != 0 {
            return true;
        }
    }
    false
}

/// Shared by the worker and its initial Tauri telemetry. Cascade reads are an
/// explicit payload allowlist rather than a second unrestricted directory scan.
pub fn scan_job_source(cfg: &OffloadJobConfig) -> Result<Vec<ScannedFileEntry>, EngineError> {
    let Some(records) = &cfg.cascade_source_records else {
        let inventory = koalacopy_vfs::scan_source_inventory(&cfg.source_path, cfg.ignore_system_junk);
        if !inventory.errors.is_empty() {
            return Err(EngineError::SourceChanged {
                rel_path: String::new(),
                reason: inventory.errors.join("; "),
            });
        }
        return Ok(inventory.files);
    };
    if records.is_empty() {
        return Err(cascade_error("", "upstream report contains no files"));
    }
    let root_meta =
        fs::symlink_metadata(&cfg.source_path).map_err(|error| cascade_error("", error))?;
    if !cfg.source_path.is_absolute() || !root_meta.is_dir() || is_source_link(&root_meta) {
        return Err(cascade_error(
            "",
            "source root is not a normal absolute directory",
        ));
    }
    let mut seen = std::collections::HashSet::new();
    let mut entries = Vec::with_capacity(records.len());
    for record in records {
        let relative = record.rel_path.replace('\\', "/");
        let path = Path::new(&relative);
        if relative.is_empty()
            || path
                .components()
                .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(cascade_error(&relative, "invalid relative path"));
        }
        let key = if cfg!(windows) {
            relative.to_lowercase()
        } else {
            relative.clone()
        };
        if !seen.insert(key) || record.hashes.is_empty() || record.error.is_some() {
            return Err(cascade_error(
                &relative,
                "duplicate path, missing hashes, or failed upstream record",
            ));
        }
        let mut absolute = cfg.source_path.clone();
        for component in path.components() {
            absolute.push(component);
            let metadata =
                fs::symlink_metadata(&absolute).map_err(|error| cascade_error(&relative, error))?;
            if is_source_link(&metadata) {
                return Err(cascade_error(
                    &relative,
                    "links and reparse points are not allowed",
                ));
            }
        }
        let metadata = fs::metadata(&absolute).map_err(|error| cascade_error(&relative, error))?;
        if !metadata.is_file() || metadata.len() != record.size_bytes {
            return Err(cascade_error(
                &relative,
                "required file is missing or its size changed",
            ));
        }
        let mut single = scan_source_directory(&absolute, false)?;
        let mut entry = single
            .pop()
            .ok_or_else(|| cascade_error(&relative, "required file is missing"))?;
        entry.rel_path = relative;
        entries.push(entry);
    }
    entries.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    Ok(entries)
}

fn validate_cascade_hashes(
    cfg: &OffloadJobConfig,
    entry: &ScannedFileEntry,
    bytes: u64,
    hashes: &HashDigestMap,
) -> Result<(), EngineError> {
    let Some(records) = &cfg.cascade_source_records else {
        return Ok(());
    };
    // prepare_and_run sorts the private config once, avoiding O(files²) lookups.
    let index = records
        .binary_search_by(|record| record.rel_path.cmp(&entry.rel_path))
        .map_err(|_| cascade_error(&entry.rel_path, "file was not in the upstream report"))?;
    let expected = &records[index];
    if bytes != expected.size_bytes {
        return Err(cascade_error(
            &entry.rel_path,
            "source size changed while reading",
        ));
    }
    for (algorithm, digest) in &expected.hashes {
        if !hashes
            .get(algorithm)
            .is_some_and(|actual| actual.eq_ignore_ascii_case(digest))
        {
            return Err(cascade_error(
                &entry.rel_path,
                format!("{algorithm} checksum differs from the successful upstream report"),
            ));
        }
    }
    Ok(())
}

/// A writer can only become ready after the source explicitly authorizes a complete stream.
/// Dropping the channel (read failure, panic, cancellation) is never successful EOF.
enum WriteMessage {
    Data(SharedChunk),
    Complete { size: u64, hashes: HashDigestMap },
}

struct OwnedTemporary {
    path: PathBuf,
    identity: FileIdentity,
}

impl Drop for OwnedTemporary {
    fn drop(&mut self) {
        // Unique names plus identity matching ensure we never clean another job's file.
        if capture_file_identity(&self.path)
            .is_ok_and(|actual| actual.stable_key() == self.identity.stable_key())
        {
            let _ = fs::remove_file(&self.path);
        }
    }
}

struct PlannedDestination {
    final_path: PathBuf,
    existing_identity: Option<FileIdentity>,
    temporary: Option<OwnedTemporary>,
}

type CheckpointMap = std::collections::HashMap<(String, String), (u64, i64, HashDigestMap)>;

pub fn run_offload_job<F>(
    cfg: &OffloadJobConfig,
    store: Option<&StateStore>,
    fault_injector: &dyn FaultInjector,
    mut on_telemetry: F,
) -> Result<(OffloadJobReport, Arc<JobControlAndTelemetry>), EngineError>
where
    F: FnMut(TelemetrySnapshot),
{
    prepare_and_run_with_handle(cfg, store, fault_injector, None, &mut on_telemetry)
}

pub fn run_offload_job_with_control<F>(
    cfg: &OffloadJobConfig,
    store: Option<&StateStore>,
    fault_injector: &dyn FaultInjector,
    external_control: Option<Arc<JobControlAndTelemetry>>,
    mut on_telemetry: F,
) -> Result<(OffloadJobReport, Arc<JobControlAndTelemetry>), EngineError>
where
    F: FnMut(TelemetrySnapshot),
{
    prepare_and_run_with_handle(
        cfg,
        store,
        fault_injector,
        external_control,
        &mut on_telemetry,
    )
}

fn prepare_and_run_with_handle<F>(
    original: &OffloadJobConfig,
    store: Option<&StateStore>,
    fault: &dyn FaultInjector,
    external_control: Option<Arc<JobControlAndTelemetry>>,
    on_telemetry: &mut F,
) -> Result<(OffloadJobReport, Arc<JobControlAndTelemetry>), EngineError>
where
    F: FnMut(TelemetrySnapshot),
{
    let started_at = Utc::now();
    let timer = Instant::now();
    let mut cfg = original.clone();
    if cfg.generate_asc_mhl && !cfg.algorithms.contains(&HashAlgorithm::Xxh128) {
        cfg.algorithms.push(HashAlgorithm::Xxh128);
    }
    if let Some(records) = &mut cfg.cascade_source_records {
        for record in records.iter_mut() {
            record.rel_path = record.rel_path.replace('\\', "/");
            for algorithm in record.hashes.keys() {
                if !cfg.algorithms.contains(algorithm) {
                    cfg.algorithms.push(*algorithm);
                }
            }
        }
        records.sort_by(|a, b| a.rel_path.cmp(&b.rel_path));
    }
    let subfolder = cfg
        .resolved_output_subfolder
        .clone()
        .unwrap_or_else(|| resolve_naming_template(&cfg.naming_template, &cfg.naming_context));
    let resolved_dests: Vec<(String, PathBuf)> = cfg
        .destinations
        .iter()
        .map(|dest| {
            (
                dest.label.clone(),
                if subfolder.is_empty() {
                    dest.base_path.clone()
                } else {
                    dest.base_path
                        .join(subfolder.replace('/', std::path::MAIN_SEPARATOR_STR))
                },
            )
        })
        .collect();
    let mut report = OffloadJobReport {
        performance: Some(koalacopy_report::CopyPerformance::default()),
        job_id: cfg.job_id.clone(),
        project_name: cfg.naming_context.project.clone(),
        camera_and_roll: format!("{}_{}", cfg.naming_context.cam, cfg.naming_context.roll),
        operator_name: cfg.operator_name.clone(),
        detected_camera_format: None,
        source_path: cfg.source_path.to_string_lossy().to_string(),
        verify_mode: cfg.verify_mode.label().into(),
        algorithms: cfg.algorithms.clone(),
        started_at,
        finished_at: started_at,
        duration_secs: 0.0,
        total_files: 0,
        total_bytes: 0,
        average_speed_mbps: 0.0,
        safe_to_format: false,
        source_scope_evidence: None,
        safety_decision: None,
        safe_format_reasons: vec![
            "尚未确认整卡素材范围完整".into(),
            "尚未确认至少两份位于源设备之外的独立副本".into(),
        ],
        verification_status: VerificationStatus::NotVerified,
        outcome: TransferOutcome::Pending,
        errors: Vec::new(),
        delivery_status: DeliveryStatus::NotRequested,
        delivery_errors: Vec::new(),
        destinations: resolved_dests
            .iter()
            .map(|(label, path)| DestinationSummary {
                label: label.clone(),
                resolved_path: path.to_string_lossy().to_string(),
                mhl_manifest_path: None,
                html_report_path: None,
                cache_bypassed: false,
                status: "not_verified".into(),
                verification_status: VerificationStatus::NotVerified,
                outcome: TransferOutcome::Pending,
                error: None,
                delivery_status: DeliveryStatus::NotRequested,
                delivery_errors: Vec::new(),
            })
            .collect(),
        files: Vec::new(),
    };
    let mut scanned = Vec::new();
    let mut checkpoints = CheckpointMap::new();
    let mut upstream_mhl = None;
    let mut prior = None;
    let mut durable_source_snapshot = None;
    let mut selected = vec![true; resolved_dests.len()];
    let mut source_identities = std::collections::HashMap::new();
    let mut source_mhl_status = MhlSafetyStatus::NotChecked;
    let mut source_mhl_verified_paths = std::collections::HashSet::new();
    let mut observed_delivery_changes: Vec<Option<String>> = vec![None; resolved_dests.len()];
    let mut target_mhl_status = vec![
        if cfg.generate_asc_mhl {
            MhlSafetyStatus::NotChecked
        } else {
            MhlSafetyStatus::NotRequested
        };
        resolved_dests.len()
    ];
    let setup = (|| -> Result<(), EngineError> {
        if cfg.destinations.is_empty() {
            return Err(EngineError::NoDestinations);
        }
        if cfg
            .destination_bindings
            .as_ref()
            .is_some_and(|bindings| bindings.len() != cfg.destinations.len())
        {
            return Err(EngineError::InvalidConfig(
                "destination identity bindings must match the complete destination list".into(),
            ));
        }
        if cfg.generate_asc_mhl && cfg.verify_mode != VerifyMode::FullReadback {
            return Err(EngineError::InvalidConfig("ASC MHL generation requires complete destination read-back; choose FullReadback or disable MHL".into()));
        }
        let normalized = subfolder.replace('\\', "/");
        if Path::new(&normalized)
            .components()
            .any(|part| !matches!(part, Component::Normal(_)))
        {
            return Err(EngineError::InvalidConfig(
                "resolved output subfolder must be a safe relative directory".into(),
            ));
        }
        if let Some(indices) = &cfg.repair_destination_indices {
            if cfg.resume_from_job_id.is_none()
                || indices.is_empty()
                || indices.iter().any(|i| *i >= selected.len())
            {
                return Err(EngineError::InvalidConfig(
                    "repair requires a prior job and valid original destination indices".into(),
                ));
            }
            selected.fill(false);
            for index in indices {
                selected[*index] = true;
            }
        }
        if let Some(job_id) = &cfg.resume_from_job_id {
            let st = store.ok_or_else(|| {
                EngineError::InvalidConfig("resuming a job requires its state database".into())
            })?;
            let mut previous = st.get_job_report(job_id)?.ok_or_else(|| {
                EngineError::InvalidConfig("previous job report is unavailable".into())
            })?;
            previous
                .files
                .sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
            if previous.destinations.len() != cfg.destinations.len() {
                return Err(EngineError::InvalidConfig(
                    "repair must retain the original destination list and indices".into(),
                ));
            }
            report.files = previous.files.clone();
            for file in &mut report.files {
                file.verified = false;
                file.outcome = TransferOutcome::Pending;
                file.verification_status = VerificationStatus::HistoricalUnverified;
                for evidence in &mut file.destinations {
                    make_historical(evidence);
                }
            }
            prior = Some(previous);
        }
        if let Some(queue_id) = &cfg.queue_entry_id {
            let st = store.ok_or_else(|| {
                EngineError::InvalidConfig(
                    "queued execution requires its source snapshot database".into(),
                )
            })?;
            let queued = st.get_queue_job(queue_id)?;
            durable_source_snapshot = queued.source_snapshot;
            if let Some(snapshot) = &mut durable_source_snapshot {
                snapshot
                    .files
                    .sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
            }
            if let Some(snapshot) = &durable_source_snapshot {
                crate::recovery::validate_destination_binding(&snapshot.root, &cfg.source_path)
                    .map_err(|error| EngineError::SourceChanged {
                        rel_path: "".into(),
                        reason: error.to_string(),
                    })?;
            }
        }
        let inventory = koalacopy_vfs::scan_source_inventory(&cfg.source_path, cfg.ignore_system_junk);
        report.source_scope_evidence = Some(crate::safety::scope_from_inventory(
            &cfg.source_path,
            &inventory,
        ));
        if !inventory.errors.is_empty() {
            return Err(EngineError::SourceChanged {
                rel_path: String::new(),
                reason: inventory.errors.join("; "),
            });
        }
        scanned = if cfg.cascade_source_records.is_some() {
            if let Some(scope) = &mut report.source_scope_evidence {
                scope.kind = koalacopy_report::SourceScopeKind::Directory;
                scope.complete_inventory = false;
            }
            scan_job_source(&cfg)?
        } else {
            inventory.files
        };
        scanned.sort_by(|left, right| left.rel_path.cmp(&right.rel_path));
        for entry in &scanned {
            source_identities.insert(
                entry.rel_path.clone(),
                capture_file_identity(&entry.abs_path)?,
            );
        }
        if scanned.is_empty() {
            return Err(EngineError::EmptySource);
        }
        report.total_files = scanned.len();
        report.total_bytes = scanned.iter().map(|file| file.size_bytes).sum();
        report.detected_camera_format =
            detect_camera_card(&scanned).map(|camera| camera.system_hint);
        report.files = scanned
            .iter()
            .map(|entry| {
                let old = prior.as_ref().and_then(|previous| {
                    previous
                        .files
                        .binary_search_by(|file| file.rel_path.cmp(&entry.rel_path))
                        .ok()
                        .map(|index| &previous.files[index])
                });
                FileTransferRecord {
                    rel_path: entry.rel_path.clone(),
                    size_bytes: entry.size_bytes,
                    hashes: old.map(|file| file.hashes.clone()).unwrap_or_default(),
                    retries: 0,
                    verified: false,
                    error: None,
                    verification_status: VerificationStatus::NotVerified,
                    outcome: TransferOutcome::Pending,
                    destinations: resolved_dests
                        .iter()
                        .enumerate()
                        .map(|(index, (_, root))| {
                            let mut evidence = old
                                .and_then(|file| file.destinations.get(index))
                                .cloned()
                                .unwrap_or_else(|| pending_evidence(&cfg, root, &entry.rel_path));
                            if old.is_some() {
                                make_historical(&mut evidence);
                            }
                            evidence.destination_path = root
                                .join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR))
                                .to_string_lossy()
                                .to_string();
                            evidence
                        })
                        .collect(),
                }
            })
            .collect();
        if let Some(previous) = &prior {
            if !previous.files.is_empty()
                && (previous.files.len() != scanned.len()
                    || previous.files.iter().zip(&scanned).any(|(old, entry)| {
                        entry.rel_path != old.rel_path || entry.size_bytes != old.size_bytes
                    }))
            {
                return Err(EngineError::SourceChanged {
                    rel_path: "".into(),
                    reason: "source file set differs from the saved job snapshot".into(),
                });
            }
            for old in &previous.files {
                for algorithm in old.hashes.keys() {
                    if !cfg.algorithms.contains(algorithm) {
                        cfg.algorithms.push(*algorithm);
                    }
                }
            }
        }
        if let Some(snapshot) = &durable_source_snapshot {
            if snapshot.files.len() != scanned.len()
                || snapshot.files.iter().zip(&scanned).any(|(old, entry)| {
                    entry.rel_path != old.rel_path || entry.size_bytes != old.size_bytes
                })
            {
                return Err(EngineError::SourceChanged {
                    rel_path: "".into(),
                    reason: "source file set differs from the durable queue snapshot".into(),
                });
            }
            for file in &snapshot.files {
                for algorithm in file.hashes.keys() {
                    if !cfg.algorithms.contains(algorithm) {
                        cfg.algorithms.push(*algorithm);
                    }
                }
            }
        }
        checkpoints = match store {
            Some(st) => st.load_checkpoints_for_source(&cfg.source_path.to_string_lossy())?,
            None => CheckpointMap::new(),
        };
        let paths: std::collections::HashSet<_> =
            scanned.iter().map(|file| file.rel_path.as_str()).collect();
        for ((destination, relative), (size, _, hashes)) in &checkpoints {
            if resolved_dests
                .iter()
                .any(|(_, root)| root.to_string_lossy() == destination.as_str())
            {
                if !paths.contains(relative.as_str()) {
                    return Err(EngineError::SourceChanged {
                        rel_path: relative.clone(),
                        reason: "saved source file is now missing".into(),
                    });
                }
                if scanned
                    .binary_search_by(|file| file.rel_path.cmp(relative))
                    .ok()
                    .is_some_and(|index| scanned[index].size_bytes != *size)
                    || hashes.is_empty()
                {
                    return Err(EngineError::SourceChanged {
                        rel_path: relative.clone(),
                        reason: "saved source snapshot size changed or contains no hashes".into(),
                    });
                }
                for algorithm in hashes.keys() {
                    if !cfg.algorithms.contains(algorithm) {
                        cfg.algorithms.push(*algorithm);
                    }
                }
            }
        }
        if cfg.source_path.is_dir() {
            validate_mhl_paths(&cfg.source_path).map_err(|error| {
                source_mhl_status = match &error {
                    EngineError::Mhl(error) => mhl_error_status(error),
                    _ => MhlSafetyStatus::Invalid,
                };
                error
            })?;
            upstream_mhl = load_latest_generation_records(&cfg.source_path).map_err(|error| {
                source_mhl_status = mhl_error_status(&error);
                error
            })?;
        }
        source_mhl_status = if upstream_mhl.is_some() {
            // A well-formed manifest is not yet evidence about media contents.
            MhlSafetyStatus::NotChecked
        } else {
            MhlSafetyStatus::Absent
        };
        if let Some((_, _, records)) = &upstream_mhl {
            // Check missing files, sizes and complete-directory coverage without
            // reading media. Content hashes are compared in the actual copy stream.
            validate_source_mhl_metadata(&cfg.source_path).map_err(|error| {
                source_mhl_status = mhl_error_status(&error);
                error
            })?;
            if records.len() != scanned.len()
                || scanned.iter().any(|file| !records.contains_key(&file.rel_path))
            {
                source_mhl_status = MhlSafetyStatus::Unsupported;
            }
        }
        if let Some((_, _, records)) = upstream_mhl.as_ref().filter(|_| cfg.verify_mode != VerifyMode::None) {
            for record in records.values() {
                for algorithm in record.hashes.keys() {
                    if !cfg.algorithms.contains(algorithm) {
                        cfg.algorithms.push(*algorithm);
                    }
                }
            }
        }
        MultiHasher::new(&cfg.algorithms)?;
        Ok(())
    })();
    if setup.is_err() && report.files.is_empty() {
        if let Some(snapshot) = &durable_source_snapshot {
            report.files = snapshot
                .files
                .iter()
                .map(|file| FileTransferRecord {
                    rel_path: file.rel_path.clone(),
                    size_bytes: file.size_bytes,
                    hashes: file.hashes.clone(),
                    retries: 0,
                    verified: false,
                    error: None,
                    verification_status: VerificationStatus::NotVerified,
                    outcome: TransferOutcome::Pending,
                    destinations: resolved_dests
                        .iter()
                        .map(|(_, root)| pending_evidence(&cfg, root, &file.rel_path))
                        .collect(),
                })
                .collect();
        }
    }
    report.algorithms = cfg.algorithms.clone();
    if report.total_files == 0 && !report.files.is_empty() {
        report.total_files = report.files.len();
        report.total_bytes = report.files.iter().map(|file| file.size_bytes).sum();
    }
    let control = external_control.unwrap_or_else(|| {
        JobControlAndTelemetry::new(
            cfg.job_id.clone(),
            report.total_files,
            report.total_bytes,
            resolved_dests
                .iter()
                .map(|(label, path)| (label.clone(), path.to_string_lossy().to_string()))
                .collect(),
        )
    });
    control.safe_to_format.store(false, Ordering::SeqCst);
    control.set_phase(JobPhase::Prechecking);
    on_telemetry(control.snapshot());
    let report_roll: String = cfg
        .naming_context
        .roll
        .chars()
        .take(80)
        .map(|c| {
            if c.is_alphanumeric() || c == '-' || c == '_' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let report_roll = if report_roll.is_empty() {
        "Roll".to_string()
    } else {
        report_roll
    };
    let setup_succeeded = setup.is_ok();
    let mut global_error = setup.err();
    let mut blocked: Vec<Option<String>> = vec![None; resolved_dests.len()];
    if global_error.is_none() {
        for (index, destination) in resolved_dests.iter().enumerate() {
            if !selected[index] {
                continue;
            }
            if let Err(error) = validate_target_binding(&cfg, index).and_then(|_| {
                precheck_destinations(
                    &cfg.source_path,
                    std::slice::from_ref(destination),
                    &scanned,
                    cfg.conflict_policy,
                    cfg.generate_asc_mhl || cfg.export_html_report || cfg.export_csv_report,
                )
            }) {
                blocked[index] = Some(error.to_string());
            }
        }
        let canonical: Vec<_> = resolved_dests
            .iter()
            .map(|(_, root)| canonicalize_with_missing(root).ok())
            .collect();
        for i in 0..canonical.len() {
            for j in i + 1..canonical.len() {
                if let (Some(left), Some(right)) = (&canonical[i], &canonical[j]) {
                    if left.starts_with(right) || right.starts_with(left) {
                        if selected[i] {
                            blocked[i] = Some("destination roots overlap".into());
                        }
                        if selected[j] {
                            blocked[j] = Some("destination roots overlap".into());
                        }
                    }
                }
            }
        }
        for file in &mut report.files {
            for (index, error) in blocked.iter().enumerate() {
                if let Some(error) = error {
                    mark_evidence_failure(
                        &mut file.destinations[index],
                        &cfg.job_id,
                        0,
                        "precheck",
                        error.clone(),
                    );
                }
            }
        }
        for (file, entry) in report.files.iter().zip(&scanned) {
            for (index, error) in blocked.iter().enumerate() {
                if error.is_some() {
                    if let Err(error) = persist_observation(
                        store,
                        &cfg,
                        entry,
                        &resolved_dests[index].1,
                        &file.destinations[index],
                        &file.hashes,
                    ) {
                        global_error = Some(error);
                        break;
                    }
                }
            }
            if global_error.is_some() {
                break;
            }
        }
        let pool = if cfg.mobile_memory_profile {
            BufferPool::mobile_default()
        } else {
            BufferPool::desktop_default()
        };
        let prefetch_reason = if global_error.is_some() || blocked.iter().all(Option::is_some) {
            Some("no active targets are available for source read-ahead".into())
        } else {
            source_prefetch_reason(&cfg, &resolved_dests, &report, fault)
        };
        let mut prefetch = if prefetch_reason.is_none() {
            let cancellation = control.clone();
            let io_progress = control.clone();
            match SourcePrefetcher::spawn(
                scanned.clone(),
                pool.clone(),
                move || cancellation.is_cancelled(),
                move |bytes| {
                    io_progress
                        .source_io_bytes_read
                        .fetch_add(bytes as u64, Ordering::Relaxed);
                },
            ) {
                Ok(reader) => Some(reader),
                Err(error) => {
                    if let Some(metrics) = &mut report.performance {
                        metrics.source_read_ahead_fallback =
                            Some(format!("reader could not start: {error}"));
                    }
                    None
                }
            }
        } else {
            None
        };
        if let Some(metrics) = &mut report.performance {
            metrics.source_read_ahead_enabled = prefetch.is_some();
            metrics.source_read_ahead_reason = prefetch_reason
                .unwrap_or_else(|| "source is on a separate proven physical device".into());
            metrics.buffer_budget_bytes = pool.total_bytes_budget();
            metrics.lookahead_window_bytes = if prefetch.is_some() {
                32 * pool.chunk_capacity()
            } else {
                0
            };
            metrics.max_open_source_files = if prefetch.is_some() { 2 } else { 1 };
        }
        let file_processing_started = Instant::now();
        for (file_index, entry) in scanned.iter().enumerate() {
            if global_error.is_some() {
                break;
            }
            if control.is_cancelled() {
                global_error = Some(EngineError::Cancelled);
                break;
            }
            control.set_current_file(&entry.rel_path);
            let mut prefetched_file = match prefetch.as_mut().map(SourcePrefetcher::next_file) {
                Some(Ok(Some(file)))
                    if file.entry().abs_path == entry.abs_path
                        && file.entry().rel_path == entry.rel_path =>
                {
                    Some(file)
                }
                Some(Ok(_)) => {
                    global_error = Some(source_changed(
                        entry,
                        "prefetch source sequence was incomplete or out of order",
                    ));
                    break;
                }
                Some(Err(error)) => {
                    global_error = Some(if control.is_cancelled() {
                        EngineError::Cancelled
                    } else {
                        source_read_error(entry, error)
                    });
                    break;
                }
                None => None,
            };
            let mut expected = Vec::new();
            if let Some(snapshot) = &durable_source_snapshot {
                if let Ok(index) = snapshot
                    .files
                    .binary_search_by(|file| file.rel_path.cmp(&entry.rel_path))
                {
                    let file = &snapshot.files[index];
                    if !file.hashes.is_empty() {
                        expected.push(&file.hashes);
                    }
                }
            }
            for (_, root) in &resolved_dests {
                if let Some((_, _, hashes)) =
                    checkpoints.get(&(root.to_string_lossy().to_string(), entry.rel_path.clone()))
                {
                    expected.push(hashes);
                }
            }
            let source_mhl_record = upstream_mhl.as_ref()
                .filter(|_| cfg.verify_mode != VerifyMode::None)
                .and_then(|(_, _, records)| records.get(&entry.rel_path));
            let mut observed = prior
                .as_ref()
                .and_then(|previous| {
                    previous
                        .files
                        .binary_search_by(|old| old.rel_path.cmp(&entry.rel_path))
                        .ok()
                        .map(|index| &previous.files[index])
                })
                .filter(|old| !old.hashes.is_empty())
                .map(|old| old.hashes.clone());
            let durable_identity = durable_source_snapshot.as_ref().and_then(|snapshot| {
                snapshot
                    .files
                    .binary_search_by(|file| file.rel_path.cmp(&entry.rel_path))
                    .ok()
                    .map(|index| snapshot.files[index].identity.as_str())
            });
            let base_source = control.source_bytes_read.load(Ordering::Relaxed);
            let base_written: Vec<_> = control
                .dest_counters
                .iter()
                .map(|dest| dest.bytes_written.load(Ordering::Relaxed))
                .collect();
            let base_verified: Vec<_> = control
                .dest_counters
                .iter()
                .map(|dest| dest.bytes_verified.load(Ordering::Relaxed))
                .collect();
            let mut active: Vec<_> = (0..resolved_dests.len())
                .filter(|index| blocked[*index].is_none())
                .collect();
            let mut attempt = 1;
            while !active.is_empty() {
                if let Some(snapshot) = &durable_source_snapshot {
                    if let Err(error) = crate::recovery::validate_destination_binding(
                        &snapshot.root,
                        &cfg.source_path,
                    ) {
                        global_error = Some(EngineError::SourceChanged {
                            rel_path: entry.rel_path.clone(),
                            reason: error.to_string(),
                        });
                        break;
                    }
                }
                if attempt > 1 {
                    control
                        .source_bytes_read
                        .store(base_source, Ordering::Relaxed);
                    for index in &active {
                        control.dest_counters[*index]
                            .bytes_written
                            .store(base_written[*index], Ordering::Relaxed);
                        control.dest_counters[*index]
                            .bytes_verified
                            .store(base_verified[*index], Ordering::Relaxed);
                    }
                }
                control.set_phase(JobPhase::Copying);
                let result = copy_file_attempt(
                    entry,
                    &resolved_dests,
                    &cfg,
                    &pool,
                    &control,
                    store,
                    &expected,
                    source_mhl_record,
                    &mut observed,
                    durable_identity,
                    &active,
                    &selected,
                    fault,
                    attempt,
                    prefetched_file.as_mut(),
                    on_telemetry,
                );
                // A retry always rereads the source synchronously. Stop and join
                // the lookahead producer before releasing this attempt's data.
                // Queue positions must never be guessed after an interrupted file.
                if result.global_error.is_some() || !result.failed.is_empty() {
                    if prefetch.is_some() {
                        if let Some(metrics) = &mut report.performance {
                            metrics.source_read_ahead_fallback = Some("read-ahead stopped after an attempt failure; retries use synchronous source reads".into());
                        }
                        drop(prefetched_file.take());
                        drop(prefetch.take());
                    }
                }
                if let Some(hashes) = result.source_hashes {
                    if source_mhl_record.is_some() {
                        source_mhl_verified_paths.insert(entry.rel_path.clone());
                    }
                    report.files[file_index].hashes = hashes;
                }
                for (index, evidence) in result.completed {
                    report.files[file_index].destinations[index] = evidence;
                    control.dest_counters[index]
                        .completed_files
                        .fetch_add(1, Ordering::Relaxed);
                }
                let mut retry = Vec::new();
                for failure in result.failed {
                    let index = failure.index;
                    if !selected[index] && failure.unavailable {
                        // Offline/absent non-selected targets remain explicitly unverified history.
                        let evidence = &mut report.files[file_index].destinations[index];
                        make_historical(evidence);
                        evidence.error_stage = Some("read_only_recheck".into());
                        evidence.error = Some(failure.error.to_string());
                        continue;
                    }
                    let retryable =
                        selected[index] && failure.retryable && attempt <= cfg.max_retries;
                    mark_evidence_failure(
                        &mut report.files[file_index].destinations[index],
                        &cfg.job_id,
                        attempt,
                        failure.stage,
                        failure.error.to_string(),
                    );
                    if retryable {
                        retry.push(index);
                    }
                }
                report.files[file_index].retries = attempt - 1;
                if let Some(error) = result.global_error {
                    if matches!(error, EngineError::SourceChainCorrupted { .. }) {
                        source_mhl_status = MhlSafetyStatus::Invalid;
                    }
                    for index in &active {
                        let evidence = &mut report.files[file_index].destinations[*index];
                        if evidence.outcome == TransferOutcome::Pending {
                            mark_evidence_failure(
                                evidence,
                                &cfg.job_id,
                                attempt,
                                global_error_stage(&error),
                                error.to_string(),
                            );
                            if matches!(error, EngineError::Cancelled) {
                                evidence.outcome = TransferOutcome::Cancelled;
                            }
                        }
                    }
                    global_error = Some(error);
                }
                for index in &active {
                    let evidence = &report.files[file_index].destinations[*index];
                    if evidence.outcome != TransferOutcome::Completed {
                        if let Err(error) = persist_observation(
                            store,
                            &cfg,
                            entry,
                            &resolved_dests[*index].1,
                            evidence,
                            &report.files[file_index].hashes,
                        ) {
                            global_error = Some(error);
                            break;
                        }
                    }
                }
                if global_error.is_some() {
                    break;
                }
                if retry.is_empty() {
                    break;
                }
                control
                    .retries_triggered
                    .fetch_add(retry.len(), Ordering::Relaxed);
                attempt += 1;
                active = retry;
                on_telemetry(control.snapshot());
            }
            refresh_file_summary(&mut report.files[file_index]);
            if report.files[file_index].outcome == TransferOutcome::Completed {
                control.completed_files.fetch_add(1, Ordering::Relaxed);
            }
            update_file_telemetry(&report.files[file_index], &control);
            on_telemetry(control.snapshot());
            if global_error.is_some() {
                break;
            }
        }
        // Drop first: cancellation interrupts bounded send/permit/pool waits.
        // No producer may survive into the final source-content recheck.
        drop(prefetch);
        if let Some(metrics) = &mut report.performance {
            metrics.file_processing_secs = file_processing_started.elapsed().as_secs_f64();
            metrics.source_io_bytes_read = control.source_io_bytes_read.load(Ordering::Relaxed);
        }
    }
    for file in &mut report.files {
        refresh_file_summary(file);
    }
    refresh_report_summaries(&mut report);
    if global_error.is_none() && setup_succeeded {
        fault.before_final_source_recheck(&cfg.source_path);
        control.set_phase(JobPhase::FinalSourceRecheck);
        let final_source_started = Instant::now();
        if let Err(error) = crate::safety::final_source_recheck(
            &cfg,
            &mut report,
            &source_identities,
            &control,
            || on_telemetry(control.snapshot()),
        ) {
            if let Some(scope) = &mut report.source_scope_evidence {
                scope.final_source_rechecked = false;
                scope.scan_errors.push(error.to_string());
            }
            global_error = Some(error);
        }
        if let Some(metrics) = &mut report.performance {
            metrics.final_source_recheck_secs = final_source_started.elapsed().as_secs_f64();
            metrics.final_source_recheck_bytes =
                control.final_source_recheck_bytes.load(Ordering::Relaxed);
        }
        if global_error.is_none() && cfg.source_path.is_dir() {
            match load_latest_generation_records(&cfg.source_path) {
                Ok(current) if current == upstream_mhl => {}
                Ok(_) => {
                    source_mhl_status = MhlSafetyStatus::Invalid;
                    global_error = Some(EngineError::SourceChanged {
                        rel_path: "ascmhl".into(),
                        reason: "source MHL history changed during transfer".into(),
                    })
                }
                Err(error) => {
                    source_mhl_status = match error.inspection_status() {
                        koalacopy_mhl::MhlInspectionStatus::Unsupported => {
                            MhlSafetyStatus::Unsupported
                        }
                        _ => MhlSafetyStatus::Invalid,
                    };
                    global_error = Some(error.into());
                }
            }
        }
    }
    if global_error.is_none() && source_mhl_status == MhlSafetyStatus::NotChecked
        && upstream_mhl.as_ref().is_some_and(|(_, _, records)| {
            !records.is_empty() && records.len() == source_mhl_verified_paths.len()
        })
    {
        source_mhl_status = MhlSafetyStatus::Valid;
    }
    if let Some(error) = &global_error {
        report.errors.push(error.to_string());
        report.outcome = if matches!(error, EngineError::Cancelled) {
            TransferOutcome::Cancelled
        } else {
            TransferOutcome::Failed
        };
    }
    // MHL describes a complete current target only. Read-only repair targets are never written.
    let mut required_delivery_failed = false;
    let creator = MhlCreatorInfo {
        author_name: cfg.operator_name.clone(),
        ..MhlCreatorInfo::default()
    };
    control.set_phase(JobPhase::GeneratingMhlAndReports);
    on_telemetry(control.snapshot());
    for index in 0..resolved_dests.len() {
        if !setup_succeeded || !selected[index] {
            continue;
        }
        let root = &resolved_dests[index].1;
        let requested = cfg.generate_asc_mhl || cfg.export_html_report || cfg.export_csv_report;
        if !requested {
            continue;
        }
        report.destinations[index].delivery_status = DeliveryStatus::Pending;
        if let Err(error) = validate_target_binding(&cfg, index)
            .and_then(|_| precheck_artifact_paths(&cfg, root, &report_roll))
        {
            if is_observed_destination_change(&error) {
                observed_delivery_changes[index] = Some(error.to_string());
            }
            add_delivery_error(&mut report, index, error.to_string());
            required_delivery_failed |= cfg.generate_asc_mhl;
            continue;
        }
        if cfg.generate_asc_mhl {
            if global_error.is_some()
                || report.destinations[index].outcome != TransferOutcome::Completed
                || report.destinations[index].verification_status
                    != VerificationStatus::ReadbackVerified
            {
                add_delivery_error(
                    &mut report,
                    index,
                    "ASC MHL not generated: this target has no complete current read-back result"
                        .into(),
                );
                required_delivery_failed = true;
            } else {
                let records: Result<Vec<_>, EngineError> = report
                    .files
                    .iter()
                    .map(|file| {
                        let evidence = &file.destinations[index];
                        let path = Path::new(&evidence.destination_path);
                        let expected: FileIdentity = serde_json::from_str(
                            evidence.destination_identity.as_deref().unwrap_or(""),
                        )
                        .map_err(|_| EngineError::DestinationChanged {
                            dest_file: path.to_path_buf(),
                        })?;
                        let guard = protect_file_for_commit(path)?;
                        if capture_open_file_identity(&guard)? != expected
                            || capture_file_identity(path)? != expected
                        {
                            return Err(EngineError::DestinationChanged {
                                dest_file: path.to_path_buf(),
                            });
                        }
                        Ok(MhlFileRecord {
                            rel_path: file.rel_path.clone(),
                            size_bytes: file.size_bytes,
                            // MHL describes this target's actual metadata. A target
                            // may round/reject source dates (e.g. FILETIME zero/FAT).
                            mtime_unix_secs: expected.modified_unix_parts()?.0,
                            hashes: file.hashes.clone(),
                        })
                    })
                    .collect();
                let records = match records {
                    Ok(records) => records,
                    Err(error) => {
                        if is_observed_destination_change(&error) {
                            observed_delivery_changes[index] = Some(error.to_string());
                        }
                        add_delivery_error(&mut report, index, error.to_string());
                        required_delivery_failed = true;
                        continue;
                    }
                };
                match write_or_append_generation(
                    if cfg.source_path.is_dir() {
                        Some(&cfg.source_path)
                    } else {
                        None
                    },
                    root,
                    &records,
                    &creator,
                ) {
                    Ok(path) => {
                        report.destinations[index].mhl_manifest_path =
                            Some(path.to_string_lossy().to_string());
                        match validate_target_mhl(root, &report.files) {
                            Ok(_) => target_mhl_status[index] = MhlSafetyStatus::Valid,
                            Err(error) => {
                                target_mhl_status[index] = mhl_error_status(&error);
                                add_delivery_error(&mut report, index, error.to_string());
                                required_delivery_failed = true;
                            }
                        }
                    }
                    Err(error) => {
                        add_delivery_error(&mut report, index, error.to_string());
                        required_delivery_failed = true;
                    }
                }
            }
        }
        if report.destinations[index].delivery_status != DeliveryStatus::Failed {
            report.destinations[index].delivery_status = DeliveryStatus::Completed;
        }
    }
    if global_error.is_none()
        && required_delivery_failed
        && report.outcome == TransferOutcome::Completed
    {
        report.outcome = TransferOutcome::PartialSuccess;
    }
    if global_error.is_none() {
        fault.before_final_destination_recheck(&cfg.source_path);
        'targets: for (file, entry) in report.files.iter_mut().zip(&scanned) {
            for (index, evidence) in file.destinations.iter_mut().enumerate() {
                if evidence.outcome != TransferOutcome::Completed {
                    continue;
                }
                let check = validate_target_binding(&cfg, index).and_then(|_| {
                    let expected: FileIdentity = serde_json::from_str(
                        evidence.destination_identity.as_deref().unwrap_or(""),
                    )
                    .map_err(|_| EngineError::DestinationChanged {
                        dest_file: PathBuf::from(&evidence.destination_path),
                    })?;
                    if capture_file_identity(Path::new(&evidence.destination_path))? != expected {
                        return Err(EngineError::DestinationChanged {
                            dest_file: PathBuf::from(&evidence.destination_path),
                        });
                    }
                    Ok(())
                });
                if let Err(error) = check {
                    mark_evidence_failure(
                        evidence,
                        &cfg.job_id,
                        evidence.attempt,
                        "final_recheck",
                        error.to_string(),
                    );
                    if let Err(error) = persist_observation(
                        store,
                        &cfg,
                        entry,
                        &resolved_dests[index].1,
                        evidence,
                        &file.hashes,
                    ) {
                        global_error = Some(error);
                        break 'targets;
                    }
                }
            }
            refresh_file_summary(file);
        }
        refresh_report_summaries(&mut report);
        if cfg.generate_asc_mhl {
            for (index, (_, root)) in resolved_dests.iter().enumerate() {
                if report.destinations[index].outcome != TransferOutcome::Completed {
                    continue;
                }
                if !selected[index] || target_mhl_status[index] == MhlSafetyStatus::Valid {
                    match validate_target_mhl(root, &report.files) {
                        Ok(path) => {
                            target_mhl_status[index] = MhlSafetyStatus::Valid;
                            report.destinations[index].mhl_manifest_path =
                                Some(path.to_string_lossy().to_string());
                        }
                        Err(error) => {
                            target_mhl_status[index] = mhl_error_status(&error);
                            add_delivery_error(&mut report, index, error.to_string());
                            required_delivery_failed = true;
                        }
                    }
                }
            }
        }
        if required_delivery_failed && report.outcome == TransferOutcome::Completed {
            report.outcome = TransferOutcome::PartialSuccess;
        }
        if let Some(error) = &global_error {
            report.outcome = TransferOutcome::Failed;
            report.errors.push(error.to_string());
        }
    }
    report.finished_at = Utc::now();
    report.duration_secs = timer.elapsed().as_secs_f64().max(0.001);
    report.average_speed_mbps = report.total_bytes as f64 / 1_000_000.0 / report.duration_secs;
    if global_error.is_none() {
        if let Err(error) = recheck_decision_inputs(
            &cfg,
            &mut report,
            &scanned,
            &resolved_dests,
            store,
            &mut target_mhl_status,
            &observed_delivery_changes,
        ) {
            report.outcome = TransferOutcome::Failed;
            report.errors.push(error.to_string());
            global_error = Some(error);
        }
    }
    crate::safety::evaluate_safety(
        &mut report,
        cfg.min_verified_copies_for_safe_format,
        source_mhl_status,
        cfg.generate_asc_mhl,
        &target_mhl_status,
        false,
    );
    // Report exports are best effort. Their failure never erases the actual media evidence.
    let mut exported = Vec::new();
    for (index, (_, root)) in resolved_dests.iter().enumerate() {
        if !setup_succeeded
            || !selected[index]
            || (!cfg.export_html_report && !cfg.export_csv_report)
        {
            continue;
        }
        let export = (|| -> Result<(), EngineError> {
            fault.before_report_export(index, false);
            validate_target_binding(&cfg, index)?;
            precheck_artifact_paths(&cfg, root, &report_roll)?;
            if cfg.export_html_report {
                let path = root
                    .join("_koalacopy_reports")
                    .join(format!("offload_{report_roll}.html"));
                report.destinations[index].html_report_path =
                    Some(path.to_string_lossy().to_string());
                report.export_html(&path)?;
            }
            if cfg.export_csv_report {
                report.export_csv(
                    &root
                        .join("_koalacopy_reports")
                        .join(format!("offload_{report_roll}.csv")),
                )?;
            }
            Ok(())
        })();
        match export {
            Ok(()) => {
                exported.push(index);
                if report.destinations[index].delivery_status != DeliveryStatus::Failed {
                    report.destinations[index].delivery_status = DeliveryStatus::Completed;
                }
            }
            Err(error) => {
                if is_observed_destination_change(&error) {
                    observed_delivery_changes[index] = Some(error.to_string());
                }
                report.destinations[index].html_report_path = None;
                add_delivery_error(&mut report, index, error.to_string());
            }
        }
    }
    refresh_delivery_summary(&mut report);
    // Healthy exports receive the final cross-target outcome after any sibling export failures.
    for &index in &exported {
        let root = &resolved_dests[index].1;
        let result = (|| -> Result<(), EngineError> {
            validate_target_binding(&cfg, index)?;
            precheck_artifact_paths(&cfg, root, &report_roll)?;
            if cfg.export_html_report {
                report.export_html(
                    &root
                        .join("_koalacopy_reports")
                        .join(format!("offload_{report_roll}.html")),
                )?;
            }
            if cfg.export_csv_report {
                report.export_csv(
                    &root
                        .join("_koalacopy_reports")
                        .join(format!("offload_{report_roll}.csv")),
                )?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            if is_observed_destination_change(&error) {
                observed_delivery_changes[index] = Some(error.to_string());
            }
            add_delivery_error(&mut report, index, error.to_string());
        }
    }
    refresh_delivery_summary(&mut report);
    if let Some(st) = store {
        if global_error.is_none() {
            if let Err(error) = recheck_decision_inputs(
                &cfg,
                &mut report,
                &scanned,
                &resolved_dests,
                store,
                &mut target_mhl_status,
                &observed_delivery_changes,
            ) {
                report.outcome = TransferOutcome::Failed;
                report.errors.push(error.to_string());
                global_error = Some(error);
            }
        }
        let mut persisted = report.clone();
        crate::safety::evaluate_safety(
            &mut persisted,
            cfg.min_verified_copies_for_safe_format,
            source_mhl_status,
            cfg.generate_asc_mhl,
            &target_mhl_status,
            st.is_durable(),
        );
        match st.record_job_report(&persisted) {
            Ok(()) => report = persisted,
            Err(error) => {
                report.invalidate_safety_decision("最终安全判定未成功持久化。");
                global_error = Some(EngineError::Store(error));
            }
        }
    }
    // A positive badge is exposed only after its exact decision is committed.
    // Refresh the exported decision after that commit; failures remain explicit.
    if report.safe_to_format && global_error.is_none() {
        for &index in &exported {
            let root = &resolved_dests[index].1;
            let export = (|| -> Result<(), EngineError> {
                fault.before_report_export(index, true);
                validate_target_binding(&cfg, index)?;
                precheck_artifact_paths(&cfg, root, &report_roll)?;
                if cfg.export_html_report {
                    report.export_html(
                        &root
                            .join("_koalacopy_reports")
                            .join(format!("offload_{report_roll}.html")),
                    )?;
                }
                if cfg.export_csv_report {
                    report.export_csv(
                        &root
                            .join("_koalacopy_reports")
                            .join(format!("offload_{report_roll}.csv")),
                    )?;
                }
                Ok(())
            })();
            if let Err(error) = export {
                if is_observed_destination_change(&error) {
                    observed_delivery_changes[index] = Some(error.to_string());
                }
                add_delivery_error(&mut report, index, error.to_string());
            }
        }
        refresh_delivery_summary(&mut report);
        if let Err(error) = recheck_decision_inputs(
            &cfg,
            &mut report,
            &scanned,
            &resolved_dests,
            store,
            &mut target_mhl_status,
            &observed_delivery_changes,
        ) {
            report.outcome = TransferOutcome::Failed;
            report.errors.push(error.to_string());
            global_error = Some(error);
            report.invalidate_safety_decision("导出报告期间检测到设备变化，安全判定已撤销。");
        }
        if !report.can_format_source() {
            rewrite_revoked_reports(&cfg, &mut report, &resolved_dests, &exported, &report_roll);
        }
        if let Some(st) = store {
            if let Err(error) = st.record_job_report(&report) {
                report.invalidate_safety_decision("最终交付状态未成功持久化。");
                global_error = Some(EngineError::Store(error));
            }
        }
    }
    control.safe_to_format.store(
        global_error.is_none() && report.can_format_source(),
        Ordering::SeqCst,
    );
    if let Ok(mut reasons) = control.safe_format_reasons.write() {
        *reasons = report.safe_format_reasons.clone();
    }
    update_target_telemetry(&report, &control);
    control.set_phase(if let Some(error) = &global_error {
        if matches!(error, EngineError::Cancelled) {
            JobPhase::Cancelled
        } else {
            JobPhase::Failed
        }
    } else {
        match report.outcome {
            TransferOutcome::Completed => JobPhase::Completed,
            TransferOutcome::PartialSuccess => JobPhase::PartialSuccess,
            TransferOutcome::Cancelled => JobPhase::Cancelled,
            _ => JobPhase::Failed,
        }
    });
    on_telemetry(control.snapshot());
    if let Some(error) = global_error {
        Err(error)
    } else {
        Ok((report, control))
    }
}

fn rewrite_revoked_reports(
    cfg: &OffloadJobConfig,
    report: &mut OffloadJobReport,
    destinations: &[(String, PathBuf)],
    exported: &[usize],
    roll: &str,
) {
    // Revocation is terminal for this attempt. Never reevaluate or promote it
    // while correcting the audit copies on targets that remain available.
    report.safe_to_format = false;
    if let Some(decision) = &mut report.safety_decision {
        decision.eligible = false;
    }
    for &index in exported {
        if report.destinations[index].outcome != TransferOutcome::Completed {
            continue;
        }
        let root = &destinations[index].1;
        let result = (|| -> Result<(), EngineError> {
            validate_target_binding(cfg, index)?;
            precheck_artifact_paths(cfg, root, roll)?;
            // Also reject a target whose media disappeared after the preceding
            // check; artifact directories must not recreate an unplugged target.
            for file in &report.files {
                let evidence = &file.destinations[index];
                let expected: FileIdentity =
                    serde_json::from_str(evidence.destination_identity.as_deref().unwrap_or(""))
                        .map_err(|_| EngineError::DestinationChanged {
                            dest_file: PathBuf::from(&evidence.destination_path),
                        })?;
                if capture_file_identity(Path::new(&evidence.destination_path))? != expected {
                    return Err(EngineError::DestinationChanged {
                        dest_file: PathBuf::from(&evidence.destination_path),
                    });
                }
            }
            if cfg.export_html_report {
                report.export_html(
                    &root
                        .join("_koalacopy_reports")
                        .join(format!("offload_{roll}.html")),
                )?;
            }
            if cfg.export_csv_report {
                report.export_csv(
                    &root
                        .join("_koalacopy_reports")
                        .join(format!("offload_{roll}.csv")),
                )?;
            }
            Ok(())
        })();
        if let Err(error) = result {
            add_delivery_error(report, index, error.to_string());
        }
    }
    refresh_delivery_summary(report);
}

fn is_observed_destination_change(error: &EngineError) -> bool {
    match error {
        EngineError::DestinationBinding { .. } | EngineError::DestinationChanged { .. } => true,
        EngineError::Io(error) => {
            matches!(
                error.kind(),
                std::io::ErrorKind::NotFound
                    | std::io::ErrorKind::NotConnected
                    | std::io::ErrorKind::BrokenPipe
                    | std::io::ErrorKind::UnexpectedEof
            ) || matches!(error.raw_os_error(), Some(2 | 3 | 21 | 55 | 433 | 1167))
        }
        _ => false,
    }
}

fn recheck_decision_inputs(
    cfg: &OffloadJobConfig,
    report: &mut OffloadJobReport,
    scanned: &[ScannedFileEntry],
    destinations: &[(String, PathBuf)],
    store: Option<&StateStore>,
    target_mhl: &mut [MhlSafetyStatus],
    observed_changes: &[Option<String>],
) -> Result<(), EngineError> {
    crate::safety::revalidate_source_device(report)?;
    let topology_changes = crate::safety::destination_topology_changes(report);
    let old_outcome = report.outcome;
    let mut changed = false;
    for (file, entry) in report.files.iter_mut().zip(scanned) {
        for (index, evidence) in file.destinations.iter_mut().enumerate() {
            if evidence.outcome != TransferOutcome::Completed {
                continue;
            }
            let checked = if let Some(message) = observed_changes
                .get(index)
                .and_then(Option::as_ref)
                .or_else(|| topology_changes.get(index).and_then(Option::as_ref))
            {
                Err(EngineError::DestinationBinding {
                    path: cfg.destinations[index].base_path.clone(),
                    reason: message.clone(),
                })
            } else {
                validate_target_binding(cfg, index).and_then(|_| {
                    let expected: FileIdentity = serde_json::from_str(
                        evidence.destination_identity.as_deref().unwrap_or(""),
                    )
                    .map_err(|_| EngineError::DestinationChanged {
                        dest_file: PathBuf::from(&evidence.destination_path),
                    })?;
                    if capture_file_identity(Path::new(&evidence.destination_path))? != expected {
                        return Err(EngineError::DestinationChanged {
                            dest_file: PathBuf::from(&evidence.destination_path),
                        });
                    }
                    Ok(())
                })
            };
            if let Err(error) = checked {
                changed = true;
                mark_evidence_failure(
                    evidence,
                    &cfg.job_id,
                    evidence.attempt,
                    "decision_recheck",
                    error.to_string(),
                );
                persist_observation(
                    store,
                    cfg,
                    entry,
                    &destinations[index].1,
                    evidence,
                    &file.hashes,
                )?;
            }
        }
        refresh_file_summary(file);
    }
    refresh_report_summaries(report);
    if old_outcome == TransferOutcome::PartialSuccess
        && report.outcome == TransferOutcome::Completed
    {
        report.outcome = old_outcome;
    }
    if cfg.generate_asc_mhl {
        for (index, (_, root)) in destinations.iter().enumerate() {
            if report.destinations[index].outcome == TransferOutcome::Completed
                && target_mhl[index] == MhlSafetyStatus::Valid
            {
                if let Err(error) = validate_target_mhl(root, &report.files) {
                    changed = true;
                    target_mhl[index] = mhl_error_status(&error);
                    add_delivery_error(report, index, error.to_string());
                    if report.outcome == TransferOutcome::Completed {
                        report.outcome = TransferOutcome::PartialSuccess;
                    }
                }
            }
        }
    }
    if changed {
        report
            .invalidate_safety_decision("最终判定或报告导出期间目标设备、文件或必需 MHL 已变化。");
    }
    refresh_delivery_summary(report);
    Ok(())
}
fn mhl_error_status(error: &koalacopy_mhl::MhlError) -> MhlSafetyStatus {
    match error.inspection_status() {
        koalacopy_mhl::MhlInspectionStatus::Unsupported => MhlSafetyStatus::Unsupported,
        _ => MhlSafetyStatus::Invalid,
    }
}

fn validate_target_mhl(
    root: &Path,
    files: &[FileTransferRecord],
) -> Result<PathBuf, koalacopy_mhl::MhlError> {
    let (_, name, records) = load_latest_generation_records(root)?
        .ok_or_else(|| koalacopy_mhl::MhlError::MissingChain(root.to_path_buf()))?;
    if records.len() != files.len() {
        return Err(koalacopy_mhl::MhlError::Invalid(
            "generated current MHL inventory does not match the verified job inventory".into(),
        ));
    }
    for file in files {
        let record = records.get(&file.rel_path).ok_or_else(|| {
            koalacopy_mhl::MhlError::Invalid(format!("generated MHL omits {}", file.rel_path))
        })?;
        if record.size_bytes != file.size_bytes
            || record.hashes.is_empty()
            || record.hashes.iter().any(|(algorithm, digest)| {
                !file
                    .hashes
                    .get(algorithm)
                    .is_some_and(|expected| expected.eq_ignore_ascii_case(digest))
            })
        {
            return Err(koalacopy_mhl::MhlError::Invalid(format!(
                "generated MHL does not describe the verified content of {}",
                file.rel_path
            )));
        }
    }
    Ok(root.join("ascmhl").join(name))
}

fn pending_evidence(
    cfg: &OffloadJobConfig,
    root: &Path,
    relative: &str,
) -> FileDestinationEvidence {
    FileDestinationEvidence {
        destination_path: root
            .join(relative.replace('/', std::path::MAIN_SEPARATOR_STR))
            .to_string_lossy()
            .to_string(),
        verification_status: VerificationStatus::NotVerified,
        verification_method: "none".into(),
        cache_method: "not_attempted".into(),
        source_scope: Some(cfg.source_path.to_string_lossy().to_string()),
        job_id: cfg.job_id.clone(),
        outcome: TransferOutcome::Pending,
        ..FileDestinationEvidence::default()
    }
}

fn validate_target_binding(cfg: &OffloadJobConfig, index: usize) -> Result<(), EngineError> {
    if let Some(bindings) = &cfg.destination_bindings {
        let binding = bindings.get(index).ok_or_else(|| {
            EngineError::InvalidConfig("missing destination identity binding".into())
        })?;
        crate::recovery::validate_destination_binding(binding, &cfg.destinations[index].base_path)
            .map_err(|error| EngineError::DestinationBinding {
                path: cfg.destinations[index].base_path.clone(),
                reason: error.to_string(),
            })?;
    }
    Ok(())
}

fn make_historical(evidence: &mut FileDestinationEvidence) {
    evidence.outcome = TransferOutcome::Pending;
    evidence.verification_status = VerificationStatus::HistoricalUnverified;
}

fn mark_evidence_failure(
    evidence: &mut FileDestinationEvidence,
    job: &str,
    attempt: u32,
    stage: &str,
    message: String,
) {
    evidence.outcome = TransferOutcome::Failed;
    evidence.verification_status = VerificationStatus::Failed;
    evidence.verification_method = "none".into();
    evidence.cache_bypassed = false;
    evidence.cache_method = "not_verified".into();
    evidence.verified_at = None;
    evidence.hashes.clear();
    evidence.job_id = job.into();
    evidence.attempt = attempt;
    evidence.error_stage = Some(stage.into());
    evidence.error = Some(message);
}

fn global_error_stage(error: &EngineError) -> &'static str {
    match error {
        EngineError::Cancelled => "cancelled",
        EngineError::Store(_) => "state_store",
        EngineError::InvalidConfig(_) | EngineError::NoDestinations => "configuration",
        _ => "source",
    }
}

fn persist_observation(
    store: Option<&StateStore>,
    cfg: &OffloadJobConfig,
    entry: &ScannedFileEntry,
    root: &Path,
    evidence: &FileDestinationEvidence,
    source_hashes: &HashDigestMap,
) -> Result<(), EngineError> {
    if let Some(st) = store {
        let mut current = evidence.clone();
        current.job_id = cfg.job_id.clone();
        st.record_file_evidence(
            &cfg.source_path.to_string_lossy(),
            &PendingCheckpoint {
                dest_root: root.to_string_lossy().to_string(),
                rel_path: entry.rel_path.clone(),
                size_bytes: entry.size_bytes,
                mtime_secs: entry.mtime_unix_secs,
                hashes: source_hashes.clone(),
            },
            &current,
        )?;
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn persist_target_failure(
    store: Option<&StateStore>,
    cfg: &OffloadJobConfig,
    entry: &ScannedFileEntry,
    root: &Path,
    allow_write: bool,
    attempt: u32,
    stage: &str,
    error: &EngineError,
    source_hashes: &HashDigestMap,
) -> Result<(), EngineError> {
    let mut evidence = pending_evidence(cfg, root, &entry.rel_path);
    mark_evidence_failure(
        &mut evidence,
        &cfg.job_id,
        attempt,
        stage,
        error.to_string(),
    );
    if !allow_write
        && matches!(
            error,
            EngineError::Io(_) | EngineError::DestinationBinding { .. }
        )
    {
        make_historical(&mut evidence);
        evidence.error_stage = Some("read_only_recheck".into());
    }
    persist_observation(store, cfg, entry, root, &evidence, source_hashes)
}

fn combine_outcomes(outcomes: impl Iterator<Item = TransferOutcome>) -> TransferOutcome {
    let values: Vec<_> = outcomes.collect();
    if !values.is_empty()
        && values
            .iter()
            .all(|value| *value == TransferOutcome::Completed)
    {
        TransferOutcome::Completed
    } else if values.iter().any(|value| {
        matches!(
            value,
            TransferOutcome::Completed | TransferOutcome::PartialSuccess
        )
    }) {
        TransferOutcome::PartialSuccess
    } else if values.contains(&TransferOutcome::Failed) {
        TransferOutcome::Failed
    } else if values.contains(&TransferOutcome::Cancelled) {
        TransferOutcome::Cancelled
    } else {
        TransferOutcome::Pending
    }
}

fn refresh_file_summary(file: &mut FileTransferRecord) {
    file.outcome = combine_outcomes(file.destinations.iter().map(|evidence| evidence.outcome));
    file.verification_status = weakest_status(
        file.destinations
            .iter()
            .map(|evidence| evidence.verification_status),
    );
    file.verified = file.outcome == TransferOutcome::Completed
        && file.verification_status == VerificationStatus::ReadbackVerified;
    let errors: Vec<_> = file
        .destinations
        .iter()
        .filter_map(|evidence| evidence.error.as_deref())
        .collect();
    file.error = (!errors.is_empty()).then(|| errors.join("; "));
}

fn refresh_report_summaries(report: &mut OffloadJobReport) {
    for index in 0..report.destinations.len() {
        let target = &mut report.destinations[index];
        target.outcome = combine_outcomes(
            report
                .files
                .iter()
                .filter_map(|file| file.destinations.get(index))
                .map(|evidence| evidence.outcome),
        );
        target.verification_status = weakest_status(
            report
                .files
                .iter()
                .filter_map(|file| file.destinations.get(index))
                .map(|evidence| evidence.verification_status),
        );
        target.status = target.verification_status.as_str().into();
        target.cache_bypassed = !report.files.is_empty()
            && report.files.iter().all(|file| {
                file.destinations.get(index).is_some_and(|evidence| {
                    evidence.outcome == TransferOutcome::Completed && evidence.cache_bypassed
                })
            });
        target.error = report
            .files
            .iter()
            .filter_map(|file| file.destinations.get(index))
            .find_map(|evidence| evidence.error.clone());
    }
    report.outcome = combine_outcomes(report.destinations.iter().map(|target| target.outcome));
    report.verification_status =
        weakest_status(report.files.iter().map(|file| file.verification_status));
    report.errors = report
        .destinations
        .iter()
        .filter_map(|target| {
            target
                .error
                .as_ref()
                .map(|error| format!("{}: {error}", target.label))
        })
        .collect();
}

fn update_target_telemetry(report: &OffloadJobReport, control: &JobControlAndTelemetry) {
    for (summary, counter) in report.destinations.iter().zip(&control.dest_counters) {
        if let Ok(mut value) = counter.outcome.write() {
            *value = summary.outcome;
        }
        if let Ok(mut value) = counter.verification_status.write() {
            *value = summary.verification_status;
        }
        if let Ok(mut value) = counter.error.write() {
            *value = summary.error.clone();
        }
    }
}

fn update_file_telemetry(file: &FileTransferRecord, control: &JobControlAndTelemetry) {
    for (evidence, counter) in file.destinations.iter().zip(&control.dest_counters) {
        let completed = counter.completed_files.load(Ordering::Relaxed);
        if let Ok(mut outcome) = counter.outcome.write() {
            if evidence.outcome == TransferOutcome::Failed {
                *outcome = if completed > 0 {
                    TransferOutcome::PartialSuccess
                } else {
                    TransferOutcome::Failed
                };
            } else if evidence.outcome == TransferOutcome::Completed {
                if completed == control.total_files {
                    *outcome = TransferOutcome::Completed;
                } else if matches!(
                    *outcome,
                    TransferOutcome::Failed | TransferOutcome::PartialSuccess
                ) {
                    *outcome = TransferOutcome::PartialSuccess;
                }
            }
        }
        if evidence.outcome == TransferOutcome::Failed
            || evidence.verification_status == VerificationStatus::HistoricalUnverified
            || completed == control.total_files
        {
            if let Ok(mut status) = counter.verification_status.write() {
                *status = evidence.verification_status;
            }
        }
        if evidence.error.is_some() {
            if let Ok(mut error) = counter.error.write() {
                *error = evidence.error.clone();
            }
        }
    }
}

fn add_delivery_error(report: &mut OffloadJobReport, index: usize, message: String) {
    report.destinations[index].delivery_status = DeliveryStatus::Failed;
    if !report.destinations[index]
        .delivery_errors
        .contains(&message)
    {
        report.destinations[index].delivery_errors.push(message);
    }
}

fn refresh_delivery_summary(report: &mut OffloadJobReport) {
    report.delivery_errors = report
        .destinations
        .iter()
        .flat_map(|target| {
            target
                .delivery_errors
                .iter()
                .map(|error| format!("{}: {error}", target.label))
        })
        .collect();
    report.delivery_status = if report
        .destinations
        .iter()
        .any(|target| target.delivery_status == DeliveryStatus::Failed)
    {
        DeliveryStatus::Failed
    } else if report
        .destinations
        .iter()
        .any(|target| target.delivery_status == DeliveryStatus::Pending)
    {
        DeliveryStatus::Pending
    } else if report
        .destinations
        .iter()
        .any(|target| target.delivery_status == DeliveryStatus::Completed)
    {
        DeliveryStatus::Completed
    } else {
        DeliveryStatus::NotRequested
    };
}
fn weakest_status(statuses: impl Iterator<Item = VerificationStatus>) -> VerificationStatus {
    statuses
        .min_by_key(|status| match status {
            VerificationStatus::Failed => 0,
            VerificationStatus::HistoricalUnverified => 1,
            VerificationStatus::NotVerified => 2,
            VerificationStatus::StreamVerified => 3,
            VerificationStatus::ReadbackVerified => 4,
        })
        .unwrap_or(VerificationStatus::NotVerified)
}

fn source_changed(entry: &ScannedFileEntry, reason: impl Into<String>) -> EngineError {
    EngineError::SourceChanged {
        rel_path: entry.rel_path.clone(),
        reason: reason.into(),
    }
}

fn validate_mhl_paths(root: &Path) -> Result<(), EngineError> {
    let directory = root.join("ascmhl");
    let chain = directory.join("ascmhl_chain.xml");
    reject_link_components(&chain).map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
    if chain.is_file() {
        for entry in parse_chain_file(&chain)? {
            let path = Path::new(&entry.file_name);
            if entry.file_name.is_empty()
                || entry.file_name.contains(['/', '\\'])
                || path.components().count() != 1
                || !matches!(path.components().next(), Some(Component::Normal(_)))
            {
                return Err(EngineError::UnsafeDestination(
                    "MHL generation reference is not a safe local file name".into(),
                ));
            }
            reject_link_components(&directory.join(path))
                .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
        }
    }
    Ok(())
}

fn precheck_artifact_paths(
    cfg: &OffloadJobConfig,
    root: &Path,
    report_roll: &str,
) -> Result<(), EngineError> {
    let mut paths = Vec::new();
    if cfg.generate_asc_mhl {
        validate_mhl_paths(root)?;
        paths.push(root.join("ascmhl"));
        paths.push(root.join("ascmhl/ascmhl_chain.xml"));
        // A newly chosen generation filename can coincide with an existing entry.
        // Check every existing artifact, including files not named in the chain.
        if root.join("ascmhl").is_dir() {
            for entry in fs::read_dir(root.join("ascmhl"))? {
                paths.push(entry?.path());
            }
        }
    }
    if cfg.export_html_report || cfg.export_csv_report {
        paths.push(root.join("_koalacopy_reports"));
    }
    if cfg.export_html_report {
        paths.push(
            root.join("_koalacopy_reports")
                .join(format!("offload_{report_roll}.html")),
        );
    }
    if cfg.export_csv_report {
        paths.push(
            root.join("_koalacopy_reports")
                .join(format!("offload_{report_roll}.csv")),
        );
    }
    for path in paths {
        validate_destination_path(&cfg.source_path, root, &path)
            .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
        reject_hardlinked_file(&path).map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
    }
    Ok(())
}

fn send_to_writer(
    sender: &crossbeam_channel::Sender<WriteMessage>,
    mut message: WriteMessage,
    control: &JobControlAndTelemetry,
) -> Result<(), EngineError> {
    loop {
        if control.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        match sender.send_timeout(message, Duration::from_millis(50)) {
            Ok(()) => return Ok(()),
            Err(SendTimeoutError::Timeout(returned)) => message = returned,
            Err(SendTimeoutError::Disconnected(_)) => {
                return Err(EngineError::Io(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "destination writer stopped before complete stream",
                )))
            }
        }
    }
}

fn destination_writer(
    mut file: File,
    receiver: Receiver<WriteMessage>,
    cfg: &OffloadJobConfig,
    control: &JobControlAndTelemetry,
    index: usize,
    expected_size: u64,
    mtime: std::time::SystemTime,
    fault: &dyn FaultInjector,
    relative_path: &str,
    attempt: u32,
) -> Result<(), EngineError> {
    let mut bytes = 0u64;
    let mut hasher = (cfg.verify_mode == VerifyMode::InFlightStream)
        .then(|| MultiHasher::new(&cfg.algorithms))
        .transpose()?;
    loop {
        if control.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        match receiver.recv_timeout(Duration::from_millis(50)) {
            Ok(WriteMessage::Data(chunk)) => {
                fault.before_destination_chunk(index, relative_path, attempt, bytes)?;
                bytes += chunk.len() as u64;
                if bytes > expected_size {
                    return Err(EngineError::Io(std::io::Error::other(
                        "source exceeded scanned size",
                    )));
                }
                file.write_all(&chunk)?;
                if let Some(h) = &mut hasher {
                    h.update(&chunk);
                }
                control.dest_counters[index]
                    .bytes_written
                    .fetch_add(chunk.len() as u64, Ordering::Relaxed);
            }
            Ok(WriteMessage::Complete { size, hashes }) => {
                if bytes != expected_size || size != bytes || file.metadata()?.len() != bytes {
                    return Err(EngineError::Io(std::io::Error::other(
                        "incomplete destination stream",
                    )));
                }
                if hasher.is_some_and(|h| h.finalize() != hashes) {
                    return Err(EngineError::Io(std::io::Error::other(
                        "source and destination stream hashes differ",
                    )));
                }
                if let Err(error) = file.set_modified(mtime) {
                    tracing::warn!(target_index=index, relative_path, %error, "destination filesystem could not preserve the source modification time; content verification remains required");
                } else if file.metadata()?.modified()? != mtime {
                    tracing::warn!(target_index=index, relative_path, "destination filesystem rounded or could not represent the source modification time; actual destination identity will be recorded");
                }
                sync_file_physical(&file)?;
                return Ok(());
            }
            Err(crossbeam_channel::RecvTimeoutError::Timeout) => continue,
            Err(crossbeam_channel::RecvTimeoutError::Disconnected) => {
                return Err(EngineError::Io(std::io::Error::other(
                    "source stream disconnected without completion confirmation",
                )));
            }
        }
    }
}

struct TargetFailure {
    index: usize,
    stage: &'static str,
    error: EngineError,
    retryable: bool,
    unavailable: bool,
}

#[derive(Default)]
struct FileAttemptResult {
    source_hashes: Option<HashDigestMap>,
    completed: Vec<(usize, FileDestinationEvidence)>,
    failed: Vec<TargetFailure>,
    global_error: Option<EngineError>,
}

impl FileAttemptResult {
    fn fail(&mut self, index: usize, stage: &'static str, error: EngineError) {
        let retryable = matches!(
            error,
            EngineError::Io(_) | EngineError::ReadbackMismatch { .. }
        );
        let unavailable = matches!(
            error,
            EngineError::Io(_) | EngineError::DestinationBinding { .. }
        );
        self.failed.push(TargetFailure {
            index,
            stage,
            error,
            retryable,
            unavailable,
        });
    }
}

struct VerifiedDestination {
    status: VerificationStatus,
    bypassed: bool,
    cache_method: String,
    identity: FileIdentity,
    guard: File,
}

fn source_read_error(entry: &ScannedFileEntry, error: impl ToString) -> EngineError {
    EngineError::SourceRead {
        rel_path: entry.rel_path.clone(),
        reason: error.to_string(),
    }
}

fn source_prefetch_devices_are_independent(devices: &[koalacopy_report::DeviceEvidence]) -> bool {
    if devices.len() < 2
        || devices
            .iter()
            .any(|device| !device.has_known_physical_identity())
    {
        return false;
    }
    let groups = koalacopy_report::physical_device_components(&devices.iter().collect::<Vec<_>>());
    groups[1..].iter().all(|group| *group != groups[0])
}

fn source_prefetch_reason(
    cfg: &OffloadJobConfig,
    destinations: &[(String, PathBuf)],
    report: &OffloadJobReport,
    fault: &dyn FaultInjector,
) -> Option<String> {
    if cfg.mobile_memory_profile || cfg.verify_mode != VerifyMode::FullReadback {
        return Some("read-ahead is limited to desktop full-readback tasks".into());
    }
    if !fault.supports_source_prefetch() {
        return Some("synchronous source hooks are active".into());
    }
    let Some(scope) = report.source_scope_evidence.as_ref() else {
        return Some("source device evidence is unavailable".into());
    };
    let source = scope.source_device.clone();
    let mut devices = vec![source];
    for ((_, path), destination) in destinations.iter().zip(&cfg.destinations) {
        // Base paths may not exist yet; topology resolves the actual volume.
        let probe = if path.exists() {
            path
        } else {
            &destination.base_path
        };
        devices.push(crate::safety::device_evidence(
            koalacopy_vfs::inspect_device_topology(probe),
        ));
    }
    if source_prefetch_devices_are_independent(&devices) {
        None
    } else {
        Some("source and every target must have proven separate physical-device groups; shared or unknown storage stays synchronous".into())
    }
}

fn plan_destination(
    entry: &ScannedFileEntry,
    root: &Path,
    cfg: &OffloadJobConfig,
    allow_write: bool,
) -> Result<(PlannedDestination, Option<File>), EngineError> {
    let final_path = root.join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR));
    validate_destination_path(&cfg.source_path, root, &final_path)
        .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
    validate_destination_path(&entry.abs_path, root, &final_path)
        .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
    let existing_identity = match capture_file_identity(&final_path) {
        Ok(identity) => {
            if !final_path.is_file() {
                return Err(EngineError::ConflictMismatch {
                    dest_file: final_path,
                });
            }
            Some(identity)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound && allow_write => None,
        Err(error) => return Err(error.into()),
    };
    let (temporary, file) = if allow_write
        && (existing_identity.is_none() || cfg.conflict_policy == ConflictPolicy::Overwrite)
    {
        let parent = final_path
            .parent()
            .ok_or_else(|| EngineError::UnsafeDestination("output has no parent".into()))?;
        fs::create_dir_all(parent)?;
        validate_destination_path(&cfg.source_path, root, &final_path)
            .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
        let path = parent.join(format!(".koalacopy.{}.part", Uuid::new_v4()));
        let file = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&path)?;
        let identity = capture_open_file_identity(&file)?;
        (Some(OwnedTemporary { path, identity }), Some(file))
    } else {
        (None, None)
    };
    Ok((
        PlannedDestination {
            final_path,
            existing_identity,
            temporary,
        },
        file,
    ))
}

fn verify_destination(
    plan: &PlannedDestination,
    index: usize,
    entry: &ScannedFileEntry,
    cfg: &OffloadJobConfig,
    pool: &BufferPool,
    control: &JobControlAndTelemetry,
    hashes: &HashDigestMap,
) -> Result<VerifiedDestination, EngineError> {
    if control.is_cancelled() {
        return Err(EngineError::Cancelled);
    }
    let path = plan
        .temporary
        .as_ref()
        .map(|temp| temp.path.as_path())
        .unwrap_or(&plan.final_path);
    let guard = if plan.temporary.is_some() {
        protect_file_for_commit(path)?
    } else {
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(0x1 | 0x4);
        }
        options.open(path)?
    };
    let before = capture_file_identity(path)?;
    if capture_open_file_identity(&guard)? != before
        || (plan.temporary.is_none() && plan.existing_identity.as_ref() != Some(&before))
    {
        return Err(EngineError::DestinationChanged {
            dest_file: plan.final_path.clone(),
        });
    }
    if before.len != entry.size_bytes {
        return Err(if plan.temporary.is_none() {
            EngineError::ConflictMismatch {
                dest_file: plan.final_path.clone(),
            }
        } else {
            EngineError::ReadbackMismatch {
                dest_file: plan.final_path.clone(),
            }
        });
    }
    let (status, bypassed, cache_method) =
        if cfg.verify_mode == VerifyMode::FullReadback || plan.temporary.is_none() {
            let readback = compute_readback_hashes_with_control(
                path,
                &cfg.algorithms,
                pool.chunk_capacity(),
                |n| {
                    control.dest_counters[index]
                        .bytes_verified
                        .fetch_add(n as u64, Ordering::Relaxed);
                },
                || control.is_cancelled(),
            )
            .map_err(|error| {
                if control.is_cancelled() {
                    EngineError::Cancelled
                } else {
                    match error {
                        koalacopy_vfs::UncachedIoError::Io(error) => EngineError::Io(error),
                        koalacopy_vfs::UncachedIoError::Hash(error) => EngineError::Hash(error),
                    }
                }
            })?;
            if readback.bytes_read != entry.size_bytes || &readback.digests != hashes {
                return Err(if plan.temporary.is_none() {
                    EngineError::ConflictMismatch {
                        dest_file: plan.final_path.clone(),
                    }
                } else {
                    EngineError::ReadbackMismatch {
                        dest_file: plan.final_path.clone(),
                    }
                });
            }
            (
                VerificationStatus::ReadbackVerified,
                readback.cache_bypassed,
                readback.cache_method.to_string(),
            )
        } else {
            (
                if cfg.verify_mode == VerifyMode::InFlightStream {
                    VerificationStatus::StreamVerified
                } else {
                    VerificationStatus::NotVerified
                },
                false,
                "not_attempted".into(),
            )
        };
    let after = capture_file_identity(path)?;
    if before != after {
        return Err(EngineError::DestinationChanged {
            dest_file: plan.final_path.clone(),
        });
    }
    if plan.temporary.is_none() {
        control.dest_counters[index]
            .bytes_written
            .fetch_add(entry.size_bytes, Ordering::Relaxed);
    }
    Ok(VerifiedDestination {
        status,
        bypassed,
        cache_method,
        identity: after,
        guard,
    })
}

#[allow(clippy::too_many_arguments)]
fn commit_destination(
    plan: &PlannedDestination,
    checked: VerifiedDestination,
    index: usize,
    entry: &ScannedFileEntry,
    root: &Path,
    cfg: &OffloadJobConfig,
    hashes: &HashDigestMap,
    source_identity: &FileIdentity,
    attempt: u32,
    fault: &dyn FaultInjector,
) -> Result<FileDestinationEvidence, EngineError> {
    validate_target_binding(cfg, index)?;
    if let Some(temp) = &plan.temporary {
        fault.before_destination_commit(
            index,
            &entry.rel_path,
            attempt,
            &temp.path,
            &plan.final_path,
        );
        if capture_file_identity(&entry.abs_path)
            .map_err(|error| source_read_error(entry, error))?
            != *source_identity
        {
            return Err(source_changed(
                entry,
                "source changed during destination publication",
            ));
        }
        validate_target_binding(cfg, index)?;
        validate_destination_path(&cfg.source_path, root, &plan.final_path)
            .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
        validate_destination_path(&entry.abs_path, root, &plan.final_path)
            .map_err(|e| EngineError::UnsafeDestination(e.to_string()))?;
        if capture_file_identity(&temp.path)? != checked.identity {
            return Err(EngineError::DestinationChanged {
                dest_file: temp.path.clone(),
            });
        }
        let result = if let Some(previous) = &plan.existing_identity {
            commit_replace_if_unchanged_guarded(
                &temp.path,
                &plan.final_path,
                previous,
                &checked.guard,
            )
        } else {
            commit_new_file_no_replace_guarded(&temp.path, &plan.final_path, &checked.guard)
        };
        result.map_err(|error| match error.kind() {
            std::io::ErrorKind::AlreadyExists => EngineError::ConflictMismatch {
                dest_file: plan.final_path.clone(),
            },
            std::io::ErrorKind::InvalidData => EngineError::DestinationChanged {
                dest_file: plan.final_path.clone(),
            },
            _ => EngineError::Io(error),
        })?;
    } else if capture_file_identity(&plan.final_path)? != checked.identity {
        return Err(EngineError::DestinationChanged {
            dest_file: plan.final_path.clone(),
        });
    }
    let identity = capture_file_identity(&plan.final_path)?;
    if identity != capture_open_file_identity(&checked.guard)?
        || identity.len != checked.identity.len
        || !identity.has_same_modified_time(&checked.identity)
    {
        return Err(EngineError::DestinationChanged {
            dest_file: plan.final_path.clone(),
        });
    }
    Ok(FileDestinationEvidence {
        destination_path: plan.final_path.to_string_lossy().to_string(),
        verification_status: checked.status,
        verification_method: match checked.status {
            VerificationStatus::ReadbackVerified => "destination_readback",
            VerificationStatus::StreamVerified => "source_stream_hash",
            _ => "none",
        }
        .into(),
        cache_bypassed: checked.bypassed,
        cache_method: checked.cache_method,
        hashes: if checked.status == VerificationStatus::NotVerified {
            HashDigestMap::new()
        } else {
            hashes.clone()
        },
        verified_at: (checked.status != VerificationStatus::NotVerified).then(Utc::now),
        attempt,
        source_identity: Some(
            serde_json::to_string(source_identity).expect("file identity serializes"),
        ),
        source_scope: Some(cfg.source_path.to_string_lossy().to_string()),
        destination_identity: Some(
            serde_json::to_string(&identity).expect("file identity serializes"),
        ),
        job_id: cfg.job_id.clone(),
        error: None,
        error_stage: None,
        outcome: TransferOutcome::Completed,
    })
}

#[allow(clippy::too_many_arguments)]
fn copy_file_attempt<F>(
    entry: &ScannedFileEntry,
    destinations: &[(String, PathBuf)],
    cfg: &OffloadJobConfig,
    pool: &BufferPool,
    control: &Arc<JobControlAndTelemetry>,
    store: Option<&StateStore>,
    historical_hashes: &[&HashDigestMap],
    source_mhl_record: Option<&MhlFileRecord>,
    observed_source_hashes: &mut Option<HashDigestMap>,
    durable_identity: Option<&str>,
    active: &[usize],
    allow_write: &[bool],
    fault: &dyn FaultInjector,
    attempt: u32,
    mut prefetched: Option<&mut PrefetchedFile>,
    on_telemetry: &mut F,
) -> FileAttemptResult
where
    F: FnMut(TelemetrySnapshot),
{
    let mut result = FileAttemptResult::default();
    let source_identity = match capture_file_identity(&entry.abs_path) {
        Ok(identity) => identity,
        Err(error) => {
            result.global_error = Some(source_read_error(entry, error));
            return result;
        }
    };
    if let Some(file) = &prefetched {
        if file.entry().abs_path != entry.abs_path
            || file.identity() != &source_identity
            || file.validate_unchanged().is_err()
        {
            result.global_error = Some(source_changed(
                entry,
                "prefetched source identity changed before consumption",
            ));
            return result;
        }
    }
    if let Some(encoded) = durable_identity {
        match serde_json::from_str::<FileIdentity>(encoded) {
            Ok(expected) if expected == source_identity => {}
            _ => {
                result.global_error = Some(source_changed(
                    entry,
                    "source file identity no longer matches the durable queue snapshot",
                ));
                return result;
            }
        }
    }
    if source_identity.len != entry.size_bytes
        || !source_identity.matches_unix_modified_time(entry.mtime_unix_secs, entry.mtime_nanos)
    {
        result.global_error = Some(source_changed(entry, "source metadata changed after scan"));
        return result;
    }
    let mtime =
        match koalacopy_vfs::system_time_from_unix_parts(entry.mtime_unix_secs, entry.mtime_nanos) {
            Ok(value) => value,
            Err(error) => {
                result.global_error = Some(source_read_error(entry, error));
                return result;
            }
        };
    let mut plans: Vec<Option<PlannedDestination>> =
        (0..destinations.len()).map(|_| None).collect();
    let mut output_files = Vec::new();
    for index in active {
        match validate_target_binding(cfg, *index).and_then(|_| {
            plan_destination(entry, &destinations[*index].1, cfg, allow_write[*index])
        }) {
            Ok((plan, file)) => {
                plans[*index] = Some(plan);
                if let Some(file) = file {
                    output_files.push((*index, file));
                }
            }
            Err(error) => {
                if let Err(store_error) = persist_target_failure(
                    store,
                    cfg,
                    entry,
                    &destinations[*index].1,
                    allow_write[*index],
                    attempt,
                    "prepare",
                    &error,
                    &HashDigestMap::new(),
                ) {
                    result.global_error = Some(store_error);
                    return result;
                }
                result.fail(*index, "prepare", error);
            }
        }
    }
    if plans.iter().all(Option::is_none) {
        return result;
    }
    let mut failed_writers = std::collections::HashSet::new();
    let source_result = std::thread::scope(|scope| {
        let mut senders = Vec::new();
        let mut writers = Vec::new();
        for (index, file) in output_files {
            let (tx, rx) = bounded::<WriteMessage>(16);
            senders.push((index, Some(tx)));
            writers.push((
                index,
                scope.spawn(move || {
                    destination_writer(
                        file,
                        rx,
                        cfg,
                        control,
                        index,
                        entry.size_bytes,
                        mtime,
                        fault,
                        &entry.rel_path,
                        attempt,
                    )
                }),
            ));
        }
        let read_result = (|| -> Result<HashDigestMap, EngineError> {
            let mut input = if prefetched.is_none() {
                let mut options = fs::OpenOptions::new();
                options.read(true);
                #[cfg(windows)]
                {
                    use std::os::windows::fs::OpenOptionsExt;
                    options.share_mode(0x1);
                }
                Some(
                    options
                        .open(&entry.abs_path)
                        .map_err(|error| source_read_error(entry, error))?,
                )
            } else {
                None
            };
            let source_guard = prefetched
                .as_ref()
                .map(|file| file.guard())
                .or(input.as_ref())
                .expect("source reader has an identity guard");
            if capture_open_file_identity(source_guard)
                .map_err(|error| source_read_error(entry, error))?
                != source_identity
            {
                return Err(source_changed(
                    entry,
                    "source path was substituted before opening",
                ));
            }
            let mut hasher = MultiHasher::new(&cfg.algorithms)?;
            let mut bytes = 0u64;
            let mut last_emit = Instant::now();
            loop {
                if control.is_cancelled() {
                    return Err(EngineError::Cancelled);
                }
                fault
                    .before_source_read(&entry.abs_path, bytes, attempt)
                    .map_err(|error| source_read_error(entry, error))?;
                let chunk = if let Some(file) = &mut prefetched {
                    match file.read_next().map_err(|error| {
                        if control.is_cancelled() {
                            EngineError::Cancelled
                        } else {
                            source_read_error(entry, error)
                        }
                    })? {
                        Some(chunk) => chunk,
                        None => break,
                    }
                } else {
                    let mut buffer = pool
                        .checkout_with_control(|| control.is_cancelled())
                        .ok_or(EngineError::Cancelled)?;
                    let count = input
                        .as_mut()
                        .expect("synchronous source handle")
                        .read(buffer.as_mut_capacity_slice())
                        .map_err(|error| source_read_error(entry, error))?;
                    if count == 0 {
                        break;
                    }
                    control
                        .source_io_bytes_read
                        .fetch_add(count as u64, Ordering::Relaxed);
                    buffer.set_len(count);
                    buffer.freeze()
                };
                let count = chunk.len();
                bytes += count as u64;
                if bytes > entry.size_bytes {
                    return Err(source_changed(entry, "source grew during read"));
                }
                hasher.update(&chunk);
                for (index, sender) in &mut senders {
                    if let Some(tx) = sender.as_ref() {
                        if let Err(error) =
                            send_to_writer(tx, WriteMessage::Data(chunk.clone()), control)
                        {
                            if matches!(error, EngineError::Cancelled) {
                                return Err(error);
                            }
                            // A failed writer is removed from fan-out; the remaining targets still receive the full source stream.
                            sender.take();
                            failed_writers.insert(*index);
                            persist_target_failure(
                                store,
                                cfg,
                                entry,
                                &destinations[*index].1,
                                allow_write[*index],
                                attempt,
                                "write",
                                &error,
                                &HashDigestMap::new(),
                            )?;
                        }
                    }
                }
                control
                    .source_bytes_read
                    .fetch_add(count as u64, Ordering::Relaxed);
                if last_emit.elapsed() >= Duration::from_millis(100) {
                    on_telemetry(control.snapshot());
                    last_emit = Instant::now();
                }
            }
            if bytes != entry.size_bytes {
                return Err(source_changed(
                    entry,
                    "source ended before its scanned size",
                ));
            }
            if capture_file_identity(&entry.abs_path)
                .map_err(|error| source_read_error(entry, error))?
                != source_identity
            {
                return Err(source_changed(
                    entry,
                    "source identity or metadata changed during read",
                ));
            }
            let hashes = hasher.finalize();
            if let Some(record) = source_mhl_record {
                if record.size_bytes != bytes || record.hashes.is_empty()
                    || record.hashes.iter().any(|(algorithm, digest)| {
                        !hashes.get(algorithm).is_some_and(|actual| actual.eq_ignore_ascii_case(digest))
                    })
                {
                    return Err(EngineError::SourceChainCorrupted {
                        rel_path: entry.rel_path.clone(),
                        reason: "copied source stream differs from the MHL record".into(),
                    });
                }
            }
            if observed_source_hashes.as_ref().is_some_and(|old| {
                old.iter().any(|(algorithm, digest)| {
                    !hashes
                        .get(algorithm)
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(digest))
                })
            }) {
                return Err(source_changed(
                    entry,
                    "source content differs from this task's earlier snapshot",
                ));
            }
            for old in historical_hashes {
                for (algorithm, digest) in *old {
                    if !hashes
                        .get(algorithm)
                        .is_some_and(|actual| actual.eq_ignore_ascii_case(digest))
                    {
                        return Err(source_changed(
                            entry,
                            format!("{algorithm} differs from saved source snapshot"),
                        ));
                    }
                }
            }
            validate_cascade_hashes(cfg, entry, bytes, &hashes)?;
            *observed_source_hashes = Some(hashes.clone());
            for (index, sender) in &mut senders {
                if let Some(tx) = sender.as_ref() {
                    if let Err(error) = send_to_writer(
                        tx,
                        WriteMessage::Complete {
                            size: bytes,
                            hashes: hashes.clone(),
                        },
                        control,
                    ) {
                        if matches!(error, EngineError::Cancelled) {
                            return Err(error);
                        }
                        sender.take();
                        failed_writers.insert(*index);
                        persist_target_failure(
                            store,
                            cfg,
                            entry,
                            &destinations[*index].1,
                            allow_write[*index],
                            attempt,
                            "write",
                            &error,
                            &hashes,
                        )?;
                    }
                }
            }
            Ok(hashes)
        })();
        drop(senders);
        let mut writers: Vec<_> = writers.into_iter().map(Some).collect();
        while writers.iter().any(Option::is_some) {
            for slot in &mut writers {
                if !slot
                    .as_ref()
                    .is_some_and(|(_, writer)| writer.is_finished())
                {
                    continue;
                }
                let (index, writer) = slot.take().expect("finished writer exists");
                let written = writer.join().unwrap_or_else(|_| {
                    Err(EngineError::Io(std::io::Error::other(
                        "destination writer panicked",
                    )))
                });
                if let Err(error) = written {
                    failed_writers.insert(index);
                    if let Ok(hashes) = &read_result {
                        if !matches!(error, EngineError::Cancelled) {
                            if let Err(store_error) = persist_target_failure(
                                store,
                                cfg,
                                entry,
                                &destinations[index].1,
                                allow_write[index],
                                attempt,
                                "write",
                                &error,
                                hashes,
                            ) {
                                result.global_error.get_or_insert(store_error);
                            }
                            result.fail(index, "write", error);
                        }
                    }
                }
            }
            if writers.iter().any(Option::is_some) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        read_result
    });
    let hashes = match source_result {
        Ok(hashes) => hashes,
        Err(error) => {
            result.global_error = Some(error);
            return result;
        }
    };
    result.source_hashes = Some(hashes.clone());
    if result.global_error.is_some() {
        return result;
    }
    for index in &failed_writers {
        plans[*index] = None;
    }
    for (index, plan) in plans.iter().enumerate() {
        if let Some(temp) = plan.as_ref().and_then(|plan| plan.temporary.as_ref()) {
            fault.after_destination_write(index, &entry.rel_path, attempt, &temp.path);
        }
    }
    control.set_phase(JobPhase::Verifying);
    on_telemetry(control.snapshot());
    let verified = std::thread::scope(|scope| {
        let mut handles: Vec<_> = plans
            .iter()
            .enumerate()
            .filter_map(|(index, plan)| {
                plan.as_ref().map(|plan| {
                    let hashes = &hashes;
                    Some((
                        index,
                        scope.spawn(move || {
                            verify_destination(plan, index, entry, cfg, pool, control, hashes)
                        }),
                    ))
                })
            })
            .collect();
        let mut last_emit = Instant::now();
        let mut finished = Vec::new();
        while handles.iter().any(Option::is_some) {
            for slot in &mut handles {
                if !slot
                    .as_ref()
                    .is_some_and(|(_, handle)| handle.is_finished())
                {
                    continue;
                }
                let (index, handle) = slot.take().expect("finished verifier exists");
                let checked = handle.join().unwrap_or_else(|_| {
                    Err(EngineError::Io(std::io::Error::other(
                        "verification worker panicked",
                    )))
                });
                if let Err(error) = &checked {
                    if !matches!(error, EngineError::Cancelled) {
                        if let Err(store_error) = persist_target_failure(
                            store,
                            cfg,
                            entry,
                            &destinations[index].1,
                            allow_write[index],
                            attempt,
                            "verify",
                            error,
                            &hashes,
                        ) {
                            result.global_error.get_or_insert(store_error);
                        }
                    }
                }
                finished.push((index, checked));
            }
            if last_emit.elapsed() >= Duration::from_millis(100) {
                on_telemetry(control.snapshot());
                last_emit = Instant::now();
            }
            if handles.iter().any(Option::is_some) {
                std::thread::sleep(Duration::from_millis(1));
            }
        }
        finished
    });
    if result.global_error.is_some() {
        return result;
    }
    match capture_file_identity(&entry.abs_path) {
        Ok(current) if current == source_identity => {}
        Ok(_) => {
            result.global_error = Some(source_changed(entry, "source changed before publication"));
            return result;
        }
        Err(error) => {
            result.global_error = Some(source_read_error(entry, error));
            return result;
        }
    }
    for (index, checked) in verified {
        if control.is_cancelled() {
            result.global_error = Some(EngineError::Cancelled);
            break;
        }
        let checked = match checked {
            Ok(checked) => checked,
            Err(error) => {
                if matches!(error, EngineError::Cancelled) {
                    result.global_error = Some(error);
                    break;
                }
                result.fail(index, "verify", error);
                continue;
            }
        };
        let plan = plans[index].as_ref().expect("verified plan exists");
        match commit_destination(
            plan,
            checked,
            index,
            entry,
            &destinations[index].1,
            cfg,
            &hashes,
            &source_identity,
            attempt,
            fault,
        ) {
            Ok(evidence) => {
                result.completed.push((index, evidence.clone()));
                if let Some(st) = store {
                    if let Err(error) = st.record_file_evidence(
                        &cfg.source_path.to_string_lossy(),
                        &PendingCheckpoint {
                            dest_root: destinations[index].1.to_string_lossy().to_string(),
                            rel_path: entry.rel_path.clone(),
                            size_bytes: entry.size_bytes,
                            mtime_secs: entry.mtime_unix_secs,
                            hashes: hashes.clone(),
                        },
                        &evidence,
                    ) {
                        result.global_error = Some(EngineError::Store(error));
                        break;
                    }
                }
            }
            Err(error) => {
                if matches!(
                    error,
                    EngineError::SourceRead { .. }
                        | EngineError::SourceChanged { .. }
                        | EngineError::CascadeSourceChanged { .. }
                ) {
                    result.global_error = Some(error);
                    break;
                }
                if let Err(store_error) = persist_target_failure(
                    store,
                    cfg,
                    entry,
                    &destinations[index].1,
                    allow_write[index],
                    attempt,
                    "commit",
                    &error,
                    &hashes,
                ) {
                    result.global_error = Some(store_error);
                    break;
                }
                result.fail(index, "commit", error);
            }
        }
    }
    if result.global_error.is_none() {
        match capture_file_identity(&entry.abs_path) {
            Ok(current) if current == source_identity => {}
            Ok(_) => {
                result.global_error = Some(source_changed(
                    entry,
                    "source changed before the file completed",
                ))
            }
            Err(error) => result.global_error = Some(source_read_error(entry, error)),
        }
    }
    result
}
fn precheck_destinations(
    source_path: &Path,
    resolved_dests: &[(String, PathBuf)],
    files: &[ScannedFileEntry],
    conflict_policy: ConflictPolicy,
    writes_artifacts: bool,
) -> Result<(), EngineError> {
    let src_canon = fs::canonicalize(source_path).unwrap_or_else(|_| source_path.to_path_buf());
    let max_single_file = files.iter().map(|f| f.size_bytes).max().unwrap_or(0);

    for (_, dst_root) in resolved_dests {
        let probe = nearest_existing_ancestor(dst_root);
        if let Ok(dst_canon) = fs::canonicalize(&probe) {
            if src_canon.is_dir() && dst_canon.starts_with(&src_canon) {
                return Err(EngineError::NestedDestination {
                    src: source_path.to_path_buf(),
                    dest: dst_root.clone(),
                });
            }
        }

        if let Some(vol) = volume_for_path(&probe) {
            let needed =
                destination_write_budget(dst_root, files, conflict_policy, writes_artifacts);
            if vol.available_bytes < needed {
                return Err(EngineError::InsufficientSpace {
                    dest: dst_root.clone(),
                    needed,
                    available: vol.available_bytes,
                });
            }

            if vol.file_system.eq_ignore_ascii_case("FAT32")
                || vol.file_system.eq_ignore_ascii_case("MSDOS")
            {
                if max_single_file > FAT32_MAX_FILE_BYTES {
                    let offender = files
                        .iter()
                        .find(|f| f.size_bytes > FAT32_MAX_FILE_BYTES)
                        .map(|f| f.rel_path.clone())
                        .unwrap_or_default();
                    return Err(EngineError::Fat32FileTooLarge {
                        dest: dst_root.clone(),
                        file: offender,
                        size: max_single_file,
                    });
                }
            }
        }
    }

    Ok(())
}

fn destination_write_budget(
    root: &Path,
    files: &[ScannedFileEntry],
    policy: ConflictPolicy,
    writes_artifacts: bool,
) -> u64 {
    let payload = files
        .iter()
        .filter(|entry| {
            policy == ConflictPolicy::Overwrite
                || !root
                    .join(entry.rel_path.replace('/', std::path::MAIN_SEPARATOR_STR))
                    .is_file()
        })
        .fold(0u64, |sum, entry| sum.saturating_add(entry.size_bytes));
    if payload > 0 || writes_artifacts {
        payload.saturating_add(SAFETY_HEADROOM_BYTES)
    } else {
        0
    }
}

fn nearest_existing_ancestor(path: &Path) -> PathBuf {
    let mut cur = Some(path);
    while let Some(p) = cur {
        if p.exists() {
            return p.to_path_buf();
        }
        cur = p.parent();
    }
    path.to_path_buf()
}

#[cfg(test)]
mod tests {
    use super::*;
    use koalacopy_mhl::verify_directory_against_mhl;
    use std::io::{Seek, SeekFrom};

    fn cascade_fixture() -> (tempfile::TempDir, OffloadJobConfig) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("camera");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("clip.mov"), b"original payload").unwrap();
        let upstream = OffloadJobConfig {
            source_path: source,
            destinations: vec![DestinationSpec {
                label: "Fast".into(),
                base_path: root.path().join("upstream"),
            }],
            naming_template: "Roll".into(),
            // Checksums remain available even when users disable ASC MHL and readback.
            verify_mode: VerifyMode::None,
            generate_asc_mhl: false,
            export_html_report: false,
            export_csv_report: false,
            ..OffloadJobConfig::default()
        };
        let (report, _) = run_offload_job(&upstream, None, &NoopFaultInjector, |_| {}).unwrap();
        let downstream = OffloadJobConfig {
            job_id: "cascade-regression".into(),
            source_path: PathBuf::from(&report.destinations[0].resolved_path),
            destinations: vec![DestinationSpec {
                label: "Archive".into(),
                base_path: root.path().join("downstream"),
            }],
            // Exercise algorithm inheritance as well as the payload allowlist.
            algorithms: vec![HashAlgorithm::Md5],
            cascade_source_records: Some(report.files),
            ..upstream
        };
        (root, downstream)
    }

    #[test]
    fn cascade_excludes_preexisting_media_from_upstream_directory() {
        let (root, cfg) = cascade_fixture();
        fs::write(
            cfg.source_path.join("old.mov"),
            b"unrelated previous backup",
        )
        .unwrap();
        let (report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.total_files, 1);
        assert_eq!(report.files[0].rel_path, "clip.mov");
        assert_eq!(
            fs::read(root.path().join("downstream/Roll/clip.mov")).unwrap(),
            b"original payload"
        );
        assert!(!root.path().join("downstream/Roll/old.mov").exists());
        assert!(report.files[0].hashes.contains_key(&HashAlgorithm::Xxh3));
        assert!(report.files[0].hashes.contains_key(&HashAlgorithm::Md5));
    }

    #[test]
    fn cascade_rejects_missing_required_payload_before_writing() {
        let (root, cfg) = cascade_fixture();
        fs::remove_file(cfg.source_path.join("clip.mov")).unwrap();
        let error = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap_err();
        assert!(matches!(error, EngineError::CascadeSourceChanged { .. }));
        assert!(!root.path().join("downstream/Roll/clip.mov").exists());
    }

    #[test]
    fn cascade_rejects_same_size_mutation_before_publishing_final_file() {
        let (root, cfg) = cascade_fixture();
        fs::write(cfg.source_path.join("clip.mov"), b"modified payload").unwrap();
        let error = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap_err();
        assert!(
            matches!(error, EngineError::CascadeSourceChanged { .. }),
            "{error}"
        );
        assert!(!root.path().join("downstream/Roll/clip.mov").exists());
        assert!(!root
            .path()
            .join("downstream/Roll/.koalacopy.clip.mov.part")
            .exists());
    }

    #[test]
    fn cascade_rejects_escaping_and_hashless_payload_records() {
        let (_root, mut cfg) = cascade_fixture();
        cfg.cascade_source_records.as_mut().unwrap()[0].rel_path = "../camera/clip.mov".into();
        assert!(scan_job_source(&cfg).is_err());
        cfg.cascade_source_records.as_mut().unwrap()[0].rel_path = "clip.mov".into();
        cfg.cascade_source_records.as_mut().unwrap()[0]
            .hashes
            .clear();
        assert!(scan_job_source(&cfg).is_err());
    }

    /// Simulates a silent cable/flash bit-flip on destination #1 during attempt #1 only.
    struct SingleTransientBitFlipInjector;
    impl FaultInjector for SingleTransientBitFlipInjector {
        fn after_destination_write(
            &self,
            dest_index: usize,
            rel_path: &str,
            attempt: u32,
            dest_file_path: &Path,
        ) {
            if dest_index == 1 && attempt == 1 && rel_path.ends_with("C0002.MP4") {
                if let Ok(mut f) = fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .open(dest_file_path)
                {
                    let mut byte = [0u8; 1];
                    f.seek(SeekFrom::Start(128)).unwrap();
                    f.read_exact(&mut byte).unwrap();
                    byte[0] ^= 0x01; // Flip exactly ONE single bit!
                    f.seek(SeekFrom::Start(128)).unwrap();
                    f.write_all(&byte).unwrap();
                    f.sync_all().unwrap();
                }
            }
        }
    }

    /// Simulates permanent bad flash blocks on destination #0 across all retry attempts.
    struct PermanentBitFlipInjector;
    impl FaultInjector for PermanentBitFlipInjector {
        fn after_destination_write(
            &self,
            dest_index: usize,
            _rel_path: &str,
            _attempt: u32,
            dest_file_path: &Path,
        ) {
            if dest_index == 0 {
                if let Ok(mut f) = fs::OpenOptions::new().write(true).open(dest_file_path) {
                    f.write_all(b"CORRUPT").unwrap();
                    f.sync_all().unwrap();
                }
            }
        }
    }

    #[test]
    fn transient_single_bit_flip_is_caught_and_self_healed_via_retry() {
        let src = tempfile::tempdir().unwrap();
        let dst_a = tempfile::tempdir().unwrap();
        let dst_b = tempfile::tempdir().unwrap();

        let clip_dir = src.path().join("PRIVATE").join("M4ROOT").join("CLIP");
        fs::create_dir_all(&clip_dir).unwrap();
        fs::write(clip_dir.join("C0001.MP4"), vec![0x42u8; 12_000]).unwrap();
        fs::write(clip_dir.join("C0002.MP4"), vec![0xA5u8; 25_000]).unwrap();
        fs::write(src.path().join(".DS_Store"), b"junk").unwrap();

        let store = StateStore::open_in_memory().unwrap();
        let cfg = OffloadJobConfig {
            source_path: src.path().to_path_buf(),
            destinations: vec![
                DestinationSpec {
                    label: "Work SSD".to_string(),
                    base_path: dst_a.path().to_path_buf(),
                },
                DestinationSpec {
                    label: "Shuttle HDD".to_string(),
                    base_path: dst_b.path().to_path_buf(),
                },
            ],
            naming_template: "{project}/{roll}".to_string(),
            naming_context: NamingContext {
                project: "DocuFilm".to_string(),
                roll: "A001".to_string(),
                ..NamingContext::default()
            },
            algorithms: vec![HashAlgorithm::Xxh3, HashAlgorithm::Md5],
            min_verified_copies_for_safe_format: 2,
            max_retries: 2,
            ..OffloadJobConfig::default()
        };

        let (report, ctrl) =
            run_offload_job(&cfg, Some(&store), &SingleTransientBitFlipInjector, |_| {}).unwrap();

        assert!(!report.safe_to_format);
        assert_eq!(report.total_files, 2);
        assert_eq!(
            report.detected_camera_format.as_deref(),
            Some("Sony Alpha / FX Cinema (XAVC / ARW)")
        );
        assert_eq!(ctrl.retries_triggered.load(Ordering::Relaxed), 1);

        for d in &report.destinations {
            let mhl_check = verify_directory_against_mhl(Path::new(&d.resolved_path)).unwrap();
            assert!(mhl_check.is_valid());
        }
    }

    #[test]
    fn permanent_bit_flip_aborts_job_and_quarantines_corrupt_file() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::write(src.path().join("RAW_CLIP.BRAW"), vec![0x99u8; 8192]).unwrap();

        let cfg = OffloadJobConfig {
            source_path: src.path().to_path_buf(),
            destinations: vec![DestinationSpec {
                label: "Bad Drive".to_string(),
                base_path: dst.path().to_path_buf(),
            }],
            naming_template: "Roll1".to_string(),
            max_retries: 2,
            ..OffloadJobConfig::default()
        };

        let (report, _) = run_offload_job(&cfg, None, &PermanentBitFlipInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert_eq!(report.files[0].destinations[0].attempt, 3);

        assert!(!dst.path().join("Roll1").join("RAW_CLIP.BRAW").exists());
    }

    #[test]
    fn offloads_150_files_with_parallel_destination_verification_without_deadlock() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();

        let dcim = src.path().join("DCIM").join("100MSDCF");
        fs::create_dir_all(&dcim).unwrap();
        for i in 1..=150 {
            fs::write(
                dcim.join(format!("_DSC{:04}.ARW", i)),
                vec![(i % 251) as u8; 4096 + (i % 37)],
            )
            .unwrap();
        }

        let store = StateStore::open_in_memory().unwrap();
        let cfg = OffloadJobConfig {
            source_path: src.path().to_path_buf(),
            destinations: vec![DestinationSpec {
                label: "Primary SSD".to_string(),
                base_path: dst.path().to_path_buf(),
            }],
            naming_template: "Roll_ARW".to_string(),
            mobile_memory_profile: true,
            ..OffloadJobConfig::default()
        };

        let (report, _) = run_offload_job(&cfg, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.total_files, 150);
        assert!(!report.safe_to_format);
    }

    #[test]
    fn force_reverify_detects_corruption_despite_a_saved_checkpoint() {
        let src = tempfile::tempdir().unwrap();
        let dst = tempfile::tempdir().unwrap();
        fs::write(src.path().join("clip.bin"), vec![0x42u8; 8192]).unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let cfg = OffloadJobConfig {
            source_path: src.path().to_path_buf(),
            destinations: vec![DestinationSpec {
                label: "Backup".to_string(),
                base_path: dst.path().to_path_buf(),
            }],
            naming_template: "Retry_Test".to_string(),
            generate_asc_mhl: false,
            export_html_report: false,
            export_csv_report: false,
            mobile_memory_profile: true,
            ..OffloadJobConfig::default()
        };
        let (report, _) = run_offload_job(&cfg, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert!(!report.safe_to_format);
        assert!(!store
            .load_checkpoints_for_source(&cfg.source_path.to_string_lossy())
            .unwrap()
            .is_empty());

        // Keep the source size/mtime and destination length unchanged. A normal
        // saved checkpoint matches these metadata values, but retry must read bytes.
        let destination = dst.path().join("Retry_Test").join("clip.bin");
        let corrupted = vec![0x43u8; 8192];
        fs::write(&destination, &corrupted).unwrap();
        let retry = OffloadJobConfig {
            job_id: Uuid::new_v4().to_string(),
            force_reverify: true,
            ..cfg
        };
        let (report, _) =
            run_offload_job(&retry, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert!(report.errors[0].contains("conflicts"));
        assert_eq!(fs::read(destination).unwrap(), corrupted);
    }

    #[test]
    fn configs_without_force_reverify_remain_compatible() {
        let mut value = serde_json::to_value(OffloadJobConfig::default()).unwrap();
        value.as_object_mut().unwrap().remove("force_reverify");
        let old_config: OffloadJobConfig = serde_json::from_value(value.clone()).unwrap();
        assert!(!old_config.force_reverify);
        value["force_reverify"] = serde_json::Value::Bool(true);
        let retry: OffloadJobConfig = serde_json::from_value(value).unwrap();
        assert!(retry.force_reverify);
    }

    fn p0_fixture(targets: usize) -> (tempfile::TempDir, OffloadJobConfig) {
        let root = tempfile::tempdir().unwrap();
        let source = root.path().join("source");
        fs::create_dir(&source).unwrap();
        fs::write(source.join("clip.bin"), vec![0x42; 8192]).unwrap();
        let config = OffloadJobConfig {
            source_path: source,
            destinations: (0..targets)
                .map(|i| DestinationSpec {
                    label: format!("Target {i}"),
                    base_path: root.path().join(format!("target-{i}")),
                })
                .collect(),
            naming_template: "Roll".into(),
            generate_asc_mhl: false,
            export_html_report: false,
            export_csv_report: false,
            mobile_memory_profile: true,
            ..OffloadJobConfig::default()
        };
        (root, config)
    }

    fn output_path(config: &OffloadJobConfig, target: usize) -> PathBuf {
        config.destinations[target].base_path.join("Roll/clip.bin")
    }

    fn prefetched_attempt_destinations(config: &OffloadJobConfig) -> Vec<(String, PathBuf)> {
        config
            .destinations
            .iter()
            .map(|destination| {
                (
                    destination.label.clone(),
                    destination.base_path.join("Roll"),
                )
            })
            .collect()
    }

    #[test]
    fn prefetched_attempt_rejects_wrong_file_and_saved_identity_before_target_creation() {
        let (_root, cfg) = p0_fixture(1);
        let source = cfg.source_path.join("clip.bin");
        let other = cfg.source_path.join("other.bin");
        fs::write(&other, vec![0x99; 8192]).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&other)
            .unwrap()
            .set_modified(fs::metadata(&source).unwrap().modified().unwrap())
            .unwrap();
        let entries = scan_job_source(&cfg).unwrap();
        let entry = entries
            .iter()
            .find(|entry| entry.rel_path == "clip.bin")
            .unwrap();
        let other_entry = entries
            .iter()
            .find(|entry| entry.rel_path == "other.bin")
            .unwrap();
        assert_eq!(entry.size_bytes, other_entry.size_bytes);
        assert_eq!(
            (entry.mtime_unix_secs, entry.mtime_nanos),
            (other_entry.mtime_unix_secs, other_entry.mtime_nanos)
        );
        let expected_identity = capture_file_identity(&source).unwrap();
        let other_identity = capture_file_identity(&other).unwrap();
        assert_ne!(expected_identity.stable_key(), other_identity.stable_key());
        let destinations = prefetched_attempt_destinations(&cfg);
        let store = StateStore::open_in_memory().unwrap();
        let pool = BufferPool::new(4096, 4);
        for wrong_file in [true, false] {
            let control = JobControlAndTelemetry::new(
                cfg.job_id.clone(),
                1,
                entry.size_bytes,
                destinations
                    .iter()
                    .map(|(label, root)| (label.clone(), root.to_string_lossy().into()))
                    .collect(),
            );
            let mut pipeline = SourcePrefetcher::spawn(
                vec![if wrong_file {
                    other_entry.clone()
                } else {
                    entry.clone()
                }],
                pool.clone(),
                || false,
                |_| {},
            )
            .unwrap();
            let mut file = pipeline.next_file().unwrap().unwrap();
            // Case two supplies the right path/stream but another file's saved
            // identity, despite exactly equal length and modification time.
            let saved_identity = serde_json::to_string(if wrong_file {
                &expected_identity
            } else {
                &other_identity
            })
            .unwrap();
            let mut observed = None;
            let result = copy_file_attempt(
                entry,
                &destinations,
                &cfg,
                &pool,
                &control,
                Some(&store),
                &[],
                None,
                &mut observed,
                Some(&saved_identity),
                &[0],
                &[true],
                &NoopFaultInjector,
                1,
                Some(&mut file),
                &mut |_| {},
            );
            assert!(matches!(
                result.global_error,
                Some(EngineError::SourceChanged { .. })
            ));
            assert!(result.completed.is_empty());
            assert!(result.failed.is_empty());
            assert!(result.source_hashes.is_none());
            assert!(!cfg.destinations[0].base_path.exists());
            assert!(store.list_file_evidence(&cfg.job_id).unwrap().is_empty());
            drop(file);
            drop(pipeline);
            assert_eq!(pool.available_buffers(), 4);
        }
    }

    #[cfg(windows)]
    #[test]
    fn prefetched_attempt_failure_releases_guards_before_sync_targeted_retry() {
        let (_root, cfg) = p0_fixture(2);
        let source = cfg.source_path.join("clip.bin");
        let queued_source = cfg.source_path.join("queued.bin");
        fs::write(&queued_source, vec![0x7a; 131_072]).unwrap();
        let entries = scan_job_source(&cfg).unwrap();
        let entry = &entries[0];
        assert_eq!(entry.rel_path, "clip.bin");
        let destinations = prefetched_attempt_destinations(&cfg);
        let control = JobControlAndTelemetry::new(
            cfg.job_id.clone(),
            entries.len(),
            entries.iter().map(|entry| entry.size_bytes).sum(),
            destinations
                .iter()
                .map(|(label, root)| (label.clone(), root.to_string_lossy().into()))
                .collect(),
        );
        let store = StateStore::open_in_memory().unwrap();
        let pool = BufferPool::new(4096, 8);
        let (next_started_tx, next_started_rx) = crossbeam_channel::bounded(1);
        let io_progress = control.clone();
        let first_size = entry.size_bytes;
        let mut pipeline = SourcePrefetcher::spawn(
            entries.clone(),
            pool.clone(),
            || false,
            move |count| {
                let total = io_progress
                    .source_io_bytes_read
                    .fetch_add(count as u64, Ordering::Relaxed)
                    + count as u64;
                if total > first_size {
                    let _ = next_started_tx.try_send(());
                }
            },
        )
        .unwrap();
        let mut file = pipeline.next_file().unwrap().unwrap();
        let saved_identity = serde_json::to_string(file.identity()).unwrap();
        let fault = fail_second_writer();
        let mut observed = None;
        let first = copy_file_attempt(
            entry,
            &destinations,
            &cfg,
            &pool,
            &control,
            Some(&store),
            &[],
            None,
            &mut observed,
            Some(&saved_identity),
            &[0, 1],
            &[true, true],
            &fault,
            1,
            Some(&mut file),
            &mut |_| {},
        );
        assert!(first.global_error.is_none());
        assert_eq!(first.completed.len(), 1);
        assert_eq!(first.completed[0].0, 0);
        assert_eq!(
            first.completed[0].1.verification_status,
            VerificationStatus::ReadbackVerified
        );
        assert_eq!(first.failed.len(), 1);
        assert_eq!(first.failed[0].index, 1);
        assert!(first.failed[0].retryable);
        assert!(!output_path(&cfg, 1).exists());
        let healthy_identity = capture_file_identity(&output_path(&cfg, 0)).unwrap();
        let healthy_bytes = control.dest_counters[0]
            .bytes_written
            .load(Ordering::Relaxed);
        let healthy_verified = control.dest_counters[0]
            .bytes_verified
            .load(Ordering::Relaxed);
        let first_hashes = first.source_hashes.unwrap();
        assert_eq!(fault.healthy_writes.load(Ordering::Relaxed), 1);
        let evidence = store.list_file_evidence(&cfg.job_id).unwrap();
        assert_eq!(evidence.len(), 2);
        assert_eq!(
            evidence
                .iter()
                .filter(|item| item.outcome == TransferOutcome::Completed)
                .count(),
            1
        );
        assert_eq!(
            evidence
                .iter()
                .filter(|item| item.outcome == TransferOutcome::Failed)
                .count(),
            1
        );

        next_started_rx
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        assert!(fs::OpenOptions::new().write(true).open(&source).is_err());
        assert!(fs::OpenOptions::new()
            .write(true)
            .open(&queued_source)
            .is_err());
        // This is the engine's failure fallback order: release the attempt file,
        // stop/join lookahead, then synchronously retry only the failed target.
        drop(file);
        drop(pipeline);
        assert_eq!(pool.available_buffers(), 8);
        drop(fs::OpenOptions::new().write(true).open(&source).unwrap());
        drop(
            fs::OpenOptions::new()
                .write(true)
                .open(&queued_source)
                .unwrap(),
        );
        let source_io_before_retry = control.source_io_bytes_read.load(Ordering::Relaxed);
        let retry = copy_file_attempt(
            entry,
            &destinations,
            &cfg,
            &pool,
            &control,
            Some(&store),
            &[&first_hashes],
            None,
            &mut observed,
            Some(&saved_identity),
            &[1],
            &[true, true],
            &NoopFaultInjector,
            2,
            None,
            &mut |_| {},
        );
        assert!(retry.global_error.is_none());
        assert!(retry.failed.is_empty());
        assert_eq!(retry.completed.len(), 1);
        assert_eq!(retry.completed[0].0, 1);
        assert_eq!(retry.completed[0].1.attempt, 2);
        assert_eq!(
            retry.completed[0].1.verification_status,
            VerificationStatus::ReadbackVerified
        );
        assert_eq!(retry.source_hashes.as_ref(), Some(&first_hashes));
        assert_eq!(
            capture_file_identity(&output_path(&cfg, 0)).unwrap(),
            healthy_identity
        );
        assert_eq!(
            control.dest_counters[0]
                .bytes_written
                .load(Ordering::Relaxed),
            healthy_bytes
        );
        assert_eq!(
            control.dest_counters[0]
                .bytes_verified
                .load(Ordering::Relaxed),
            healthy_verified
        );
        assert_eq!(
            control.source_io_bytes_read.load(Ordering::Relaxed),
            source_io_before_retry + entry.size_bytes
        );
        assert_eq!(fs::read(output_path(&cfg, 0)).unwrap(), vec![0x42; 8192]);
        assert_eq!(fs::read(output_path(&cfg, 1)).unwrap(), vec![0x42; 8192]);
        let evidence = store.list_file_evidence(&cfg.job_id).unwrap();
        assert_eq!(evidence.len(), 3); // A attempt 1, B failed attempt 1, B completed attempt 2.
        assert_eq!(
            evidence
                .iter()
                .filter(|item| item.outcome == TransferOutcome::Completed)
                .count(),
            2
        );
        assert_eq!(pool.available_buffers(), 8);
    }

    #[test]
    fn source_prefetch_device_gate_rejects_same_disk_transitive_aliases_and_unknowns() {
        let device = |ids: &[&str], volume: &str| koalacopy_report::DeviceEvidence {
            classification: koalacopy_report::DeviceClassification::KnownLocal,
            physical_device_ids: ids.iter().map(|id| (*id).to_string()).collect(),
            volume_id: Some(volume.into()),
            identity_method: "synthetic-grouping-fixture".into(),
            ..koalacopy_report::DeviceEvidence::default()
        };
        let source = device(&["physical-source"], "source-volume");
        let target = device(&["physical-target"], "target-volume");
        assert!(source_prefetch_devices_are_independent(&[
            source.clone(),
            target.clone()
        ]));
        // Different partitions/letters on one physical disk do not qualify.
        assert!(!source_prefetch_devices_are_independent(&[
            source.clone(),
            device(&["physical-source"], "another-partition"),
        ]));
        // The bridge arrives last and shares no single primary ID with both ends.
        assert!(!source_prefetch_devices_are_independent(&[
            source.clone(),
            target.clone(),
            device(&["physical-target", "physical-source"], "bridge-volume"),
        ]));
        let mut unknown = target.clone();
        unknown.classification = koalacopy_report::DeviceClassification::Unknown;
        assert!(!source_prefetch_devices_are_independent(&[
            source.clone(),
            unknown
        ]));
        let mut missing_ids = target.clone();
        missing_ids.physical_device_ids.clear();
        assert!(!source_prefetch_devices_are_independent(&[
            source.clone(),
            missing_ids
        ]));
        assert!(!source_prefetch_devices_are_independent(&[source.clone()]));
        // Targets may share a disk: lookahead overlaps source reads only, never
        // starts another target write while the current file is being read back.
        assert!(source_prefetch_devices_are_independent(&[
            source,
            target,
            device(&["physical-target"], "target-other-partition"),
        ]));
    }

    #[cfg(windows)]
    #[test]
    fn pre_epoch_root_and_payload_survive_durable_queue_copy_and_targeted_recovery() {
        use std::os::windows::fs::OpenOptionsExt;
        let (root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        cfg.generate_asc_mhl = true;
        let empty = cfg.source_path.join("camera-index.ind");
        fs::write(&empty, []).unwrap();
        let early = koalacopy_vfs::system_time_from_unix_parts(-11_644_473_600, 100).unwrap();
        let near = koalacopy_vfs::system_time_from_unix_parts(-1, 999_999_900).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&empty)
            .unwrap()
            .set_modified(early)
            .unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(cfg.source_path.join("clip.bin"))
            .unwrap()
            .set_modified(near)
            .unwrap();
        fs::OpenOptions::new()
            .access_mode(0x180)
            .share_mode(7)
            .custom_flags(0x0200_0000)
            .open(&cfg.source_path)
            .unwrap()
            .set_modified(early)
            .unwrap();
        let database = root.path().join("pre-epoch.sqlite");
        let store = StateStore::open(&database).unwrap();
        store
            .enqueue_queue_jobs(vec![crate::recovery::EnqueueQueueJob {
                id: "pre-epoch".into(),
                config: cfg.clone(),
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::Value::Null,
            }])
            .unwrap();
        let claimed = store.claim_queue_job("pre-epoch", None).unwrap();
        let (partial, _) =
            run_offload_job(&claimed.config, Some(&store), &fail_second_writer(), |_| {}).unwrap();
        assert_eq!(partial.outcome, TransferOutcome::PartialSuccess);
        store
            .finish_queue_attempt(
                "pre-epoch",
                &claimed.attempt_id,
                crate::recovery::QueueState::PartialSuccess,
                Some(&partial),
                None,
            )
            .unwrap();
        drop(store);
        let store = StateStore::open(&database).unwrap();
        let restored = store.get_queue_job("pre-epoch").unwrap();
        assert!(restored
            .source_snapshot
            .unwrap()
            .files
            .iter()
            .all(|file| file.mtime_unix_secs < 0));
        let retry = store.claim_queue_job("pre-epoch", Some(vec![1])).unwrap();
        let (complete, _) =
            run_offload_job(&retry.config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(
            complete.outcome,
            TransferOutcome::Completed,
            "{:?}",
            complete.errors
        );
        assert_eq!(complete.total_files, 2);
        for destination in &complete.destinations {
            let folder = Path::new(&destination.resolved_path);
            assert_eq!(fs::read(folder.join("clip.bin")).unwrap(), vec![0x42; 8192]);
            assert_eq!(
                fs::metadata(folder.join("camera-index.ind")).unwrap().len(),
                0
            );
            assert_eq!(
                fs::metadata(folder.join("camera-index.ind"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                early
            );
            assert_eq!(
                fs::metadata(folder.join("clip.bin"))
                    .unwrap()
                    .modified()
                    .unwrap(),
                near
            );
            assert!(verify_directory_against_mhl(folder).unwrap().is_valid());
        }
        assert!(complete
            .files
            .iter()
            .all(|file| file
                .destinations
                .iter()
                .all(|evidence| evidence.verification_status
                    == VerificationStatus::ReadbackVerified
                    && serde_json::from_str::<FileIdentity>(
                        evidence.source_identity.as_deref().unwrap()
                    )
                    .unwrap()
                    .modified_before_unix_epoch)));
        assert_eq!(fs::metadata(&empty).unwrap().modified().unwrap(), early);
        assert_eq!(
            fs::metadata(&cfg.source_path).unwrap().modified().unwrap(),
            early
        );
    }

    #[cfg(windows)]
    #[test]
    fn pre_epoch_identity_sign_flip_is_rejected_before_claim() {
        let (_root, cfg) = p0_fixture(1);
        let source = cfg.source_path.join("clip.bin");
        let file = fs::OpenOptions::new().write(true).open(&source).unwrap();
        file.set_modified(koalacopy_vfs::system_time_from_unix_parts(-1, 999_999_900).unwrap())
            .unwrap();
        let store = StateStore::open_in_memory().unwrap();
        store
            .enqueue_queue_jobs(vec![crate::recovery::EnqueueQueueJob {
                id: "pre-epoch-sign".into(),
                config: cfg,
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::Value::Null,
            }])
            .unwrap();
        file.set_modified(koalacopy_vfs::system_time_from_unix_parts(0, 100).unwrap())
            .unwrap();
        assert!(store.claim_queue_job("pre-epoch-sign", None).is_err());
    }

    #[cfg(windows)]
    #[test]
    fn pre_epoch_source_and_unrepresentable_target_time_keep_truthful_mhl_and_readback() {
        struct RoundedTimestamp;
        impl FaultInjector for RoundedTimestamp {
            fn after_destination_write(&self, _: usize, _: &str, _: u32, path: &Path) {
                fs::OpenOptions::new()
                    .write(true)
                    .open(path)
                    .unwrap()
                    .set_modified(
                        koalacopy_vfs::system_time_from_unix_parts(1_577_836_800, 0).unwrap(),
                    )
                    .unwrap();
            }
        }
        let (_root, mut cfg) = p0_fixture(1);
        cfg.generate_asc_mhl = true;
        let source = cfg.source_path.join("clip.bin");
        let early = koalacopy_vfs::system_time_from_unix_parts(-11_644_473_600, 100).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(early)
            .unwrap();
        let (report, _) = run_offload_job(&cfg, None, &RoundedTimestamp, |_| {}).unwrap();
        assert_eq!(
            report.outcome,
            TransferOutcome::Completed,
            "{:?}",
            report.errors
        );
        let evidence = &report.files[0].destinations[0];
        assert_eq!(
            evidence.verification_status,
            VerificationStatus::ReadbackVerified
        );
        let original: FileIdentity =
            serde_json::from_str(evidence.source_identity.as_deref().unwrap()).unwrap();
        let actual: FileIdentity =
            serde_json::from_str(evidence.destination_identity.as_deref().unwrap()).unwrap();
        assert_eq!(
            original.modified_unix_parts().unwrap(),
            (-11_644_473_600, 100)
        );
        assert_eq!(actual.modified_unix_parts().unwrap(), (1_577_836_800, 0));
        let target = Path::new(&report.destinations[0].resolved_path);
        let (_, _, records) = load_latest_generation_records(target).unwrap().unwrap();
        assert_eq!(records["clip.bin"].mtime_unix_secs, 1_577_836_800);
        assert!(verify_directory_against_mhl(target).unwrap().is_valid());
        assert_eq!(fs::metadata(source).unwrap().modified().unwrap(), early);
    }

    #[test]
    fn partial_existing_conflict_preserves_that_target_and_allows_healthy_target() {
        let (_root, config) = p0_fixture(2);
        let existing = output_path(&config, 0);
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        let foreign = vec![0x99; 8192];
        fs::write(&existing, &foreign).unwrap();
        let (report, _) = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert_eq!(fs::read(existing).unwrap(), foreign);
        assert_eq!(fs::read(output_path(&config, 1)).unwrap(), vec![0x42; 8192]);
    }

    #[test]
    fn ordinary_resume_rehashes_changed_and_truncated_destinations() {
        for replacement in [vec![0x33; 8192], vec![0x33; 4000]] {
            let (_root, config) = p0_fixture(1);
            let store = StateStore::open_in_memory().unwrap();
            run_offload_job(&config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
            let target = output_path(&config, 0);
            fs::write(&target, &replacement).unwrap();
            assert!(!config.force_reverify);
            let (report, _) =
                run_offload_job(&config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
            assert_eq!(report.outcome, TransferOutcome::Failed);
            assert!(report.errors[0].contains("conflicts"));
            assert_eq!(fs::read(target).unwrap(), replacement);
        }
    }

    #[test]
    fn resume_rejects_source_changes_even_when_metadata_and_current_target_match() {
        let (_root, config) = p0_fixture(1);
        let store = StateStore::open_in_memory().unwrap();
        run_offload_job(&config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        let source = config.source_path.join("clip.bin");
        let old_mtime = fs::metadata(&source).unwrap().modified().unwrap();
        fs::write(&source, vec![0x55; 8192]).unwrap();
        fs::OpenOptions::new()
            .write(true)
            .open(&source)
            .unwrap()
            .set_modified(old_mtime)
            .unwrap();
        fs::write(output_path(&config, 0), vec![0x55; 8192]).unwrap();
        for force_reverify in [false, true] {
            let retry = OffloadJobConfig {
                force_reverify,
                ..config.clone()
            };
            let error =
                run_offload_job(&retry, Some(&store), &NoopFaultInjector, |_| {}).unwrap_err();
            assert!(
                matches!(error, EngineError::SourceChanged { .. }),
                "{error}"
            );
        }
    }

    struct CreateForeignBeforeCommit;
    impl FaultInjector for CreateForeignBeforeCommit {
        fn before_destination_commit(
            &self,
            _: usize,
            _: &str,
            _: u32,
            _: &Path,
            final_path: &Path,
        ) {
            fs::write(final_path, b"foreign file created after precheck").unwrap();
        }
    }

    #[test]
    fn external_file_appearing_before_commit_is_never_overwritten() {
        let (_root, config) = p0_fixture(1);
        let (report, _) =
            run_offload_job(&config, None, &CreateForeignBeforeCommit, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert!(report.errors[0].contains("conflicts"));
        assert_eq!(
            fs::read(output_path(&config, 0)).unwrap(),
            b"foreign file created after precheck"
        );
    }

    struct FailSourceAfterFirstChunk;
    impl FaultInjector for FailSourceAfterFirstChunk {
        fn before_source_read(&self, _: &Path, bytes: u64, _: u32) -> std::io::Result<()> {
            if bytes > 0 {
                Err(std::io::Error::other("injected interrupted source"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn interrupted_source_does_not_publish_partial_files_or_remove_unowned_temps() {
        let (_root, mut config) = p0_fixture(2);
        config.max_retries = 0;
        fs::write(
            config.source_path.join("clip.bin"),
            vec![0x42; 5 * 1024 * 1024],
        )
        .unwrap();
        let directory = output_path(&config, 0).parent().unwrap().to_path_buf();
        fs::create_dir_all(&directory).unwrap();
        let unowned = directory.join(".koalacopy.previous-user.part");
        fs::write(&unowned, b"preserve this unrelated file").unwrap();
        assert!(run_offload_job(&config, None, &FailSourceAfterFirstChunk, |_| {}).is_err());
        assert!(!output_path(&config, 0).exists());
        assert!(!output_path(&config, 1).exists());
        assert_eq!(fs::read(unowned).unwrap(), b"preserve this unrelated file");
        assert_eq!(fs::read_dir(directory).unwrap().count(), 1);
    }

    #[test]
    fn disconnected_writer_channel_is_not_successful_eof() {
        let root = tempfile::tempdir().unwrap();
        let file = File::create(root.path().join("uncommitted.part")).unwrap();
        let (sender, receiver) = bounded(1);
        drop(sender);
        let cfg = OffloadJobConfig::default();
        let control = JobControlAndTelemetry::new(
            "test".into(),
            1,
            0,
            vec![("target".into(), "path".into())],
        );
        let result = destination_writer(
            file,
            receiver,
            &cfg,
            &control,
            0,
            0,
            std::time::SystemTime::now(),
            &NoopFaultInjector,
            "empty.bin",
            1,
        );
        assert!(
            result.is_err(),
            "even a zero-byte stream requires explicit completion"
        );
    }

    #[test]
    fn all_modes_store_truthful_evidence_and_never_claim_unproven_card_safety() {
        for (mode, expected) in [
            (VerifyMode::None, VerificationStatus::NotVerified),
            (
                VerifyMode::InFlightStream,
                VerificationStatus::StreamVerified,
            ),
            (
                VerifyMode::FullReadback,
                VerificationStatus::ReadbackVerified,
            ),
        ] {
            let (_root, mut config) = p0_fixture(2);
            config.verify_mode = mode;
            let store = StateStore::open_in_memory().unwrap();
            let (report, control) =
                run_offload_job(&config, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
            assert_eq!(report.verification_status, expected);
            assert!(!report.safe_to_format);
            assert!(!report.safe_format_reasons.is_empty());
            assert_eq!(control.snapshot().phase, JobPhase::Completed);
            assert_eq!(report.files[0].verified, mode == VerifyMode::FullReadback);
            let scope = report.source_scope_evidence.as_ref().unwrap();
            assert_eq!(scope.final_source_rechecked, mode == VerifyMode::FullReadback);
            assert_eq!(scope.manifest_digest.is_empty(), mode != VerifyMode::FullReadback);
            assert_eq!(control.final_source_recheck_bytes.load(Ordering::Relaxed),
                if mode == VerifyMode::FullReadback { report.total_bytes } else { 0 });
            let records = store.list_file_evidence(&config.job_id).unwrap();
            assert_eq!(records.len(), 2);
            for record in records {
                assert_eq!(record.verification_status, expected);
                assert!(record.source_identity.is_some());
                assert!(record.destination_identity.is_some());
                assert_eq!(record.verified_at.is_some(), mode != VerifyMode::None);
                if mode == VerifyMode::None {
                    assert!(record.hashes.is_empty());
                }
            }
        }
    }

    #[test]
    fn evidence_database_failure_is_explicit_and_preserves_committed_data() {
        let (root, config) = p0_fixture(1);
        let database = root.path().join("state.db");
        let store = StateStore::open(&database).unwrap();
        let external = rusqlite::Connection::open(&database).unwrap();
        external.execute_batch("CREATE TRIGGER fail_evidence BEFORE INSERT ON file_verification_evidence BEGIN SELECT RAISE(FAIL, 'injected evidence failure'); END;").unwrap();
        let error = run_offload_job(&config, Some(&store), &NoopFaultInjector, |_| {}).unwrap_err();
        assert!(matches!(error, EngineError::Store(_)), "{error}");
        assert_eq!(fs::read(output_path(&config, 0)).unwrap(), vec![0x42; 8192]);
        assert!(store.list_file_evidence(&config.job_id).unwrap().is_empty());
        assert!(store
            .load_checkpoints_for_source(&config.source_path.to_string_lossy())
            .unwrap()
            .is_empty());
        assert_eq!(
            store.list_recent_reports(10).unwrap()[0].outcome,
            TransferOutcome::Failed
        );
    }

    #[test]
    fn existing_matching_file_is_reverified_without_rewrite_when_another_target_is_missing() {
        let (_root, config) = p0_fixture(2);
        let existing = output_path(&config, 0);
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, vec![0x42; 8192]).unwrap();
        let identity = capture_file_identity(&existing).unwrap();
        let (report, _) = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(capture_file_identity(&existing).unwrap(), identity);
        assert_eq!(report.files[0].destinations.len(), 2);
        assert_eq!(fs::read(output_path(&config, 1)).unwrap(), vec![0x42; 8192]);
    }

    #[test]
    fn explicit_overwrite_waits_for_new_copy_verification() {
        let (_root, mut config) = p0_fixture(1);
        let existing = output_path(&config, 0);
        fs::create_dir_all(existing.parent().unwrap()).unwrap();
        fs::write(&existing, b"valuable previous content").unwrap();
        config.conflict_policy = ConflictPolicy::Overwrite;
        config.max_retries = 0;
        let (failed, _) =
            run_offload_job(&config, None, &PermanentBitFlipInjector, |_| {}).unwrap();
        assert_eq!(failed.outcome, TransferOutcome::Failed);
        assert_eq!(fs::read(&existing).unwrap(), b"valuable previous content");
        run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(fs::read(existing).unwrap(), vec![0x42; 8192]);
    }

    #[test]
    fn invalid_mhl_mode_is_rejected_before_any_writes() {
        let (_root, mut config) = p0_fixture(1);
        config.verify_mode = VerifyMode::InFlightStream;
        config.generate_asc_mhl = true;
        let error = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap_err();
        assert!(matches!(error, EngineError::InvalidConfig(_)));
        assert!(!config.destinations[0].base_path.exists());
    }

    struct ConflictOnRetry {
        target: PathBuf,
    }
    impl FaultInjector for ConflictOnRetry {
        fn after_destination_write(&self, _: usize, _: &str, attempt: u32, temporary: &Path) {
            if attempt == 1 {
                fs::write(temporary, vec![0x12; 8192]).unwrap();
                fs::write(&self.target, vec![0x99; 8192]).unwrap();
            }
        }
    }

    #[test]
    fn automatic_retry_rechecks_conflicts_and_never_switches_to_overwrite() {
        let (_root, config) = p0_fixture(1);
        let target = output_path(&config, 0);
        let (report, _) = run_offload_job(
            &config,
            None,
            &ConflictOnRetry {
                target: target.clone(),
            },
            |_| {},
        )
        .unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert!(report.errors[0].contains("conflicts"));
        assert_eq!(fs::read(target).unwrap(), vec![0x99; 8192]);
    }

    struct ChangeSourceOnRetry {
        source: PathBuf,
    }
    impl FaultInjector for ChangeSourceOnRetry {
        fn after_destination_write(&self, _: usize, _: &str, attempt: u32, temporary: &Path) {
            if attempt == 1 {
                let mtime = fs::metadata(&self.source).unwrap().modified().unwrap();
                fs::write(&self.source, vec![0x77; 8192]).unwrap();
                fs::OpenOptions::new()
                    .write(true)
                    .open(&self.source)
                    .unwrap()
                    .set_modified(mtime)
                    .unwrap();
                fs::write(temporary, vec![0x12; 8192]).unwrap();
            }
        }
    }

    #[test]
    fn source_snapshot_is_preserved_across_retries_without_preexisting_checkpoints() {
        let (_root, config) = p0_fixture(1);
        let error = run_offload_job(
            &config,
            None,
            &ChangeSourceOnRetry {
                source: config.source_path.join("clip.bin"),
            },
            |_| {},
        )
        .unwrap_err();
        assert!(
            matches!(error, EngineError::SourceChanged { .. }),
            "{error}"
        );
        assert!(!output_path(&config, 0).exists());
    }

    #[test]
    fn cancellation_during_verification_does_not_publish_or_replace_existing_data() {
        let (_root, mut config) = p0_fixture(1);
        config.conflict_policy = ConflictPolicy::Overwrite;
        let target = output_path(&config, 0);
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, b"keep old file").unwrap();
        let control = JobControlAndTelemetry::new(
            config.job_id.clone(),
            1,
            8192,
            vec![(
                "target".into(),
                target.parent().unwrap().to_string_lossy().to_string(),
            )],
        );
        let callback_control = Arc::clone(&control);
        let error = run_offload_job_with_control(
            &config,
            None,
            &NoopFaultInjector,
            Some(Arc::clone(&control)),
            move |snapshot| {
                if snapshot.phase == JobPhase::Verifying {
                    callback_control.request_cancel();
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, EngineError::Cancelled), "{error}");
        assert_eq!(control.snapshot().phase, JobPhase::Cancelled);
        assert_eq!(fs::read(target).unwrap(), b"keep old file");
    }

    #[test]
    fn single_file_copy_is_supported_and_source_hardlink_alias_is_rejected() {
        let (_root, mut config) = p0_fixture(1);
        config.source_path = config.source_path.join("clip.bin");
        run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        let target = output_path(&config, 0);
        fs::remove_file(&target).unwrap();
        fs::hard_link(&config.source_path, &target).unwrap();
        let (report, _) = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert!(report.errors[0].contains("same file"));
        assert_eq!(fs::read(&config.source_path).unwrap(), vec![0x42; 8192]);
    }

    #[test]
    fn capacity_budget_only_reserves_missing_or_explicitly_replaced_payloads() {
        let (_root, config) = p0_fixture(1);
        let files = scan_job_source(&config).unwrap();
        let output = output_path(&config, 0);
        let directory = output.parent().unwrap();
        assert_eq!(
            destination_write_budget(directory, &files, ConflictPolicy::VerifyOrAbort, false),
            8192 + SAFETY_HEADROOM_BYTES
        );
        fs::create_dir_all(directory).unwrap();
        fs::write(&output, vec![0x42; 8192]).unwrap();
        assert_eq!(
            destination_write_budget(directory, &files, ConflictPolicy::VerifyOrAbort, false),
            0
        );
        assert_eq!(
            destination_write_budget(directory, &files, ConflictPolicy::VerifyOrAbort, true),
            SAFETY_HEADROOM_BYTES
        );
        assert_eq!(
            destination_write_budget(directory, &files, ConflictPolicy::Overwrite, false),
            8192 + SAFETY_HEADROOM_BYTES
        );
    }

    struct BlockReportExport;
    impl FaultInjector for BlockReportExport {
        fn before_destination_commit(
            &self,
            _: usize,
            _: &str,
            _: u32,
            _: &Path,
            final_path: &Path,
        ) {
            fs::write(
                final_path.parent().unwrap().join("_koalacopy_reports"),
                b"not a directory",
            )
            .unwrap();
        }
    }

    #[test]
    fn report_export_failure_keeps_media_completion_and_delivery_failure_history() {
        let (_root, mut config) = p0_fixture(1);
        config.export_html_report = true;
        let store = StateStore::open_in_memory().unwrap();
        let (report, _) =
            run_offload_job(&config, Some(&store), &BlockReportExport, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Completed);
        assert_eq!(report.delivery_status, DeliveryStatus::Failed);
        assert_eq!(store.list_file_evidence(&config.job_id).unwrap().len(), 1);
        assert_eq!(
            store.list_recent_reports(10).unwrap()[0].delivery_status,
            DeliveryStatus::Failed
        );
        assert_eq!(fs::read(output_path(&config, 0)).unwrap(), vec![0x42; 8192]);
    }

    #[test]
    fn report_roll_names_cannot_escape_report_directory() {
        let (_root, mut config) = p0_fixture(1);
        config.export_html_report = true;
        config.naming_context.roll = "../../escape".into();
        let (report, _) = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
        let path = PathBuf::from(report.destinations[0].html_report_path.as_ref().unwrap());
        assert_eq!(
            path.parent().unwrap(),
            output_path(&config, 0)
                .parent()
                .unwrap()
                .join("_koalacopy_reports")
        );
        assert!(path.is_file());
    }

    #[test]
    fn generated_artifacts_cannot_overwrite_hardlinked_source_media() {
        for mhl in [false, true] {
            let (_root, mut config) = p0_fixture(1);
            config.export_html_report = !mhl;
            config.generate_asc_mhl = mhl;
            let directory = output_path(&config, 0).parent().unwrap().to_path_buf();
            let artifact = if mhl {
                directory.join("ascmhl/unreferenced.mhl")
            } else {
                directory
                    .join("_koalacopy_reports")
                    .join(format!("offload_{}.html", config.naming_context.roll))
            };
            fs::create_dir_all(artifact.parent().unwrap()).unwrap();
            let source = config.source_path.join("clip.bin");
            fs::hard_link(&source, &artifact).unwrap();
            let (report, _) = run_offload_job(&config, None, &NoopFaultInjector, |_| {}).unwrap();
            assert_eq!(report.delivery_status, DeliveryStatus::Failed);
            assert_eq!(fs::read(source).unwrap(), vec![0x42; 8192]);
            assert_eq!(fs::read(artifact).unwrap(), vec![0x42; 8192]);
            assert_eq!(fs::read(output_path(&config, 0)).unwrap(), vec![0x42; 8192]);
        }
    }

    struct FailSecondWriter {
        healthy_writes: std::sync::atomic::AtomicUsize,
    }
    impl FaultInjector for FailSecondWriter {
        fn before_destination_chunk(
            &self,
            index: usize,
            _: &str,
            _: u32,
            _: u64,
        ) -> std::io::Result<()> {
            if index == 1 {
                Err(std::io::Error::other("injected target disk full"))
            } else {
                Ok(())
            }
        }
        fn after_destination_write(&self, index: usize, _: &str, _: u32, _: &Path) {
            if index == 0 {
                self.healthy_writes.fetch_add(1, Ordering::Relaxed);
            }
        }
    }

    fn fail_second_writer() -> FailSecondWriter {
        FailSecondWriter {
            healthy_writes: std::sync::atomic::AtomicUsize::new(0),
        }
    }

    #[test]
    fn failed_writer_isolated_across_files_and_healthy_copies_are_not_rewritten_on_retries() {
        let (_root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 1;
        fs::write(
            cfg.source_path.join("second.bin"),
            vec![0x56; 5 * 1024 * 1024],
        )
        .unwrap();
        let fault = fail_second_writer();
        let store = StateStore::open_in_memory().unwrap();
        let (report, control) = run_offload_job(&cfg, Some(&store), &fault, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Completed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Failed);
        assert_eq!(fault.healthy_writes.load(Ordering::Relaxed), 2);
        assert_eq!(control.snapshot().destinations[0].completed_files, 2);
        assert_eq!(control.retries_triggered.load(Ordering::Relaxed), 2);
        for file in &report.files {
            assert_eq!(file.destinations[0].attempt, 1);
            assert_eq!(file.destinations[1].attempt, 2);
            assert_eq!(file.destinations[1].error_stage.as_deref(), Some("write"));
            assert!(Path::new(&file.destinations[0].destination_path).is_file());
            assert!(!Path::new(&file.destinations[1].destination_path).exists());
        }
        assert_eq!(
            store.get_job_report(&cfg.job_id).unwrap().unwrap().outcome,
            TransferOutcome::PartialSuccess
        );
    }

    #[test]
    fn unsafe_target_precheck_does_not_block_an_unrelated_healthy_target() {
        let (_root, mut cfg) = p0_fixture(2);
        fs::write(cfg.source_path.join("second.bin"), b"another original").unwrap();
        cfg.destinations[0].base_path = cfg.source_path.join("forbidden-output");
        let (report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert!(!cfg.destinations[0].base_path.exists());
        for file in &report.files {
            assert_eq!(
                file.destinations[0].error_stage.as_deref(),
                Some("precheck")
            );
            assert!(Path::new(&file.destinations[1].destination_path).is_file());
        }
    }

    #[test]
    fn targeted_repair_rechecks_healthy_target_without_rewriting_it_and_can_complete() {
        let (_root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        let store = StateStore::open_in_memory().unwrap();
        let (first, _) =
            run_offload_job(&cfg, Some(&store), &fail_second_writer(), |_| {}).unwrap();
        assert_eq!(first.outcome, TransferOutcome::PartialSuccess);
        let healthy = output_path(&cfg, 0);
        let identity = capture_file_identity(&healthy).unwrap();
        let repair = OffloadJobConfig {
            job_id: Uuid::new_v4().to_string(),
            resume_from_job_id: Some(cfg.job_id.clone()),
            repair_destination_indices: Some(vec![1]),
            conflict_policy: ConflictPolicy::Overwrite,
            ..cfg
        };
        let (report, _) =
            run_offload_job(&repair, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Completed);
        assert_eq!(report.destinations.len(), 2);
        assert_eq!(capture_file_identity(&healthy).unwrap(), identity);
        assert_eq!(report.files[0].destinations[0].job_id, repair.job_id);
        assert_eq!(
            report.files[0].destinations[0].verification_status,
            VerificationStatus::ReadbackVerified
        );
        assert_eq!(fs::read(output_path(&repair, 1)).unwrap(), vec![0x42; 8192]);
        assert!(!report.safe_to_format);
    }

    #[test]
    fn targeted_repair_keeps_offline_unselected_target_as_history_without_recreating_it() {
        let (root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        let store = StateStore::open_in_memory().unwrap();
        let (first, _) =
            run_offload_job(&cfg, Some(&store), &fail_second_writer(), |_| {}).unwrap();
        fs::rename(
            &cfg.destinations[0].base_path,
            root.path().join("unplugged-healthy-target"),
        )
        .unwrap();
        let repair = OffloadJobConfig {
            job_id: Uuid::new_v4().to_string(),
            resume_from_job_id: Some(cfg.job_id.clone()),
            repair_destination_indices: Some(vec![1]),
            export_html_report: true,
            ..cfg
        };
        let (report, _) =
            run_offload_job(&repair, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Pending);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert_eq!(
            report.files[0].destinations[0].verification_status,
            VerificationStatus::HistoricalUnverified
        );
        assert_eq!(
            report.files[0].destinations[0].verified_at,
            first.files[0].destinations[0].verified_at
        );
        assert!(!repair.destinations[0].base_path.exists());
    }

    #[test]
    fn repair_never_overwrites_corrupt_unselected_target_even_with_overwrite_policy() {
        let (_root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        let store = StateStore::open_in_memory().unwrap();
        run_offload_job(&cfg, Some(&store), &fail_second_writer(), |_| {}).unwrap();
        let healthy = output_path(&cfg, 0);
        fs::write(&healthy, vec![0x13; 8192]).unwrap();
        let repair = OffloadJobConfig {
            job_id: Uuid::new_v4().to_string(),
            resume_from_job_id: Some(cfg.job_id.clone()),
            repair_destination_indices: Some(vec![1]),
            conflict_policy: ConflictPolicy::Overwrite,
            ..cfg
        };
        let (report, _) =
            run_offload_job(&repair, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(fs::read(healthy).unwrap(), vec![0x13; 8192]);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
    }

    struct FailSecondSource;
    impl FaultInjector for FailSecondSource {
        fn before_source_read(&self, path: &Path, bytes: u64, _: u32) -> std::io::Result<()> {
            if path.file_name().is_some_and(|name| name == "second.bin") && bytes > 0 {
                Err(std::io::Error::other("injected source reader failure"))
            } else {
                Ok(())
            }
        }
    }

    #[test]
    fn source_failure_stops_all_targets_and_persists_completed_failed_and_pending_files() {
        let (_root, cfg) = p0_fixture(2);
        fs::write(cfg.source_path.join("second.bin"), b"second payload").unwrap();
        fs::write(cfg.source_path.join("third.bin"), b"third payload").unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let error = run_offload_job(&cfg, Some(&store), &FailSecondSource, |_| {}).unwrap_err();
        assert!(matches!(error, EngineError::SourceRead { .. }));
        let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert_eq!(report.files.len(), 3);
        assert_eq!(report.files[0].outcome, TransferOutcome::Completed);
        assert_eq!(report.files[1].outcome, TransferOutcome::Failed);
        assert_eq!(report.files[2].outcome, TransferOutcome::Pending);
        for evidence in &report.files[1].destinations {
            assert_eq!(evidence.error_stage.as_deref(), Some("source"));
            assert!(!Path::new(&evidence.destination_path).exists());
        }
    }

    #[test]
    fn cancellation_after_one_file_retains_success_and_unprocessed_pending_in_local_report() {
        let (_root, cfg) = p0_fixture(2);
        fs::write(cfg.source_path.join("second.bin"), b"not copied").unwrap();
        let store = StateStore::open_in_memory().unwrap();
        let control = JobControlAndTelemetry::new(
            cfg.job_id.clone(),
            2,
            8202,
            cfg.destinations
                .iter()
                .map(|dest| {
                    (
                        dest.label.clone(),
                        dest.base_path.join("Roll").to_string_lossy().to_string(),
                    )
                })
                .collect(),
        );
        let cancel = Arc::clone(&control);
        let error = run_offload_job_with_control(
            &cfg,
            Some(&store),
            &NoopFaultInjector,
            Some(control),
            move |snapshot| {
                if snapshot.completed_files == 1 {
                    cancel.request_cancel();
                }
            },
        )
        .unwrap_err();
        assert!(matches!(error, EngineError::Cancelled));
        let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
        assert_eq!(report.outcome, TransferOutcome::Cancelled);
        assert_eq!(report.files[0].outcome, TransferOutcome::Completed);
        assert_eq!(report.files[1].outcome, TransferOutcome::Pending);
        assert!(!report.safe_to_format);
    }

    #[test]
    fn relocated_source_is_still_checked_against_prior_report_hashes() {
        let (root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        let store = StateStore::open_in_memory().unwrap();
        run_offload_job(&cfg, Some(&store), &fail_second_writer(), |_| {}).unwrap();
        let relocated = root.path().join("relocated-source");
        fs::create_dir(&relocated).unwrap();
        fs::write(relocated.join("clip.bin"), vec![0x77; 8192]).unwrap();
        let repair = OffloadJobConfig {
            job_id: Uuid::new_v4().to_string(),
            source_path: relocated,
            resume_from_job_id: Some(cfg.job_id.clone()),
            repair_destination_indices: Some(vec![1]),
            ..cfg
        };
        let error = run_offload_job(&repair, Some(&store), &NoopFaultInjector, |_| {}).unwrap_err();
        assert!(matches!(error, EngineError::SourceChanged { .. }));
        assert!(!output_path(&repair, 1).exists());
        assert_eq!(
            store
                .get_job_report(&repair.job_id)
                .unwrap()
                .unwrap()
                .outcome,
            TransferOutcome::Failed
        );
    }

    #[test]
    fn frozen_output_subfolder_is_used_instead_of_recomputing_the_template() {
        let (_root, mut cfg) = p0_fixture(1);
        cfg.naming_template = "New_Date/{roll}".into();
        cfg.resolved_output_subfolder = Some("Frozen/Roll".into());
        let (report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::Completed);
        assert!(cfg.destinations[0]
            .base_path
            .join("Frozen/Roll/clip.bin")
            .is_file());
        assert!(!cfg.destinations[0].base_path.join("New_Date").exists());
    }

    #[test]
    fn changed_destination_binding_fails_only_that_target_without_writing_replacement() {
        let (root, mut cfg) = p0_fixture(2);
        let bindings: Vec<_> = cfg
            .destinations
            .iter()
            .map(|destination| {
                fs::create_dir(&destination.base_path).unwrap();
                crate::recovery::PathBinding {
                    path: destination.base_path.to_string_lossy().to_string(),
                    anchor_path: destination.base_path.to_string_lossy().to_string(),
                    relative_suffix: String::new(),
                    anchor_identity: serde_json::to_string(
                        &capture_file_identity(&destination.base_path).unwrap(),
                    )
                    .unwrap(),
                }
            })
            .collect();
        cfg.destination_bindings = Some(bindings);
        fs::rename(
            &cfg.destinations[0].base_path,
            root.path().join("original-target"),
        )
        .unwrap();
        fs::create_dir(&cfg.destinations[0].base_path).unwrap();
        let (report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert!(!output_path(&cfg, 0).exists());
        assert!(output_path(&cfg, 1).is_file());
    }

    struct WaitForFailedSiblingEvidence {
        database: PathBuf,
        job_id: String,
        observed: std::sync::atomic::AtomicBool,
    }
    impl FaultInjector for WaitForFailedSiblingEvidence {
        fn before_destination_chunk(
            &self,
            index: usize,
            _: &str,
            _: u32,
            _: u64,
        ) -> std::io::Result<()> {
            if index == 1 {
                return Err(std::io::Error::other("injected failed sibling"));
            }
            let reader = StateStore::open(&self.database).unwrap();
            let started = Instant::now();
            while started.elapsed() < Duration::from_secs(5) {
                if reader
                    .list_file_evidence(&self.job_id)
                    .unwrap()
                    .iter()
                    .any(|evidence| {
                        evidence.outcome == TransferOutcome::Failed
                            && evidence.error_stage.as_deref() == Some("write")
                    })
                {
                    self.observed.store(true, Ordering::Relaxed);
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(2));
            }
            Err(std::io::Error::other(
                "sibling failure was not saved while healthy writer was active",
            ))
        }
    }

    #[test]
    fn failed_sibling_evidence_is_saved_while_healthy_writer_is_still_active() {
        let (root, mut cfg) = p0_fixture(2);
        cfg.max_retries = 0;
        let database = root.path().join("failure-evidence.db");
        let store = StateStore::open(&database).unwrap();
        let fault = WaitForFailedSiblingEvidence {
            database,
            job_id: cfg.job_id.clone(),
            observed: std::sync::atomic::AtomicBool::new(false),
        };
        let (report, _) = run_offload_job(&cfg, Some(&store), &fault, |_| {}).unwrap();
        assert!(fault.observed.load(Ordering::Relaxed));
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Completed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Failed);
    }

    #[test]
    fn queued_source_disappearance_keeps_the_complete_pending_matrix_in_failed_report() {
        let (root, cfg) = p0_fixture(2);
        fs::write(cfg.source_path.join("second.bin"), b"second payload").unwrap();
        let store = StateStore::open_in_memory().unwrap();
        store
            .enqueue_queue_jobs(vec![crate::recovery::EnqueueQueueJob {
                id: "queue-snapshot".into(),
                config: cfg.clone(),
                depends_on_id: None,
                cascade_source_index: None,
                ui_payload: serde_json::Value::Null,
            }])
            .unwrap();
        let claimed = store.claim_queue_job("queue-snapshot", None).unwrap();
        fs::rename(&cfg.source_path, root.path().join("offline-source")).unwrap();
        assert!(
            run_offload_job(&claimed.config, Some(&store), &NoopFaultInjector, |_| {}).is_err()
        );
        let report = store
            .get_job_report(&claimed.config.job_id)
            .unwrap()
            .unwrap();
        assert_eq!(report.outcome, TransferOutcome::Failed);
        assert_eq!(report.total_files, 2);
        assert_eq!(report.files.len(), 2);
        assert!(report.files.iter().all(|file| file.destinations.len() == 2
            && file
                .destinations
                .iter()
                .all(|evidence| evidence.outcome == TransferOutcome::Pending)));
    }

    struct ChangeBeforeFinalSourceCheck(u8);
    impl FaultInjector for ChangeBeforeFinalSourceCheck {
        fn before_final_source_recheck(&self, source: &Path) {
            let path = source.join("clip.bin");
            match self.0 {
                0 => {
                    let modified = fs::metadata(&path).unwrap().modified().unwrap();
                    fs::write(&path, vec![0x77; 8192]).unwrap();
                    fs::OpenOptions::new()
                        .write(true)
                        .open(path)
                        .unwrap()
                        .set_times(fs::FileTimes::new().set_modified(modified))
                        .unwrap();
                }
                1 => {
                    fs::write(source.join("late.raw"), b"new camera image").unwrap();
                }
                _ => {
                    fs::remove_file(path).unwrap();
                }
            }
        }
    }
    #[test]
    fn final_source_read_rejects_same_metadata_content_changes_additions_and_deletions() {
        for mutation in 0..3 {
            let (_root, cfg) = p0_fixture(2);
            let store = StateStore::open_in_memory().unwrap();
            let error = run_offload_job(
                &cfg,
                Some(&store),
                &ChangeBeforeFinalSourceCheck(mutation),
                |_| {},
            )
            .unwrap_err();
            assert!(
                matches!(error, EngineError::SourceChanged { .. }),
                "{error}"
            );
            let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
            assert_eq!(report.outcome, TransferOutcome::Failed);
            assert!(!report.safe_to_format);
            assert!(!report.source_scope_evidence.unwrap().final_source_rechecked);
            assert_eq!(fs::read(output_path(&cfg, 0)).unwrap(), vec![0x42; 8192]);
            assert_eq!(fs::read(output_path(&cfg, 1)).unwrap(), vec![0x42; 8192]);
        }
    }
    struct RemoveTargetBeforeDecision(PathBuf);
    impl FaultInjector for RemoveTargetBeforeDecision {
        fn before_final_destination_recheck(&self, _: &Path) {
            fs::remove_file(&self.0).unwrap();
        }
    }
    #[test]
    fn target_disappearing_during_final_source_pass_revokes_its_completion() {
        let (_root, cfg) = p0_fixture(2);
        let store = StateStore::open_in_memory().unwrap();
        let (report, _) = run_offload_job(
            &cfg,
            Some(&store),
            &RemoveTargetBeforeDecision(output_path(&cfg, 0)),
            |_| {},
        )
        .unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert_eq!(
            report.files[0].destinations[0].error_stage.as_deref(),
            Some("final_recheck")
        );
        assert!(!report.safe_to_format);
    }
    #[test]
    fn directory_preview_and_finished_copy_never_claim_whole_card_scope() {
        let (_root, cfg) = p0_fixture(2);
        let scope = crate::inspect_source_scope(&cfg.source_path, true).unwrap();
        assert_eq!(scope.kind, koalacopy_report::SourceScopeKind::Directory);
        assert!(!scope.final_source_rechecked);
        let (report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        let scope = report.source_scope_evidence.as_ref().unwrap();
        assert!(scope.final_source_rechecked);
        assert!(!scope.manifest_digest.is_empty());
        assert!(!report.can_format_source());
        assert!(!report.safety_decision.unwrap().local_evidence_persisted);
    }
    #[test]
    fn historical_store_results_invalidate_a_previous_point_in_time_decision() {
        let (root, cfg) = p0_fixture(2);
        let store = StateStore::open(&root.path().join("state.db")).unwrap();
        assert!(store.is_durable());
        assert!(!StateStore::open_in_memory().unwrap().is_durable());
        let (mut report, _) =
            run_offload_job(&cfg, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
        report.safe_to_format = true;
        report.safety_decision.as_mut().unwrap().eligible = true;
        store.record_job_report(&report).unwrap();
        for loaded in [
            store.get_job_report(&cfg.job_id).unwrap().unwrap(),
            store.list_recent_reports(1).unwrap().remove(0),
        ] {
            assert!(!loaded.safe_to_format);
            let decision = loaded.safety_decision.unwrap();
            assert!(decision.historical);
            assert!(!decision.eligible);
        }
    }

    #[test]
    fn safety_counts_distinct_physical_devices_not_partitions_and_requires_durable_evidence() {
        let (_root, cfg) = p0_fixture(2);
        let (mut baseline, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        let device = |id: &str| koalacopy_report::DeviceEvidence {
            classification: koalacopy_report::DeviceClassification::KnownLocal,
            physical_device_ids: vec![id.into()],
            volume_id: Some(format!("volume-{id}")),
            file_system: Some("exFAT".into()),
            volume_root: Some(format!("{id}:/")),
            whole_device_volume: true,
            is_system: false,
            identity_method: "synthetic-device-fixture".into(),
            reason: None,
            partition_layout: Some(koalacopy_report::PartitionLayoutEvidence {
                status: koalacopy_report::PartitionLayoutStatus::Confirmed,
                method: koalacopy_report::PARTITION_LAYOUT_METHOD.into(),
                partition_style: Some("mbr".into()),
                partition_count: 1,
                partition_slots: 4,
                complete: true,
                single_data_partition: true,
                checked_twice: true,
                binding_verified: true,
                matched_partition_number: Some(1),
                volume_offset_bytes: Some(1048576),
                volume_length_bytes: Some(8388608),
                disk_size_bytes: Some(16777216),
                layout_fingerprint: Some("a".repeat(64)),
                partitions: vec![koalacopy_report::PartitionLayoutEntry {
                    partition_number: 1,
                    offset_bytes: 1048576,
                    size_bytes: 8388608,
                    kind: "basic_data".into(),
                    mbr_type: Some(7),
                    ..Default::default()
                }],
                ..Default::default()
            }),
        };
        let scope = baseline.source_scope_evidence.as_mut().unwrap();
        scope.kind = koalacopy_report::SourceScopeKind::WholeVolume;
        scope.source_device = device("source");
        scope.volume_root = Some(cfg.source_path.to_string_lossy().to_string());
        for target in &mut baseline.destinations {
            target.cache_bypassed = true;
        }
        for file in &mut baseline.files {
            for target in &mut file.destinations {
                target.cache_bypassed = true;
                target.cache_method = "windows_no_buffering".into();
            }
        }
        for case in 0..9 {
            let mut report = baseline.clone();
            let mut devices = vec![device("physical-A"), device("physical-B")];
            match case {
                1 => {
                    devices[1] = device("physical-A");
                    devices[1].volume_id = Some("different-partition".into());
                }
                2 => devices[1] = device("source"),
                3 => devices[1].classification = koalacopy_report::DeviceClassification::Unknown,
                4 => devices[1].classification = koalacopy_report::DeviceClassification::Virtual,
                6 => {
                    devices[0].physical_device_ids =
                        vec!["usb-reader:shared".into(), "lun:a".into()];
                    devices[1].physical_device_ids =
                        vec!["usb-reader:shared".into(), "lun:b".into()];
                }
                7 => {
                    devices[0].physical_device_ids =
                        vec!["nvme-subsystem:shared".into(), "controller:a".into()];
                    devices[1].physical_device_ids =
                        vec!["nvme-subsystem:shared".into(), "controller:b".into()];
                }
                8 => {
                    // A second transport path ties target A back to the source.
                    // Neither target may count even though A has no direct
                    // string match with the source's original identity key.
                    devices[1].physical_device_ids = vec!["source".into(), "physical-A".into()];
                }
                _ => {}
            }
            crate::safety::evaluate_safety_with_devices(
                &mut report,
                1,
                MhlSafetyStatus::Absent,
                false,
                &[MhlSafetyStatus::NotRequested; 2],
                case != 5,
                &devices,
            );
            assert_eq!(
                report.can_format_source(),
                case == 0,
                "case {case}: {:?}",
                report.safe_format_reasons
            );
            assert_eq!(
                report
                    .safety_decision
                    .as_ref()
                    .unwrap()
                    .independent_verified_copies,
                if matches!(case, 0 | 5) {
                    2
                } else if case == 8 {
                    0
                } else {
                    1
                }
            );
            if case == 0 {
                // The durable queue must keep the same point-in-time snapshot
                // index as its JSON, while read APIs invalidate live eligibility.
                let store = StateStore::open_in_memory().unwrap();
                store
                    .enqueue_queue_jobs(vec![crate::recovery::EnqueueQueueJob {
                        id: "positive-fixture".into(),
                        config: cfg.clone(),
                        depends_on_id: None,
                        cascade_source_index: None,
                        ui_payload: serde_json::Value::Null,
                    }])
                    .unwrap();
                let claim = store.claim_queue_job("positive-fixture", None).unwrap();
                report.job_id = claim.attempt_id.clone();
                report.safety_decision.as_mut().unwrap().job_id = claim.attempt_id.clone();
                for file in &mut report.files {
                    for evidence in &mut file.destinations {
                        evidence.job_id = claim.attempt_id.clone();
                    }
                }
                assert!(report.can_format_source());
                store
                    .finish_queue_attempt(
                        "positive-fixture",
                        &claim.attempt_id,
                        crate::recovery::QueueState::Completed,
                        Some(&report),
                        None,
                    )
                    .unwrap();
                let saved: i32 = store
                    .conn
                    .query_row(
                        "SELECT safe_to_format FROM job_history WHERE job_id=?1",
                        [&claim.attempt_id],
                        |row| row.get(0),
                    )
                    .unwrap();
                assert_eq!(saved, 1);
                assert!(!store
                    .get_queue_job("positive-fixture")
                    .unwrap()
                    .latest_report
                    .unwrap()
                    .can_format_source());
            }
        }
    }

    fn write_test_source_mhl(cfg: &OffloadJobConfig) {
        let records = scan_job_source(cfg)
            .unwrap()
            .into_iter()
            .map(|entry| MhlFileRecord {
                hashes: koalacopy_hash::hash_bytes(
                    &fs::read(&entry.abs_path).unwrap(),
                    &[HashAlgorithm::Xxh128],
                )
                .unwrap(),
                rel_path: entry.rel_path,
                size_bytes: entry.size_bytes,
                mtime_unix_secs: entry.mtime_unix_secs,
            })
            .collect::<Vec<_>>();
        write_or_append_generation(None, &cfg.source_path, &records, &MhlCreatorInfo::default())
            .unwrap();
    }
    #[test]
    fn source_mhl_precheck_is_deferred_until_queued_execution_in_all_modes() {
        for (collection, expected_status) in [
            (false, MhlSafetyStatus::Invalid),
            (true, MhlSafetyStatus::Unsupported),
        ] {
            for mode in [VerifyMode::None, VerifyMode::InFlightStream, VerifyMode::FullReadback] {
                let (_root, mut cfg) = p0_fixture(2);
                cfg.verify_mode = mode;
                let baseline = crate::inspect_source_scope(&cfg.source_path, true).unwrap();
                write_test_source_mhl(&cfg);
                let chain = cfg.source_path.join("ascmhl/ascmhl_chain.xml");
                if collection {
                    fs::write(cfg.source_path.join("ascmhl/ascmhl_collection.xml"), b"<collection/>").unwrap();
                } else {
                    fs::write(&chain, b"<malformed").unwrap();
                }

                // Even an unreadable chain must not be opened by source preview.
                #[cfg(windows)]
                let chain_lock = {
                    use std::os::windows::fs::OpenOptionsExt;
                    fs::OpenOptions::new().read(true).share_mode(0).open(&chain).unwrap()
                };
                let preview = crate::inspect_source_scope(&cfg.source_path, true).unwrap();
                assert_eq!(preview.inventory_files, 1);
                assert_eq!(preview.inventory_bytes, 8192);
                assert_eq!(preview.scan_errors, baseline.scan_errors);
                assert!(!preview.complete_inventory);
                assert!(!preview.final_source_rechecked);
                assert!(preview.manifest_digest.is_empty());
                #[cfg(windows)]
                drop(chain_lock);

                let store = StateStore::open_in_memory().unwrap();
                store.enqueue_queue_jobs(vec![crate::recovery::EnqueueQueueJob {
                    id: "deferred-mhl".into(),
                    config: cfg.clone(),
                    depends_on_id: None,
                    cascade_source_index: None,
                    ui_payload: serde_json::Value::Null,
                }]).unwrap();
                let claimed = store.claim_queue_job("deferred-mhl", None).unwrap();
                store.validate_claimed_config(&claimed.config).unwrap();
                let error = run_offload_job(
                    &claimed.config, Some(&store), &NoopFaultInjector, |_| {},
                ).unwrap_err();
                assert!(matches!(error, EngineError::Mhl(_)), "{mode:?}: {error}");
                assert!(cfg.destinations.iter().all(|target| !target.base_path.exists()));
                let report = store.get_job_report(&claimed.attempt_id).unwrap().unwrap();
                assert_eq!(report.outcome, TransferOutcome::Failed);
                assert_eq!(report.safety_decision.unwrap().source_mhl_status, expected_status);
            }
        }
    }

    #[test]
    fn source_mhl_uses_copy_stream_and_readback_follows_selected_mode() {
        for mode in [VerifyMode::None, VerifyMode::InFlightStream, VerifyMode::FullReadback] {
            let (_root, mut cfg) = p0_fixture(2);
            cfg.verify_mode = mode;
            write_test_source_mhl(&cfg);
            let (report, control) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
            assert_eq!(report.outcome, TransferOutcome::Completed);
            assert_eq!(control.source_io_bytes_read.load(Ordering::Relaxed), report.total_bytes);
            assert_eq!(control.final_source_recheck_bytes.load(Ordering::Relaxed),
                if mode == VerifyMode::FullReadback { report.total_bytes } else { 0 });
            for counter in &control.dest_counters {
                assert_eq!(counter.bytes_verified.load(Ordering::Relaxed),
                    if mode == VerifyMode::FullReadback { report.total_bytes } else { 0 });
            }
            assert_eq!(report.source_scope_evidence.as_ref().unwrap().final_source_rechecked,
                mode == VerifyMode::FullReadback);
            assert_eq!(report.safety_decision.as_ref().unwrap().source_mhl_status,
                if mode == VerifyMode::None { MhlSafetyStatus::NotChecked } else { MhlSafetyStatus::Valid });
            // MHL-only algorithms must not add checksum work to Copy only.
            assert_eq!(report.algorithms.contains(&HashAlgorithm::Xxh128), mode != VerifyMode::None);
            assert!(!report.can_format_source());
        }
    }

    #[derive(Default)]
    struct ObserveCopySourceReads(std::sync::atomic::AtomicUsize);
    impl FaultInjector for ObserveCopySourceReads {
        fn before_source_read(&self, _: &Path, offset: u64, _: u32) -> std::io::Result<()> {
            if offset == 0 { self.0.fetch_add(1, Ordering::Relaxed); }
            Ok(())
        }
    }

    #[test]
    fn source_mhl_content_mismatch_is_checked_in_copy_stream_only_for_verifying_modes() {
        for mode in [VerifyMode::None, VerifyMode::InFlightStream, VerifyMode::FullReadback] {
            let (_root, mut cfg) = p0_fixture(2);
            cfg.verify_mode = mode;
            write_test_source_mhl(&cfg);
            let source = cfg.source_path.join("clip.bin");
            let mtime = fs::metadata(&source).unwrap().modified().unwrap();
            fs::write(&source, vec![0x77; 8192]).unwrap();
            fs::OpenOptions::new().write(true).open(&source).unwrap()
                .set_times(fs::FileTimes::new().set_modified(mtime)).unwrap();
            let store = StateStore::open_in_memory().unwrap();
            let reads = ObserveCopySourceReads::default();
            let result = run_offload_job(&cfg, Some(&store), &reads, |_| {});
            // The old unconditional pre-read rejected the file before entering
            // the copy stream. No mode should make that extra media pass now.
            assert_eq!(reads.0.load(Ordering::Relaxed), 1);
            if mode == VerifyMode::None {
                let (report, control) = result.unwrap();
                assert_eq!(report.outcome, TransferOutcome::Completed);
                assert_eq!(report.verification_status, VerificationStatus::NotVerified);
                assert_eq!(report.safety_decision.as_ref().unwrap().source_mhl_status, MhlSafetyStatus::NotChecked);
                assert_eq!(control.final_source_recheck_bytes.load(Ordering::Relaxed), 0);
                assert!(!report.source_scope_evidence.as_ref().unwrap().final_source_rechecked);
                for target in 0..2 { assert_eq!(fs::read(output_path(&cfg, target)).unwrap(), vec![0x77; 8192]); }
            } else {
                assert!(matches!(result.unwrap_err(), EngineError::SourceChainCorrupted { .. }));
                let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
                assert_eq!(report.outcome, TransferOutcome::Failed);
                assert_eq!(report.safety_decision.as_ref().unwrap().source_mhl_status, MhlSafetyStatus::Invalid);
                assert!(!report.can_format_source());
                for target in 0..2 { assert!(!output_path(&cfg, target).exists()); }
            }
        }
    }

    #[test]
    fn lightweight_final_source_checks_still_reject_added_or_removed_files() {
        for mode in [VerifyMode::None, VerifyMode::InFlightStream] {
            for mutation in [1, 2] {
                let (_root, mut cfg) = p0_fixture(1);
                cfg.verify_mode = mode;
                let store = StateStore::open_in_memory().unwrap();
                let error = run_offload_job(&cfg, Some(&store), &ChangeBeforeFinalSourceCheck(mutation), |_| {}).unwrap_err();
                assert!(matches!(error, EngineError::SourceChanged { .. }));
                let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
                assert_eq!(report.outcome, TransferOutcome::Failed);
                assert!(!report.source_scope_evidence.as_ref().unwrap().final_source_rechecked);
                assert!(!report.can_format_source());
            }
        }
    }

    #[test]
    fn source_mhl_missing_files_fail_before_writes_and_tracked_subsets_never_authorize_whole_card()
    {
        for missing in [false, true] {
            let (_root, cfg) = p0_fixture(2);
            fs::write(cfg.source_path.join("second.raw"), b"second original").unwrap();
            write_test_source_mhl(&cfg);
            if missing {
                fs::remove_file(cfg.source_path.join("clip.bin")).unwrap();
            } else {
                fs::write(
                    cfg.source_path.join("untracked.raw"),
                    b"untracked new image",
                )
                .unwrap();
            }
            let store = StateStore::open_in_memory().unwrap();
            let result = run_offload_job(&cfg, Some(&store), &NoopFaultInjector, |_| {});
            if missing {
                assert!(result.is_err());
                assert!(cfg
                    .destinations
                    .iter()
                    .all(|target| !target.base_path.exists()));
            } else {
                let (report, _) = result.unwrap();
                assert_eq!(report.outcome, TransferOutcome::Completed);
                assert!(!report.can_format_source());
            }
            let report = store.get_job_report(&cfg.job_id).unwrap().unwrap();
            assert_eq!(
                report.safety_decision.unwrap().source_mhl_status,
                if missing {
                    MhlSafetyStatus::Invalid
                } else {
                    MhlSafetyStatus::Unsupported
                }
            );
        }
    }
    #[test]
    fn self_consistent_target_mhl_must_also_match_the_verified_report() {
        let (_root, mut cfg) = p0_fixture(1);
        cfg.generate_asc_mhl = true;
        let (mut report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        let target = PathBuf::from(&report.destinations[0].resolved_path);
        validate_target_mhl(&target, &report.files).unwrap();
        report.files[0].hashes.insert(
            HashAlgorithm::Xxh128,
            "00000000000000000000000000000000".into(),
        );
        assert!(validate_target_mhl(&target, &report.files).is_err());
    }

    struct RemovePayloadDuringExport {
        path: PathBuf,
        removed: std::sync::atomic::AtomicBool,
    }
    impl FaultInjector for RemovePayloadDuringExport {
        fn before_report_export(&self, index: usize, after_decision: bool) {
            if index == 0 && !after_decision && !self.removed.swap(true, Ordering::Relaxed) {
                fs::remove_file(&self.path).unwrap();
            }
        }
    }
    #[test]
    fn report_export_cannot_hide_a_target_that_disappears_before_decision_persistence() {
        let (root, mut cfg) = p0_fixture(2);
        cfg.export_html_report = true;
        let store = StateStore::open(&root.path().join("state.db")).unwrap();
        let fault = RemovePayloadDuringExport {
            path: output_path(&cfg, 0),
            removed: std::sync::atomic::AtomicBool::new(false),
        };
        let (report, _) = run_offload_job(&cfg, Some(&store), &fault, |_| {}).unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        assert!(!report.safe_to_format);
        assert_eq!(
            report.files[0].destinations[0].error_stage.as_deref(),
            Some("decision_recheck")
        );
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert!(store
            .list_file_evidence(&cfg.job_id)
            .unwrap()
            .iter()
            .any(|evidence| evidence.error_stage.as_deref() == Some("decision_recheck")));
        assert!(!store
            .get_job_report(&cfg.job_id)
            .unwrap()
            .unwrap()
            .can_format_source());
    }
    #[test]
    fn observed_binding_failure_is_sticky_even_when_the_original_path_is_available_again() {
        let (_root, cfg) = p0_fixture(2);
        let (mut report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        let destinations = report
            .destinations
            .iter()
            .map(|target| (target.label.clone(), PathBuf::from(&target.resolved_path)))
            .collect::<Vec<_>>();
        let scan = scan_job_source(&cfg).unwrap();
        recheck_decision_inputs(
            &cfg,
            &mut report,
            &scan,
            &destinations,
            None,
            &mut [MhlSafetyStatus::NotRequested; 2],
            &[Some("device disappeared during export".into()), None],
        )
        .unwrap();
        assert!(output_path(&cfg, 0).exists());
        assert_eq!(report.destinations[0].outcome, TransferOutcome::Failed);
        assert_eq!(report.destinations[1].outcome, TransferOutcome::Completed);
        assert!(!report.safe_to_format);
    }
    #[test]
    fn previous_known_source_device_proof_cannot_be_reused_for_the_current_unmatched_path() {
        let (_root, cfg) = p0_fixture(1);
        let (mut report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        report.safe_to_format = true;
        let proof = &mut report.source_scope_evidence.as_mut().unwrap().source_device;
        proof.classification = koalacopy_report::DeviceClassification::KnownLocal;
        proof.physical_device_ids = vec!["previous-physical-card".into()];
        proof.volume_id = Some("previous-volume".into());
        proof.identity_method = "test-prior-device".into();
        assert!(matches!(
            crate::safety::revalidate_source_device(&mut report),
            Err(EngineError::SourceChanged { .. })
        ));
        assert!(!report.safe_to_format);
        assert!(!report.source_scope_evidence.unwrap().final_source_rechecked);
    }

    struct RemoveAfterDecision(PathBuf);
    impl FaultInjector for RemoveAfterDecision {
        fn before_report_export(&self, index: usize, after_decision: bool) {
            if index == 1 && after_decision {
                fs::remove_file(&self.0).unwrap();
            }
        }
    }
    #[test]
    fn revoked_decision_rewrites_surviving_audit_exports_without_touching_failed_target() {
        let (_root, mut cfg) = p0_fixture(2);
        cfg.export_html_report = true;
        cfg.export_csv_report = true;
        let (mut report, _) = run_offload_job(&cfg, None, &NoopFaultInjector, |_| {}).unwrap();
        let destinations = report
            .destinations
            .iter()
            .map(|target| (target.label.clone(), PathBuf::from(&target.resolved_path)))
            .collect::<Vec<_>>();
        let bad_html = destinations[1]
            .1
            .join("_koalacopy_reports")
            .join(format!("offload_{}.html", cfg.naming_context.roll));
        let old_bad = fs::read(&bad_html).unwrap();
        // Exercise the same late-change fault boundary used after a positive
        // decision, without inventing hardware identities for a production run.
        let fault = RemoveAfterDecision(output_path(&cfg, 1));
        fault.before_report_export(1, true);
        recheck_decision_inputs(
            &cfg,
            &mut report,
            &scan_job_source(&cfg).unwrap(),
            &destinations,
            None,
            &mut [MhlSafetyStatus::NotRequested; 2],
            &[None, None],
        )
        .unwrap();
        assert_eq!(report.outcome, TransferOutcome::PartialSuccess);
        rewrite_revoked_reports(
            &cfg,
            &mut report,
            &destinations,
            &[0, 1],
            &cfg.naming_context.roll,
        );
        let healthy_html = fs::read_to_string(
            destinations[0]
                .1
                .join("_koalacopy_reports")
                .join(format!("offload_{}.html", cfg.naming_context.roll)),
        )
        .unwrap();
        assert!(healthy_html.contains("最终判定或报告导出期间目标设备、文件或必需 MHL 已变化"));
        assert!(healthy_html.contains("partial_success"));
        assert_eq!(fs::read(bad_html).unwrap(), old_bad);
        assert!(!report.safe_to_format);
        assert!(!output_path(&cfg, 1).exists());
    }
    #[cfg(windows)]
    struct AddStreamBeforeFinal;
    #[cfg(windows)]
    impl FaultInjector for AddStreamBeforeFinal {
        fn before_final_source_recheck(&self, source: &Path) {
            fs::write(
                format!("{}:late-data", source.join("clip.bin").display()),
                b"unaccounted data",
            )
            .unwrap();
        }
    }
    #[cfg(windows)]
    #[test]
    fn ntfs_ads_cancel_card_eligibility_and_new_streams_fail_final_scope_validation() {
        for late in [false, true] {
            let (_root, cfg) = p0_fixture(1);
            if crate::inspect_source_scope(&cfg.source_path, true)
                .unwrap()
                .source_device
                .file_system
                .as_deref()
                != Some("NTFS")
            {
                return;
            }
            let store = StateStore::open_in_memory().unwrap();
            if late {
                assert!(matches!(
                    run_offload_job(&cfg, Some(&store), &AddStreamBeforeFinal, |_| {}),
                    Err(EngineError::SourceChanged { .. })
                ));
            } else {
                fs::write(
                    format!("{}:extra", cfg.source_path.join("clip.bin").display()),
                    b"user stream",
                )
                .unwrap();
                let (report, _) =
                    run_offload_job(&cfg, Some(&store), &NoopFaultInjector, |_| {}).unwrap();
                assert_eq!(report.outcome, TransferOutcome::Completed);
                assert!(!report.can_format_source());
                let scope = report.source_scope_evidence.unwrap();
                assert!(!scope.complete_inventory);
                assert!(scope
                    .scan_errors
                    .iter()
                    .any(|issue| issue.contains("clip.bin:extra:$DATA")));
                assert_eq!(fs::read(output_path(&cfg, 0)).unwrap(), vec![0x42; 8192]);
            }
        }
    }
}
