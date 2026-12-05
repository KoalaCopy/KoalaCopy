export type HashAlgorithm = "xxh3" | "xxh64" | "xxh128" | "md5" | "sha256";

export type VerifyMode = "full_readback" | "in_flight_stream" | "none";
export type TransferOutcome = "pending" | "completed" | "partial_success" | "failed" | "cancelled" | "interrupted";
export type DeliveryStatus = "not_requested" | "pending" | "completed" | "failed";
export type SourceScopeKind = "unknown" | "single_file" | "directory" | "whole_volume";
export type MhlSafetyStatus = "not_checked" | "not_requested" | "absent" | "valid" | "invalid" | "unsupported";
export type PartitionLayoutStatus = "confirmed" | "permission_denied" | "unavailable" | "unsupported" | "changed" | "invalid";
export interface PartitionLayoutEntry {
  partition_number: number;
  offset_bytes: number;
  size_bytes: number;
  kind: string;
  mbr_type: number | null;
  gpt_type: string | null;
  gpt_partition_id: string | null;
  gpt_attributes: number | null;
  hidden: boolean;
  service: boolean;
  boot: boolean;
  rewrite_partition: boolean;
}
export interface PartitionLayoutEvidence {
  status: PartitionLayoutStatus;
  method: string;
  partition_style: string | null;
  partition_count: number;
  partition_slots: number;
  complete: boolean;
  single_data_partition: boolean;
  checked_twice: boolean;
  binding_verified: boolean;
  matched_partition_number: number | null;
  volume_offset_bytes: number | null;
  volume_length_bytes: number | null;
  disk_size_bytes: number | null;
  layout_fingerprint: string | null;
  error_code: number | null;
  reason: string | null;
  partitions: PartitionLayoutEntry[];
}
export interface DeviceEvidence {
  classification: "known_local" | "unknown" | "network" | "virtual" | "cloud";
  physical_device_ids: string[];
  volume_id: string | null;
  file_system: string | null;
  volume_root: string | null;
  whole_device_volume: boolean;
  is_system: boolean;
  identity_method: string;
  reason: string | null;
  partition_layout?: PartitionLayoutEvidence | null;
}
export interface SourceScopeEvidence {
  kind: SourceScopeKind;
  root_path: string;
  volume_root: string | null;
  complete_inventory: boolean;
  inventory_files: number;
  inventory_bytes: number;
  final_source_rechecked: boolean;
  manifest_digest: string;
  source_device: DeviceEvidence;
  exclusion_rules: string[];
  excluded_paths: string[];
  scan_errors: string[];
}
export interface DestinationSafetyEvidence {
  destination_index: number;
  device: DeviceEvidence;
  complete_verified_copy: boolean;
  independent_of_source: boolean;
  counts_as_independent: boolean;
  mhl_status: MhlSafetyStatus;
  reasons: string[];
}
export interface SafetyDecision {
  policy_version: number;
  job_id: string;
  evaluated_at: string | null;
  historical: boolean;
  required_copies: number;
  independent_verified_copies: number;
  local_evidence_persisted: boolean;
  source_mhl_status: MhlSafetyStatus;
  required_mhl: boolean;
  destinations: DestinationSafetyEvidence[];
  eligible: boolean;
  reasons: string[];
}

export type VerificationStatus =
  | "not_verified"
  | "stream_verified"
  | "readback_verified"
  | "historical_unverified"
  | "failed";

export type ConflictPolicy = "verify_or_abort" | "overwrite";

export type JobPhase =
  | "prechecking"
  | "copying"
  | "verifying"
  | "final_source_recheck"
  | "generating_mhl_and_reports"
  | "completed"
  | "partial_success"
  | "interrupted"
  | "cancelled"
  | "failed";

export type SystemOs = "windows" | "macos" | "linux";
export type CloudProvider =
  | "google_drive"
  | "onedrive"
  | "dropbox"
  | "icloud"
  | "baidu_netdisk"
  | "aliyun_drive"
  | "quark"
  | "cloud_115"
  | "pcloud";

