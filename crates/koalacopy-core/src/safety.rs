//! A point-in-time safety decision requires both content evidence and a proved
//! source/device scope. Unsupported topology remains unknown, never inferred.
use crate::engine::{scan_job_source, EngineError, OffloadJobConfig, VerifyMode};
use crate::telemetry::JobControlAndTelemetry;
use chrono::Utc;
use koalacopy_hash::{HashAlgorithm, MultiHasher};
use koalacopy_report::{
    physical_device_components, DestinationSafetyEvidence, DeviceClassification, DeviceEvidence,
    MhlSafetyStatus, OffloadJobReport, SafetyDecision, SourceScopeEvidence, SourceScopeKind,
    TransferOutcome, VerificationStatus, SAFETY_POLICY_VERSION,
};
use koalacopy_vfs::{
    capture_file_identity, capture_open_file_identity, inspect_device_topology,
    scan_source_inventory, DeviceTopology, FileIdentity, SourceInventory,
};
use std::io::Read;
use std::{
    collections::{BTreeSet, HashMap},
    fs,
    path::Path,
};

pub fn device_evidence(value: DeviceTopology) -> DeviceEvidence {
    DeviceEvidence {
        classification: match value.classification.as_str() {
            "known_local" => DeviceClassification::KnownLocal,
            "network" => DeviceClassification::Network,
            "virtual" => DeviceClassification::Virtual,
            "cloud" => DeviceClassification::Cloud,
            _ => DeviceClassification::Unknown,
        },
        physical_device_ids: value.physical_device_ids,
        volume_id: value.volume_id,
        file_system: value.file_system,
        volume_root: value.volume_root,
        whole_device_volume: value.whole_device_volume,
        is_system: value.is_system,
        identity_method: value.identity_method,
        reason: value.reason,
        partition_layout: value.partition_layout,
    }
}

/// Preview the selected source using directory and device metadata only.
/// MHL histories are validated by the engine after the user starts a transfer.
pub fn inspect_source_scope(
    path: &Path,
    ignore_system_junk: bool,
) -> Result<SourceScopeEvidence, EngineError> {
    let inventory = scan_source_inventory(path, ignore_system_junk);
    Ok(scope_from_inventory_inner(path, &inventory, false))
}

pub(crate) fn scope_from_inventory(
    path: &Path,
    inventory: &SourceInventory,
) -> SourceScopeEvidence {
    scope_from_inventory_inner(path, inventory, true)
}

fn scope_from_inventory_inner(
    path: &Path,
    inventory: &SourceInventory,
    validate_mhl_history: bool,
) -> SourceScopeEvidence {
    let device = device_evidence(inspect_device_topology(path));
    // The GUID path is the actual volume root, unlike a drive letter that may
    // have been mapped to a subdirectory (for example SUBST).
    let whole_volume = path.is_dir()
        && device.volume_id.as_ref().is_some_and(|root| {
            capture_file_identity(Path::new(root))
                .ok()
                .zip(capture_file_identity(path).ok())
                .is_some_and(|(root, path)| root.stable_key() == path.stable_key())
        });
    let mut scan_errors = inventory.errors.clone();
    scan_errors.extend(inventory.safety_issues.clone());
    let excludes_mhl_history = inventory
        .exclusions
        .iter()
        .any(|item| item.rule == "root_asc_mhl_history_requires_strict_validation");
    if excludes_mhl_history && validate_mhl_history {
        if let Err(error) = koalacopy_mhl::load_latest_generation_records(path) {
            scan_errors.push(error.to_string());
        }
    }
    SourceScopeEvidence {
        kind: if path.is_file() {
            SourceScopeKind::SingleFile
        } else if whole_volume {
            SourceScopeKind::WholeVolume
        } else if path.is_dir() {
            SourceScopeKind::Directory
        } else {
            SourceScopeKind::Unknown
        },
        root_path: path.to_string_lossy().to_string(),
        volume_root: device.volume_root.clone(),
        complete_inventory: scan_errors.is_empty()
            && (!excludes_mhl_history || validate_mhl_history),
        inventory_files: inventory.files.len(),
        inventory_bytes: inventory.files.iter().map(|file| file.size_bytes).sum(),
        final_source_rechecked: false,
        manifest_digest: String::new(),
        source_device: device,
        exclusion_rules: inventory
            .exclusions
            .iter()
            .map(|item| format!("{}: {}", item.relative_path, item.rule))
            .collect(),
        excluded_paths: inventory
            .exclusions
            .iter()
            .map(|item| item.relative_path.clone())
            .collect(),
        scan_errors,
    }
}

fn changed(relative: &str, reason: impl Into<String>) -> EngineError {
    EngineError::SourceChanged {
        rel_path: relative.into(),
        reason: reason.into(),
    }
}

