"use strict";

// Complete policy-v1 evidence shared by queue lifecycle and presentation tests.
function validPartitionLayout() {
  return { status: "confirmed", method: "windows_ioctl_query_only", partition_style: "mbr",
    partition_count: 1, partition_slots: 4, complete: true, single_data_partition: true,
    checked_twice: true, binding_verified: true, matched_partition_number: 1,
    volume_offset_bytes: 1048576, volume_length_bytes: 1073741824, disk_size_bytes: 1075838976,
    layout_fingerprint: "a".repeat(64), error_code: null, reason: null,
    partitions: [{ partition_number: 1, offset_bytes: 1048576, size_bytes: 1073741824,
      kind: "basic_data", mbr_type: 7, gpt_type: null, gpt_partition_id: null, gpt_attributes: null,
      hidden: false, service: false, boot: false, rewrite_partition: false }] };
}
exports.validPartitionLayout = validPartitionLayout;
exports.validSafetyReport = function validSafetyReport(base = {}) {
  const jobId = base.job_id || "current-attempt";
  const sourcePath = base.source_path || "E:/";
  const device = (id, root) => ({ classification: "known_local", physical_device_ids: [id],
    volume_id: `volume-${id}`, file_system: "exFAT", volume_root: root, whole_device_volume: true,
    is_system: false, identity_method: "windows_storage_device_id", reason: null,
    partition_layout: validPartitionLayout() });
  const targets = ["F:/Backup", "G:/Backup"];
  const hashes = { xxh3: "1234567890abcdef" };
  const report = { ...base, job_id: jobId, source_path: sourcePath, is_demo: false,
    started_at: "2026-12-05T04:00:00Z", finished_at: "2026-12-05T04:01:00Z",
    total_files: 1, total_bytes: 10, outcome: "completed", errors: [],
    verification_status: "readback_verified", safe_to_format: true, safe_format_reasons: [],
    source_scope_evidence: { kind: "whole_volume", root_path: sourcePath, volume_root: sourcePath,
      complete_inventory: true, inventory_files: 1, inventory_bytes: 10, final_source_rechecked: true,
      manifest_digest: "inventory-sha256", source_device: device("source", sourcePath),
      exclusion_rules: [], excluded_paths: [], scan_errors: [] },
    destinations: targets.map((root, index) => ({ label: `Copy ${index + 1}`, resolved_path: root,
      mhl_manifest_path: `${root}/ascmhl/0001.mhl`, cache_bypassed: true, status: "readback_verified",
      verification_status: "readback_verified", outcome: "completed", error: null,
      delivery_status: "completed", delivery_errors: [] })),
    files: [{ rel_path: "clip.mov", size_bytes: 10, hashes, verified: true, retries: 0,
      verification_status: "readback_verified", outcome: "completed", error: null,
      destinations: targets.map((root, index) => ({ destination_path: `${root}/clip.mov`,
        verification_status: "readback_verified", verification_method: "destination_readback",
        cache_bypassed: true, cache_method: "windows_no_buffering", hashes: { ...hashes },
        verified_at: "2026-12-05T04:00:50Z", attempt: 1, source_identity: "source-file-id",
        source_scope: sourcePath, destination_identity: `file-copy-${index}`, job_id: jobId,
        error: null, outcome: "completed", error_stage: null })) }],
    safety_decision: { policy_version: 1, job_id: jobId, evaluated_at: "2026-12-05T04:00:59Z",
      historical: false, required_copies: 2, independent_verified_copies: 2, local_evidence_persisted: true,
      source_mhl_status: "absent", required_mhl: true, eligible: true, reasons: [],
      destinations: targets.map((root, index) => ({ destination_index: index, device: device(`copy-${index}`, root.slice(0, 3)),
        complete_verified_copy: true, independent_of_source: true, counts_as_independent: true, mhl_status: "valid", reasons: [] })) },
  };
  return report;
};