export interface VolumeInfo {
  name: string;
  mount_point: string;
  file_system: string;
  total_bytes: number;
  available_bytes: number;
  is_removable: boolean;
  is_read_only: boolean;
  system_os: SystemOs | null;
  cloud_provider: CloudProvider | null;
  device_topology?: DeviceEvidence;
}

export interface CameraSourceCandidate {
  path: string;
  label: string;
}

export interface SourceInspection {
  path: string;
  file_count: number;
  total_bytes: number;
  detected_camera: string | null;
  upstream_mhl_generation: number | null;
  source_scope_evidence?: SourceScopeEvidence | null;
  /** Legacy fields; source selection defers MHL checks to transfer setup. */
  mhl_inspection?: MhlInspection | null;
  mhl_error?: string | null;
}
export interface MhlInspection {
  status: "absent" | "valid" | "invalid" | "unsupported";
  generation_count: number;
  current_file_count: number;
  scope: string;
}

export interface NamingContext {
  project: string;
  day: string;
  cam: string;
  roll: string;
  card_label: string;
  sequence: number;
  date_yyyymmdd: string;
}

export interface DestinationSpec {
  label: string;
  base_path: string;
}

export interface OffloadJobConfig {
  job_id: string;
  queue_entry_id?: string;
  resolved_output_subfolder?: string;
  resume_from_job_id?: string;
  repair_destination_indices?: number[];
  source_path: string;
  destinations: DestinationSpec[];
  naming_template: string;
  naming_context: NamingContext;
  algorithms: HashAlgorithm[];
  verify_mode: VerifyMode;
  conflict_policy: ConflictPolicy;
  ignore_system_junk: boolean;
  /** Ignore saved checkpoints and read existing copies again on an explicit retry. */
  force_reverify?: boolean;
  /** Exact successful upstream payload used by a cascaded copy. */
  cascade_source_records?: FileTransferRecord[];
  generate_asc_mhl: boolean;
  export_html_report: boolean;
  export_csv_report: boolean;
  min_verified_copies_for_safe_format: number;
  max_retries: number;
  mobile_memory_profile: boolean;
  operator_name: string | null;
}

export interface DestinationTelemetry {
  label: string;
  resolved_path: string;
  bytes_written: number;
  bytes_verified: number;
  write_mbps?: number;
  readback_mbps?: number;
  completed_files: number;
  verification_status?: VerificationStatus;
  outcome?: TransferOutcome;
  error?: string | null;
}

export interface TelemetrySnapshot {
  job_id: string;
  phase: JobPhase;
  current_file: string;
  total_files: number;
  completed_files: number;
  total_bytes: number;
  source_bytes_read: number;
  source_io_bytes_read?: number;
  source_read_mbps?: number;
  final_source_recheck_bytes?: number;
  final_source_recheck_mbps?: number;
  elapsed_secs: number;
  throughput_mbps: number;
  eta_seconds: number | null;
  retries_triggered: number;
  safe_to_format: boolean;
  safe_format_reasons?: string[];
  destinations: DestinationTelemetry[];
}

export interface DestinationSummary {
  label: string;
  resolved_path: string;
  mhl_manifest_path: string | null;
  html_report_path?: string | null;
  cache_bypassed: boolean;
  status: string;
  /** Absent on legacy reports; never infer this from status or verify_mode. */
  verification_status?: VerificationStatus;
  outcome?: TransferOutcome;
  error?: string | null;
  delivery_status?: DeliveryStatus;
  delivery_errors?: string[];
}

export interface FileDestinationEvidence {
  destination_path: string;
  verification_status: VerificationStatus;
  verification_method: string;
  cache_bypassed: boolean;
  /** Actual OS read policy; absent/empty on earlier evidence records. */
  cache_method?: string;
  hashes: Partial<Record<HashAlgorithm, string>>;
  verified_at: string | null;
  attempt: number;
  source_identity: string | null;
  source_scope: string | null;
  destination_identity: string | null;
  job_id: string;
  error: string | null;
  outcome?: TransferOutcome;
  error_stage?: string | null;
}