/// Re-enumerate and check source identities in every mode. Only FullReadback reads
/// payloads again: metadata checks cannot prove unchanged same-size content when
/// mtime is restored, so lighter modes never produce final source-content evidence.
pub(crate) fn final_source_recheck<F: FnMut()>(
    cfg: &OffloadJobConfig,
    report: &mut OffloadJobReport,
    identities: &HashMap<String, FileIdentity>,
    control: &JobControlAndTelemetry,
    mut progress: F,
) -> Result<(), EngineError> {
    let verify_content = cfg.verify_mode == VerifyMode::FullReadback;
    if let Some(scope) = &mut report.source_scope_evidence {
        scope.final_source_rechecked = false;
        scope.manifest_digest.clear();
    }
    let entries = scan_job_source(cfg)?;
    if entries.len() != report.files.len()
        || entries.iter().zip(&report.files).any(|(entry, file)| {
            entry.rel_path != file.rel_path || entry.size_bytes != file.size_bytes
        })
    {
        return Err(changed(
            "",
            "source inventory changed before final validation",
        ));
    }
    let initial_scope = report.source_scope_evidence.as_ref();
    let inventory = scan_source_inventory(&cfg.source_path, cfg.ignore_system_junk);
    if !inventory.errors.is_empty() {
        return Err(changed("", inventory.errors.join("; ")));
    }
    if inventory
        .safety_issues
        .iter()
        .any(|issue| !initial_scope.is_some_and(|scope| scope.scan_errors.contains(issue)))
    {
        return Err(changed(
            "",
            "source acquired uncopied streams or other unproven entries before final validation",
        ));
    }
    if cfg.cascade_source_records.is_none()
        && initial_scope.is_some_and(|scope| {
            scope.excluded_paths
                != inventory
                    .exclusions
                    .iter()
                    .map(|item| item.relative_path.clone())
                    .collect::<Vec<_>>()
        })
    {
        return Err(changed(
            "",
            "source exclusions changed before final validation",
        ));
    }
    let mut manifest = verify_content
        .then(|| MultiHasher::new(&[HashAlgorithm::Sha256]))
        .transpose()?;
    let mut complete = verify_content;
    let mut buffer = if verify_content {
        vec![0u8; 1024 * 1024]
    } else {
        Vec::new()
    };
    let mut last_progress = std::time::Instant::now();
    for (entry, file) in entries.iter().zip(&report.files) {
        if control.is_cancelled() {
            return Err(EngineError::Cancelled);
        }
        control.set_current_file(&entry.rel_path);
        let identity = capture_file_identity(&entry.abs_path)
            .map_err(|error| changed(&entry.rel_path, error.to_string()))?;
        if identities.get(&entry.rel_path) != Some(&identity) {
            return Err(changed(
                &entry.rel_path,
                "source identity changed since initial inventory",
            ));
        }
        if !verify_content {
            if last_progress.elapsed() >= std::time::Duration::from_millis(100) {
                progress();
                last_progress = std::time::Instant::now();
            }
            continue;
        }
        let mut options = fs::OpenOptions::new();
        options.read(true);
        #[cfg(windows)]
        {
            use std::os::windows::fs::OpenOptionsExt;
            options.share_mode(1);
        }
        let mut input = options
            .open(&entry.abs_path)
            .map_err(|error| changed(&entry.rel_path, error.to_string()))?;
        if capture_open_file_identity(&input)? != identity {
            return Err(changed(
                &entry.rel_path,
                "source changed before final opening",
            ));
        }
        let mut hasher = MultiHasher::new(&report.algorithms)?;
        let mut size = 0;
        loop {
            if control.is_cancelled() {
                return Err(EngineError::Cancelled);
            }
            let count = input
                .read(&mut buffer)
                .map_err(|error| changed(&entry.rel_path, error.to_string()))?;
            if count == 0 {
                break;
            }
            size += count as u64;
            hasher.update(&buffer[..count]);
            control
                .final_source_recheck_bytes
                .fetch_add(count as u64, std::sync::atomic::Ordering::Relaxed);
            if last_progress.elapsed() >= std::time::Duration::from_millis(100) {
                progress();
                last_progress = std::time::Instant::now();
            }
        }
        let hashes = hasher.finalize();
        if size != file.size_bytes || capture_file_identity(&entry.abs_path)? != identity {
            return Err(changed(&entry.rel_path, "source changed during final read"));
        }
        if file.hashes.is_empty() {
            complete = false;
        } else if file
            .hashes
            .iter()
            .any(|(algorithm, value)| hashes.get(algorithm) != Some(value))
        {
            return Err(changed(
                &entry.rel_path,
                "source content changed since transfer",
            ));
        }
        let record = serde_json::to_vec(&(&entry.rel_path, size, &hashes))
            .map_err(|error| EngineError::InvalidConfig(error.to_string()))?;
        if let Some(manifest) = &mut manifest {
            manifest.update(&(record.len() as u64).to_le_bytes());
            manifest.update(&record);
        }
    }
    let after = scan_job_source(cfg)?;
    let final_inventory = scan_source_inventory(&cfg.source_path, cfg.ignore_system_junk);
    if !final_inventory.errors.is_empty()
        || final_inventory.safety_issues != inventory.safety_issues
        || final_inventory.exclusions != inventory.exclusions
    {
        return Err(changed(
            "",
            "source streams, exclusions or inventory readability changed during final validation",
        ));
    }
    if after.len() != entries.len()
        || after.iter().zip(&entries).any(|(a, b)| {
            a.rel_path != b.rel_path
                || a.size_bytes != b.size_bytes
                || a.mtime_unix_secs != b.mtime_unix_secs
                || a.mtime_nanos != b.mtime_nanos
        })
    {
        return Err(changed(
            "",
            "source inventory changed during final validation",
        ));
    }
    for entry in &after {
        if identities.get(&entry.rel_path) != Some(&capture_file_identity(&entry.abs_path)?) {
            return Err(changed(
                &entry.rel_path,
                "source identity changed during final validation",
            ));
        }
    }
    let current_device = device_evidence(inspect_device_topology(&cfg.source_path));
    progress();
    if let Some(scope) = &mut report.source_scope_evidence {
        if scope.source_device.has_known_physical_identity()
            && (scope.source_device.physical_device_ids != current_device.physical_device_ids
                || scope.source_device.volume_id != current_device.volume_id)
        {
            return Err(changed(
                "",
                "source physical device changed or became unavailable",
            ));
        }
        scope.final_source_rechecked = complete;
        scope.manifest_digest = manifest
            .and_then(|manifest| manifest.finalize().get(&HashAlgorithm::Sha256).cloned())
            .unwrap_or_default();
    }
    Ok(())
}

