//! Versioned evidence for a point-in-time whole-card decision, never a permanent
//! permission to erase media. History must be explicitly invalidated on reload.
use std::collections::{BTreeMap, BTreeSet};

use chrono::{DateTime, Utc};
pub use koalacopy_vfs::partition_layout::{
    PartitionLayoutEntry, PartitionLayoutEvidence, PartitionLayoutStatus, PARTITION_LAYOUT_METHOD,
};
use serde::{Deserialize, Serialize};

use crate::{OffloadJobReport, TransferOutcome, VerificationStatus};

pub const SAFETY_POLICY_VERSION: u32 = 1;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SourceScopeKind {
    #[default]
    Unknown,
    SingleFile,
    Directory,
    WholeVolume,
}

impl SourceScopeKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unknown => "unknown",
            Self::SingleFile => "single_file",
            Self::Directory => "directory",
            Self::WholeVolume => "whole_volume",
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum DeviceClassification {
    KnownLocal,
    #[default]
    Unknown,
    Network,
    Virtual,
    Cloud,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct DeviceEvidence {
    pub classification: DeviceClassification,
    pub physical_device_ids: Vec<String>,
    pub volume_id: Option<String>,
    pub file_system: Option<String>,
    pub volume_root: Option<String>,
    pub whole_device_volume: bool,
    pub is_system: bool,
    pub identity_method: String,
    pub reason: Option<String>,
    pub partition_layout: Option<PartitionLayoutEvidence>,
}

impl DeviceEvidence {
    pub fn has_known_physical_identity(&self) -> bool {
        self.classification == DeviceClassification::KnownLocal
            && !self.physical_device_ids.is_empty()
            && self
                .physical_device_ids
                .iter()
                .all(|id| !id.trim().is_empty())
            && self
                .physical_device_ids
                .iter()
                .collect::<BTreeSet<_>>()
                .len()
                == self.physical_device_ids.len()
            && self.volume_id.as_ref().is_some_and(|id| !id.is_empty())
            && !self.identity_method.is_empty()
    }
}

/// Physical identity keys are aliases and conservative shared failure groups,
/// not a count of devices. Merge *all* observed devices before counting copies:
/// A=[x], B=[x,y], C=[y] is one component even when B is not itself counted.
/// Empty/unknown evidence cannot grant eligibility; it may only merge groups.
pub fn physical_device_components(devices: &[&DeviceEvidence]) -> Vec<usize> {
    fn root(parents: &[usize], mut index: usize) -> usize {
        while parents[index] != index {
            index = parents[index];
        }
        index
    }
    let mut parents: Vec<_> = (0..devices.len()).collect();
    let mut owners = BTreeMap::new();
    for (index, device) in devices.iter().enumerate() {
        for id in device
            .physical_device_ids
            .iter()
            .filter(|id| !id.trim().is_empty())
        {
            if let Some(previous) = owners.insert(id, index) {
                let left = root(&parents, previous);
                let right = root(&parents, index);
                parents[right] = left;
            }
        }
    }
    (0..devices.len())
        .map(|index| root(&parents, index))
        .collect()
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct SourceScopeEvidence {
    pub kind: SourceScopeKind,
    pub root_path: String,
    pub volume_root: Option<String>,
    pub complete_inventory: bool,
    pub inventory_files: usize,
    pub inventory_bytes: u64,
    pub final_source_rechecked: bool,
    pub manifest_digest: String,
    pub source_device: DeviceEvidence,
    pub exclusion_rules: Vec<String>,
    pub excluded_paths: Vec<String>,
    pub scan_errors: Vec<String>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MhlSafetyStatus {
    #[default]
    NotChecked,
    NotRequested,
    Absent,
    Valid,
    Invalid,
    Unsupported,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
pub struct DestinationSafetyEvidence {
    pub destination_index: usize,
    pub device: DeviceEvidence,
    pub complete_verified_copy: bool,
    pub independent_of_source: bool,
    pub counts_as_independent: bool,
    pub mhl_status: MhlSafetyStatus,
    pub reasons: Vec<String>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct SafetyDecision {
    pub policy_version: u32,
    pub job_id: String,
    pub evaluated_at: Option<DateTime<Utc>>,
    pub historical: bool,
    pub required_copies: usize,
    pub independent_verified_copies: usize,
    pub local_evidence_persisted: bool,
    pub source_mhl_status: MhlSafetyStatus,
    pub required_mhl: bool,
    pub destinations: Vec<DestinationSafetyEvidence>,
    pub eligible: bool,
    pub reasons: Vec<String>,
}

impl Default for SafetyDecision {
    fn default() -> Self {
        Self {
            policy_version: 0,
            job_id: String::new(),
            evaluated_at: None,
            historical: true,
            required_copies: 2,
            independent_verified_copies: 0,
            local_evidence_persisted: false,
            source_mhl_status: MhlSafetyStatus::NotChecked,
            required_mhl: false,
            destinations: Vec::new(),
            eligible: false,
            reasons: Vec::new(),
        }
    }
}

impl OffloadJobReport {
    /// Checks underlying evidence without trusting either eligibility flag. The
    /// core calls this after final source/target checks and durable evidence saves.
    pub fn safety_evidence_errors(&self) -> Vec<String> {
        let mut errors = Vec::new();
        let Some(scope) = &self.source_scope_evidence else {
            return vec!["缺少已确认的源范围证据，不能判断整卡格式化资格。".into()];
        };
        let Some(decision) = &self.safety_decision else {
            return vec!["缺少本次安全策略判定。".into()];
        };
        if decision.policy_version != SAFETY_POLICY_VERSION
            || decision.job_id != self.job_id
            || decision.historical
            || decision.evaluated_at.is_none()
            || decision
                .evaluated_at
                .is_some_and(|time| time < self.started_at || time > self.finished_at)
        {
            errors.push("安全判定不是本次有效策略结果；历史结果需要重新核验。".into());
        }
        if scope.kind != SourceScopeKind::WholeVolume
            || scope.root_path != self.source_path
            || scope.volume_root.as_deref().is_none_or(str::is_empty)
            || !scope.source_device.whole_device_volume
            || scope.source_device.is_system
        {
            errors.push("所选范围未证明覆盖整张卡的唯一数据卷；目录、单文件或未知分区范围不能授权整卡格式化。".into());
        }
        if !scope
            .source_device
            .partition_layout
            .as_ref()
            .is_some_and(PartitionLayoutEvidence::has_confirmed_single_partition)
        {
            errors.push(
                "缺少经复查并绑定当前卷的完整单数据分区证据，不能确认整卡格式化资格。".into(),
            );
        }
        if !scope.complete_inventory
            || !scope.scan_errors.is_empty()
            || !scope.final_source_rechecked
            || scope.manifest_digest.is_empty()
            || scope.inventory_files != self.total_files
            || scope.inventory_bytes != self.total_bytes
        {
            errors.push("源文件清单不完整或最终源内容复核尚未通过。".into());
        }
        if !scope.source_device.has_known_physical_identity() {
            errors.push("源设备的物理身份未确认，不能证明备份位于源设备之外。".into());
        }
        if self.outcome != TransferOutcome::Completed
            || !self.errors.is_empty()
            || self.verification_status != VerificationStatus::ReadbackVerified
            || self.files.is_empty()
            || self.files.len() != self.total_files
            || self
                .files
                .iter()
                .map(|f| f.size_bytes as u128)
                .sum::<u128>()
                != self.total_bytes as u128
            || self
                .files
                .iter()
                .map(|f| &f.rel_path)
                .collect::<BTreeSet<_>>()
                .len()
                != self.files.len()
        {
            errors.push("任务仍有失败、未处理项目，或缺少完整的当前文件清单。".into());
        }
        if !decision.local_evidence_persisted {
            errors.push("本次验证证据和最终判定尚未可靠保存到本地任务库。".into());
        }
        if !matches!(
            decision.source_mhl_status,
            MhlSafetyStatus::Absent | MhlSafetyStatus::Valid
        ) {
            errors.push("源 MHL 尚未通过严格检查，或使用了不支持的结构。".into());
        }
        if decision.destinations.len() != self.destinations.len() {
            errors.push("安全判定未覆盖全部所选目标。".into());
        }
        let mut devices = vec![&scope.source_device];
        devices.extend(decision.destinations.iter().map(|proof| &proof.device));
        let components = physical_device_components(&devices);
        let mut counted_devices = BTreeSet::new();
        let mut count = 0;
        for (index, target) in self.destinations.iter().enumerate() {
            let complete = target.outcome == TransferOutcome::Completed
                && target.error.is_none()
                && target.verification_status == VerificationStatus::ReadbackVerified
                && target.cache_bypassed
                && self.files.iter().all(|file| {
                    file.outcome == TransferOutcome::Completed
                        && file.error.is_none()
                        && !file.hashes.is_empty()
                        && file.destinations.len() == self.destinations.len()
                        && file.destinations.get(index).is_some_and(|evidence| {
                            evidence.outcome == TransferOutcome::Completed
                                && evidence.error.is_none()
                                && evidence.verification_status
                                    == VerificationStatus::ReadbackVerified
                                && evidence.cache_bypassed
                                && evidence.cache_method == "windows_no_buffering"
                                && evidence.verification_method == "destination_readback"
                                && evidence.job_id == self.job_id
                                && evidence.hashes == file.hashes
                                && evidence.source_scope.as_deref()
                                    == Some(self.source_path.as_str())
                                && evidence
                                    .source_identity
                                    .as_ref()
                                    .is_some_and(|s| !s.is_empty())
                                && evidence
                                    .destination_identity
                                    .as_ref()
                                    .is_some_and(|s| !s.is_empty())
                                && evidence.verified_at.is_some_and(|time| {
                                    time >= self.started_at && time <= self.finished_at
                                })
                        })
                });
            if !complete {
                errors.push(format!(
                    "目标 {} 未完整完成本次严格读回，或发生缓存策略回退。",
                    index + 1
                ));
            }
            let Some(proof) = decision.destinations.get(index) else {
                continue;
            };
            if proof.destination_index != index || proof.complete_verified_copy != complete {
                errors.push(format!("目标 {} 的安全证据与媒体结果不一致。", index + 1));
            }
            if decision.required_mhl
                && (proof.mhl_status != MhlSafetyStatus::Valid
                    || target.mhl_manifest_path.is_none())
            {
                errors.push(format!(
                    "目标 {} 的必需 MHL 尚未可靠生成并严格验证。",
                    index + 1
                ));
            }
            let independent = scope.source_device.has_known_physical_identity()
                && proof.device.has_known_physical_identity()
                && components[index + 1] != components[0];
            if proof.independent_of_source != independent {
                errors.push(format!("目标 {} 的源外设备独立性证据不一致。", index + 1));
            }
            if proof.counts_as_independent {
                let unique = !counted_devices.contains(&components[index + 1]);
                if complete && independent && unique {
                    count += 1;
                    counted_devices.insert(components[index + 1]);
                } else {
                    errors.push(format!("目标 {} 不能计作独立完整副本。", index + 1));
                }
            }
        }
        if decision.required_copies < 2
            || count < decision.required_copies.max(2)
            || count != decision.independent_verified_copies
        {
            errors.push(format!(
                "独立合格副本不足：已确认 {count} 份，至少需要 {} 份。",
                decision.required_copies.max(2)
            ));
        }
        errors
    }

    /// Keep historical evidence for review, but never retain a live erase badge.
    pub fn invalidate_safety_decision(&mut self, reason: impl Into<String>) {
        self.safe_to_format = false;
        if let Some(decision) = &mut self.safety_decision {
            decision.historical = true;
            decision.eligible = false;
        }
        let reason = reason.into();
        if !self.safe_format_reasons.contains(&reason) {
            self.safe_format_reasons.push(reason);
        }
    }
}