export interface FileTransferRecord {
  rel_path: string;
  size_bytes: number;
  hashes: Partial<Record<HashAlgorithm, string>>;
  retries: number;
  verified: boolean;
  error: string | null;
  verification_status?: VerificationStatus;
  destinations?: FileDestinationEvidence[];
  outcome?: TransferOutcome;
}

/** Execution diagnostics only; these counters are not verification or format evidence. */
export interface CopyPerformance {
  source_read_ahead_enabled: boolean;
  source_read_ahead_reason: string;
  source_read_ahead_fallback: string | null;
  buffer_budget_bytes: number;
  lookahead_window_bytes: number;
  max_open_source_files: number;
  source_io_bytes_read: number;
  file_processing_secs: number;
  final_source_recheck_secs: number;
  final_source_recheck_bytes: number;
}

export interface OffloadJobReport {
  performance?: CopyPerformance | null;
  job_id: string;
  project_name: string;
  camera_and_roll: string;
  operator_name: string | null;
  detected_camera_format: string | null;
  source_path: string;
  source_scope_evidence?: SourceScopeEvidence | null;
  safety_decision?: SafetyDecision | null;
  verify_mode: string;
  algorithms: HashAlgorithm[];
  started_at: string;
  finished_at: string;
  duration_secs: number;
  total_files: number;
  total_bytes: number;
  average_speed_mbps: number;
  safe_to_format: boolean;
  verification_status?: VerificationStatus;
  safe_format_reasons?: string[];
  /** Browser-only simulation marker; never used as native verification evidence. */
  is_demo?: boolean;
  outcome?: TransferOutcome;
  errors?: string[];
  delivery_status?: DeliveryStatus;
  delivery_errors?: string[];
  destinations: DestinationSummary[];
  files: FileTransferRecord[];
}

export type DurableQueueState = "queued" | "running" | "cancelling" | "completed" | "partial_success" | "failed" | "cancelled" | "interrupted" | "abandoned";

export interface DurableQueueRecord {
  id: string;
  position: number;
  state: DurableQueueState;
  config: OffloadJobConfig;
  resolved_destinations: { label: string; resolved_path: string }[];
  depends_on_id?: string | null;
  cascade_source_index?: number | null;
  ui_payload?: unknown;
  active_attempt_id?: string | null;
  last_attempt_id?: string | null;
  attempt_count: number;
  latest_report?: OffloadJobReport | null;
  last_error?: string | null;
  recovery_issues?: string[];
  source_snapshot?: { files: { size_bytes: number }[] } | null;
  updated_at: string;
}

export interface PersistentQueueSnapshot { jobs: DurableQueueRecord[]; paused: boolean }
export interface ClaimedQueueJob {
  record: DurableQueueRecord;
  attempt_id: string;
  config: OffloadJobConfig;
  target_indices: number[];
}
export interface QueueRelocation {
  sourcePath?: string;
  destinationPaths?: Array<string | null>;
}
export interface PersistentQueueAttempt {
  attempt_id: string;
  queue_id: string;
  sequence: number;
  state: DurableQueueState;
  config: OffloadJobConfig;
  started_at: string;
  finished_at: string | null;
  error: string | null;
  report: OffloadJobReport | null;
}

export interface MhlVerifyReport {
  root_path: string;
  generation_nr: number;
  manifest_file: string;
  checked_files: number;
  verified_bytes: number;
  mismatches: Array<{ rel_path: string; reason: string }>;
  validation_policy_version?: number;
  strict_validation_passed?: boolean;
  chain_generations?: number;
  scope?: string;
  cache_bypassed?: boolean;
}

export interface WorkflowPreset {
  id: string;
  name: string;
  naming_template: string;
  algorithms: HashAlgorithm[];
  verify_mode: string;
  generate_asc_mhl: boolean;
  generate_html_report: boolean;
  webhook_url: string | null;
}