fn same_device_snapshot(expected: &DeviceEvidence, current: &DeviceEvidence) -> bool {
    current.has_known_physical_identity()
        && expected.classification == current.classification
        && expected.physical_device_ids.iter().collect::<BTreeSet<_>>()
            == current.physical_device_ids.iter().collect::<BTreeSet<_>>()
        && expected.volume_id == current.volume_id
        && expected.identity_method == current.identity_method
}

pub(crate) fn destination_topology_changes(report: &OffloadJobReport) -> Vec<Option<String>> {
    report
        .destinations
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let previous = report.safety_decision.as_ref()?.destinations.get(index)?;
            if !previous.device.has_known_physical_identity() {
                return None;
            }
            let current =
                device_evidence(inspect_device_topology(Path::new(&target.resolved_path)));
            (!same_device_snapshot(&previous.device, &current))
                .then(|| "目标物理设备或连接分组在最终判定前变化或无法重新确认。".into())
        })
        .collect()
}

pub(crate) fn revalidate_source_device(report: &mut OffloadJobReport) -> Result<(), EngineError> {
    let Some(scope) = &report.source_scope_evidence else {
        return Ok(());
    };
    if !scope.source_device.has_known_physical_identity() {
        return Ok(());
    }
    let current = device_evidence(inspect_device_topology(Path::new(&report.source_path)));
    if !same_device_snapshot(&scope.source_device, &current)
        || current.whole_device_volume != scope.source_device.whole_device_volume
        || current.is_system != scope.source_device.is_system
        || (scope.source_device.whole_device_volume
            && current.partition_layout != scope.source_device.partition_layout)
    {
        let error = changed(
            "",
            "source device or partition scope changed before safety decision",
        );
        if let Some(scope) = &mut report.source_scope_evidence {
            scope.final_source_rechecked = false;
            scope.scan_errors.push(error.to_string());
        }
        report.invalidate_safety_decision("源设备或分区范围在最终判定前已变化或无法确认。");
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod topology_tests {
    use super::*;

    #[test]
    fn topology_recheck_rejects_reconnection_lost_aliases_or_unknown_identity() {
        let before = DeviceEvidence {
            classification: DeviceClassification::KnownLocal,
            physical_device_ids: vec!["usb-container:A".into(), "usb-serial:1".into()],
            volume_id: Some("volume-original".into()),
            identity_method: "windows_usb_live_container".into(),
            ..Default::default()
        };
        let mut after = before.clone();
        after.physical_device_ids.reverse();
        assert!(same_device_snapshot(&before, &after));
        after.physical_device_ids = vec!["usb-container:B".into(), "usb-serial:1".into()];
        assert!(!same_device_snapshot(&before, &after));
        after = before.clone();
        after.physical_device_ids.pop();
        assert!(!same_device_snapshot(&before, &after));
        after = before.clone();
        after.classification = DeviceClassification::Unknown;
        assert!(!same_device_snapshot(&before, &after));
        after = before.clone();
        after.volume_id = Some("replacement-volume".into());
        assert!(!same_device_snapshot(&before, &after));
    }
}

pub(crate) fn evaluate_safety(
    report: &mut OffloadJobReport,
    required_copies: usize,
    source_mhl_status: MhlSafetyStatus,
    required_mhl: bool,
    target_mhl: &[MhlSafetyStatus],
    persisted: bool,
) {
    let devices = report
        .destinations
        .iter()
        .map(|target| device_evidence(inspect_device_topology(Path::new(&target.resolved_path))))
        .collect::<Vec<_>>();
    evaluate_safety_with_devices(
        report,
        required_copies,
        source_mhl_status,
        required_mhl,
        target_mhl,
        persisted,
        &devices,
    );
}

pub(crate) fn evaluate_safety_with_devices(
    report: &mut OffloadJobReport,
    required_copies: usize,
    source_mhl_status: MhlSafetyStatus,
    required_mhl: bool,
    target_mhl: &[MhlSafetyStatus],
    persisted: bool,
    devices: &[DeviceEvidence],
) {
    let source = report
        .source_scope_evidence
        .as_ref()
        .map(|scope| &scope.source_device);
    let unknown_source = DeviceEvidence::default();
    let mut all_devices = vec![source.unwrap_or(&unknown_source)];
    all_devices.extend(devices.iter());
    let components = physical_device_components(&all_devices);
    let mut counted = BTreeSet::new();
    let mut copies = 0;
    let destinations = report
        .destinations
        .iter()
        .enumerate()
        .map(|(index, target)| {
            let device = devices.get(index).cloned().unwrap_or_default();
            let complete = target.outcome == TransferOutcome::Completed
                && target.error.is_none()
                && target.verification_status == VerificationStatus::ReadbackVerified
                && target.cache_bypassed
                && report.files.iter().all(|file| {
                    file.outcome == TransferOutcome::Completed
                        && file.error.is_none()
                        && !file.hashes.is_empty()
                        && file.destinations.len() == report.destinations.len()
                        && file.destinations.get(index).is_some_and(|evidence| {
                            evidence.outcome == TransferOutcome::Completed
                                && evidence.error.is_none()
                                && evidence.verification_status
                                    == VerificationStatus::ReadbackVerified
                                && evidence.cache_bypassed
                                && evidence.cache_method == "windows_no_buffering"
                                && evidence.verification_method == "destination_readback"
                                && evidence.job_id == report.job_id
                                && evidence.hashes == file.hashes
                                && evidence.source_scope.as_deref()
                                    == Some(report.source_path.as_str())
                                && evidence
                                    .source_identity
                                    .as_ref()
                                    .is_some_and(|s| !s.is_empty())
                                && evidence
                                    .destination_identity
                                    .as_ref()
                                    .is_some_and(|s| !s.is_empty())
                                && evidence.verified_at.is_some_and(|time| {
                                    time >= report.started_at && time <= report.finished_at
                                })
                        })
                });
            let independent = source.is_some_and(|source| {
                source.has_known_physical_identity()
                    && device.has_known_physical_identity()
                    && components
                        .get(index + 1)
                        .is_some_and(|group| *group != components[0])
            });
            let group = components.get(index + 1).copied();
            let unique = group.is_some_and(|group| !counted.contains(&group));
            let counts = complete && independent && unique;
            if counts {
                copies += 1;
                counted.insert(group.expect("known complete target has a component"));
            }
            let mut reasons = Vec::new();
            if !complete {
                reasons.push("目标缺少本次完整严格读回证据".into());
            }
            if !independent {
                reasons.push("目标物理设备未知或未证明独立于源设备".into());
            }
            if !unique {
                reasons.push("目标与另一份副本位于同一物理设备".into());
            }
            DestinationSafetyEvidence {
                destination_index: index,
                device,
                complete_verified_copy: complete,
                independent_of_source: independent,
                counts_as_independent: counts,
                mhl_status: target_mhl.get(index).copied().unwrap_or_default(),
                reasons,
            }
        })
        .collect();
    report.safety_decision = Some(SafetyDecision {
        policy_version: SAFETY_POLICY_VERSION,
        job_id: report.job_id.clone(),
        evaluated_at: Some(Utc::now()),
        historical: false,
        required_copies: required_copies.max(2),
        independent_verified_copies: copies,
        local_evidence_persisted: persisted,
        source_mhl_status,
        required_mhl,
        destinations,
        eligible: false,
        reasons: Vec::new(),
    });
    report.finished_at = Utc::now();
    let reasons = report.safety_evidence_errors();
    report.safe_to_format = reasons.is_empty();
    report.safe_format_reasons = reasons.clone();
    if let Some(decision) = &mut report.safety_decision {
        decision.eligible = reasons.is_empty();
        decision.reasons = reasons;
    }
}
