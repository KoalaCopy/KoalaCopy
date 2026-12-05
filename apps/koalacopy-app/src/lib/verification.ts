import type { DeviceEvidence, MhlVerifyReport, OffloadJobReport, PartitionLayoutEvidence, SourceScopeEvidence, VerificationStatus } from "../types";

export function verificationStatus(value: unknown): VerificationStatus {
  switch (value) {
    case "not_verified":
    case "stream_verified":
    case "readback_verified":
    case "historical_unverified":
    case "failed":
      return value;
    default:
      return "historical_unverified";
  }
}

export interface LiveSafetyContext { live: boolean; jobId: string }
const nonempty = (value: unknown): value is string => typeof value === "string" && value.trim().length > 0;
const empty = (value: unknown) => Array.isArray(value) && value.length === 0;
const positiveInteger = (value: unknown): value is number => Number.isSafeInteger(value) && (value as number) > 0;
const validNonzeroGuid = (value: unknown): boolean => typeof value === "string"
  && /^[0-9a-f]{8}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{4}-[0-9a-f]{12}$/i.test(value)
  && value !== "00000000-0000-0000-0000-000000000000";

/** Layout success alone cannot prove the entire card. Match the supported,
 * complete, twice-checked single partition to the selected volume extent. */
export function hasConfirmedSinglePartition(layout: PartitionLayoutEvidence | null | undefined): boolean {
  if (!layout || layout.status !== "confirmed" || layout.method !== "windows_ioctl_query_only"
    || !["mbr", "gpt"].includes(layout.partition_style || "")
    || layout.complete !== true || layout.single_data_partition !== true
    || layout.checked_twice !== true || layout.binding_verified !== true
    || layout.error_code !== null || layout.reason !== null
    || layout.partition_count !== 1 || !positiveInteger(layout.partition_slots) || layout.partition_slots > 4096
    || !Array.isArray(layout.partitions) || layout.partitions.length !== 1
    || !positiveInteger(layout.matched_partition_number)
    || !positiveInteger(layout.volume_offset_bytes) || !positiveInteger(layout.volume_length_bytes)
    || !positiveInteger(layout.disk_size_bytes)
    || !nonempty(layout.layout_fingerprint) || !/^[0-9a-f]{64}$/.test(layout.layout_fingerprint)) return false;
  const partition = layout.partitions[0];
  if (!partition || typeof partition !== "object") return false;
  const validType = layout.partition_style === "mbr"
    ? layout.partition_slots % 4 === 0 && [0x01, 0x04, 0x06, 0x07, 0x0b, 0x0c, 0x0e].includes(partition.mbr_type ?? -1)
      && partition.gpt_type === null && partition.gpt_partition_id === null && partition.gpt_attributes === null
    : partition.mbr_type === null && partition.gpt_type === "ebd0a0a2-b9e5-4433-87c0-68b6b72699c7"
      && validNonzeroGuid(partition.gpt_partition_id) && partition.gpt_attributes === 0;
  return validType && partition.kind === "basic_data" && partition.hidden === false && partition.service === false
    && partition.boot === false && partition.rewrite_partition === false
    && partition.partition_number === layout.matched_partition_number
    && positiveInteger(partition.offset_bytes) && positiveInteger(partition.size_bytes)
    && partition.offset_bytes % 512 === 0 && partition.size_bytes % 512 === 0
    && partition.offset_bytes === layout.volume_offset_bytes && partition.size_bytes === layout.volume_length_bytes
    && partition.offset_bytes <= layout.disk_size_bytes && partition.size_bytes <= layout.disk_size_bytes - partition.offset_bytes;
}

export function partitionLayoutPresentation(layout: PartitionLayoutEvidence | null | undefined, zh: boolean): {
  label: string; detail: string; action: string; confirmedScope: boolean;
} {
  const text = (cn: string, en: string) => zh ? cn : en;
  const retry = text("处理后移除并重新添加该源，重新检查范围。", "After resolving the issue, remove and add this source again to recheck its scope.");
  if (hasConfirmedSinglePartition(layout)) return {
    label: text("分区范围已确认", "Partition scope confirmed"),
    detail: text("已两次查询完整布局，并确认当前卷匹配唯一数据分区。", "The complete layout was queried twice and this volume matches the only data partition."),
    action: text("这只确认分区范围；整卡安全条件仍需本次完整读回和独立副本证据。", "This confirms partition scope only. Whole-card safety still requires current full read-back and independent-copy evidence."),
    confirmedScope: true,
  };
  switch (layout?.status) {
    case "confirmed": return {
      label: text("布局已查明 · 整卡范围未通过", "Layout queried · Whole-card scope unconfirmed"),
      detail: positiveInteger(layout.partition_count) && layout.partition_count > 1
        ? text(`设备包含 ${layout.partition_count} 个分区；本策略不能将当前卷视为整张卡。`, `The device contains ${layout.partition_count} partitions; this policy cannot treat this volume as the whole card.`)
        : text("当前卷与唯一普通数据分区的完整匹配证据不足，或包含隐藏、系统用途或启动分区。", "Evidence does not establish an exact match to one ordinary data partition, or the layout contains a hidden, service or boot partition."),
      action: text("请保留源介质。可继续复制所选范围，但不能据此确认整卡格式化资格。", "Keep the source media. You may copy the selected scope, but this does not establish whole-card format eligibility."),
      confirmedScope: false,
    };
    case "permission_denied": return { label: text("分区布局查询权限不足", "Partition layout query denied"),
      detail: text("当前账户未能取得完整分区布局证据。", "The current account could not obtain complete partition layout evidence."),
      action: text("请检查账户的设备访问权限。", "Check the account's device access permissions. ") + retry, confirmedScope: false };
    case "unavailable": return { label: text("暂时无法查询分区布局", "Partition layout unavailable"),
      detail: text("设备未返回可用的完整布局证据。", "The device did not return usable complete layout evidence."),
      action: text("请确认设备仍连接且可访问。", "Confirm that the device is connected and accessible. ") + retry, confirmedScope: false };
    case "unsupported": return { label: text("分区布局暂不支持", "Partition layout unsupported"),
      detail: text("当前布局或设备接口不在已支持的整卡范围判定内。", "This layout or device interface is outside the supported whole-card scope checks."),
      action: text("请保留源介质；可复制所选范围，不能依据此结果格式化整卡。", "Keep the source media. You may copy the selected scope; this result does not authorize whole-card formatting."), confirmedScope: false };
    case "changed": return { label: text("查询期间设备或布局已变化", "Device or layout changed during query"),
      detail: text("两次查询或卷与磁盘绑定不一致，本次布局证据已失效。", "The repeated queries or volume-to-disk binding disagree; this layout evidence is invalidated."),
      action: text("请等待设备连接稳定。", "Wait for the device connection to settle. ") + retry, confirmedScope: false };
    case "invalid": return { label: text("分区布局证据异常", "Invalid partition layout evidence"),
      detail: text("设备返回的布局不完整、相互矛盾或无法可靠解析。", "The returned layout is incomplete, inconsistent or cannot be reliably parsed."),
      action: retry + text("若持续出现，请导出报告以便排查。", " If it persists, export the report for diagnosis."), confirmedScope: false };
    default: return { label: text("分区范围尚未确认", "Partition scope unconfirmed"),
      detail: text("缺少受支持的分区布局证据；旧记录不能确认当前整卡范围。", "Supported partition layout evidence is missing; an older record cannot confirm the current whole-card scope."),
      action: retry, confirmedScope: false };
  }
}
function knownDevice(device: DeviceEvidence | undefined): boolean {
  return !!device && device.classification === "known_local"
    && Array.isArray(device.physical_device_ids) && device.physical_device_ids.length > 0
    && device.physical_device_ids.every(nonempty)
    && new Set(device.physical_device_ids).size === device.physical_device_ids.length
    && nonempty(device.volume_id) && nonempty(device.identity_method);
}

/** All aliases observed on one device form a connected group. Include every
 * source/target observation before counting, even if that copy cannot qualify:
 * an uncounted [x,y] observation must still connect [x] and [y]. */
export function physicalDeviceGroups(devices: Array<DeviceEvidence | undefined>): Map<string, string> {
  const parents = new Map<string, string>();
  const root = (id: string): string => {
    let current = id;
    while (parents.get(current) !== current) current = parents.get(current)!;
    let cursor = id;
    while (cursor !== current) {
      const next = parents.get(cursor)!;
      parents.set(cursor, current);
      cursor = next;
    }
    return current;
  };
  for (const device of devices) {
    const ids = Array.isArray(device?.physical_device_ids) ? device.physical_device_ids.filter(nonempty) : [];
    for (const id of ids) if (!parents.has(id)) parents.set(id, id);
    for (let index = 1; index < ids.length; index++) {
      const left = root(ids[0]), right = root(ids[index]);
      if (left !== right) parents.set(left < right ? right : left, left < right ? left : right);
    }
  }
  return new Map([...parents.keys()].map(id => [id, root(id)]));
}
const sameHashes = (left: unknown, right: unknown) => {
  if (!left || !right || typeof left !== "object" || typeof right !== "object") return false;
  const entries = Object.entries(left);
  const other = right as Record<string, unknown>;
  return entries.length > 0 && entries.length === Object.keys(other).length
    && entries.every(([key, value]) => nonempty(value) && other[key] === value);
};

/** Validate policy v1 proof, never infer an erase decision from progress or copy count. */
export function assessSafetyEvidence(report: OffloadJobReport | null, zh: boolean): { reasons: string[]; independentCopies: number } {
  const message = (cn: string, en: string) => zh ? cn : en;
  if (!report) return { reasons: [message("尚无本次安全判定。", "No current safety decision.")], independentCopies: 0 };
  const scope = report.source_scope_evidence, decision = report.safety_decision;
  if (!scope || !decision) return { reasons: [message("缺少完整的范围与安全策略证据。", "Complete scope and safety-policy evidence are missing.")], independentCopies: 0 };
  const errors: string[] = [];
  const start = Date.parse(report.started_at), end = Date.parse(report.finished_at);
  const inAttempt = (value: unknown) => typeof value === "string" && Number.isFinite(start) && Number.isFinite(end)
    && start <= end && Date.parse(value) >= start && Date.parse(value) <= end;
  if (decision.policy_version !== 1 || decision.job_id !== report.job_id || decision.historical !== false || !inAttempt(decision.evaluated_at))
    errors.push(message("不是本次支持的安全策略结果；需重新核验。", "This is not a current supported safety-policy result. Reverify."));
  if (scope.kind !== "whole_volume" || scope.root_path !== report.source_path || !nonempty(scope.volume_root)
    || scope.source_device?.whole_device_volume !== true || scope.source_device?.is_system !== false)
    errors.push(message("范围未覆盖整张卡的唯一数据卷。目录与单文件不能获得整卡格式化资格。", "The scope does not establish the card's entire data volume. A directory or single file cannot qualify."));
  if (!hasConfirmedSinglePartition(scope.source_device?.partition_layout))
    errors.push(message("缺少当前卷与唯一数据分区匹配的完整分区布局证据。", "Complete partition layout evidence matching the current volume to the only data partition is missing."));
  if (scope.complete_inventory !== true || !empty(scope.scan_errors) || scope.final_source_rechecked !== true
    || !nonempty(scope.manifest_digest) || scope.inventory_files !== report.total_files || scope.inventory_bytes !== report.total_bytes)
    errors.push(message("源清单不完整或最终源内容复核未通过。", "The source inventory or final source recheck is incomplete."));
  if (!knownDevice(scope.source_device)) errors.push(message("源设备物理身份未确认。", "The source's physical device identity is unconfirmed."));
  const files = Array.isArray(report.files) ? report.files : [];
  const targets = Array.isArray(report.destinations) ? report.destinations : [];
  if (report.outcome !== "completed" || !empty(report.errors) || report.verification_status !== "readback_verified"
    || !files.length || files.length !== report.total_files || new Set(files.map(file => file.rel_path)).size !== files.length
    || files.some(file => !nonempty(file.rel_path) || !Number.isSafeInteger(file.size_bytes) || file.size_bytes < 0)
    || files.reduce((sum, file) => sum + file.size_bytes, 0) !== report.total_bytes)
    errors.push(message("任务仍有未解决项目或缺少完整的本次文件结果。", "The task has unresolved items or lacks complete current file results."));
  if (decision.local_evidence_persisted !== true) errors.push(message("验证证据尚未保存到本次会话记录。", "Verification evidence has not been saved to the current session records."));
  if (!["absent", "valid"].includes(decision.source_mhl_status)) errors.push(message("源 MHL 严格检查尚未通过。", "Strict source MHL inspection has not passed."));
  if (typeof decision.required_mhl !== "boolean") errors.push(message("本次 MHL 交付要求未记录。", "The current MHL delivery requirement was not recorded."));
  const proofs = Array.isArray(decision.destinations) ? decision.destinations : [];
  if (proofs.length !== targets.length) errors.push(message("安全证据未覆盖全部目标。", "Safety evidence does not cover every destination."));
  const aliasGroups = physicalDeviceGroups([scope.source_device, ...proofs.map(proof => proof.device)]);
  const groupsFor = (device: DeviceEvidence | undefined) => Array.isArray(device?.physical_device_ids)
    ? device.physical_device_ids.filter(nonempty).map(id => aliasGroups.get(id)!) : [];
  const sourceGroups = new Set(groupsFor(scope.source_device));
  const countedDevices = new Set<string>();
  let counted = 0;
  targets.forEach((target, index) => {
    const proof = proofs[index];
    const complete = target.outcome === "completed" && target.error === null
      && target.verification_status === "readback_verified" && target.cache_bypassed === true
      && files.length > 0 && files.every(file => {
        const evidence = file.destinations?.[index];
        return file.outcome === "completed" && file.error === null && file.destinations?.length === targets.length
          && evidence?.outcome === "completed" && evidence.error === null && evidence.verification_status === "readback_verified"
          && evidence.verification_method === "destination_readback"
          && evidence.cache_bypassed === true && evidence.cache_method === "windows_no_buffering"
          && evidence.job_id === report.job_id && sameHashes(evidence.hashes, file.hashes)
          && evidence.source_scope === report.source_path && nonempty(evidence.source_identity)
          && nonempty(evidence.destination_identity) && inAttempt(evidence.verified_at);
      });
    if (!complete) errors.push(message(`目标 ${index + 1} 未完成本次严格读回，或发生缓存回退。`, `Destination ${index + 1} lacks complete current strict read-back or used buffered fallback.`));
    if (!proof || proof.destination_index !== index || proof.complete_verified_copy !== complete) {
      errors.push(message(`目标 ${index + 1} 安全证据与文件结果不一致。`, `Destination ${index + 1} safety evidence does not match file results.`));
      return;
    }
    if (decision.required_mhl && (proof.mhl_status !== "valid" || !nonempty(target.mhl_manifest_path)))
      errors.push(message(`目标 ${index + 1} 必需的 MHL 未通过严格验证。`, `Destination ${index + 1} required MHL has not passed strict verification.`));
    const independent = knownDevice(scope.source_device) && knownDevice(proof.device)
      && groupsFor(proof.device).every(group => !sourceGroups.has(group));
    if (proof.independent_of_source !== independent)
      errors.push(message(`目标 ${index + 1} 源外独立性证据不一致。`, `Destination ${index + 1} independence evidence is inconsistent.`));
    if (proof.counts_as_independent) {
      if (complete && independent && groupsFor(proof.device).every(group => !countedDevices.has(group))) {
        counted++; groupsFor(proof.device).forEach(group => countedDevices.add(group));
      } else errors.push(message(`目标 ${index + 1} 不能计为独立完整副本。`, `Destination ${index + 1} cannot count as an independent complete copy.`));
    }
  });
  if (!Number.isSafeInteger(decision.required_copies) || decision.required_copies < 2
    || counted < Math.max(2, decision.required_copies) || counted !== decision.independent_verified_copies)
    errors.push(message(`独立合格副本不足：确认 ${counted} 份，至少需要 ${Math.max(2, decision.required_copies || 2)} 份。`, `Insufficient independent copies: ${counted} confirmed; at least ${Math.max(2, decision.required_copies || 2)} required.`));
  return { reasons: errors, independentCopies: counted };
}

export function safetyEvidenceReasons(report: OffloadJobReport | null, zh: boolean): string[] {
  return assessSafetyEvidence(report, zh).reasons;
}

export function hasCurrentSafetyDecision(report: OffloadJobReport | null, context?: LiveSafetyContext): boolean {
  return !!context?.live && !!report && context.jobId === report.job_id && !report.is_demo
    && report.safe_to_format === true && empty(report.safe_format_reasons)
    && report.safety_decision?.eligible === true && empty(report.safety_decision.reasons)
    && safetyEvidenceReasons(report, true).length === 0;
}

export function sourceScopeLabel(scope: SourceScopeEvidence | null | undefined, zh: boolean): string {
  switch (scope?.kind) {
    case "whole_volume": return zh ? "整卷范围" : "Whole-volume scope";
    case "directory": return zh ? "目录范围 · 非整卡" : "Directory scope · Not the whole card";
    case "single_file": return zh ? "单文件范围 · 非整卡" : "Single-file scope · Not the whole card";
    default: return zh ? "范围尚未确认" : "Scope unconfirmed";
  }
}

export function mhlVerificationPassed(report: MhlVerifyReport): boolean {
  return report.validation_policy_version === 1 && report.strict_validation_passed === true
    && Number.isSafeInteger(report.checked_files) && report.checked_files > 0 && empty(report.mismatches)
    && Number.isSafeInteger(report.chain_generations) && report.chain_generations! > 0
    && ["tracked_files", "complete_directory"].includes(report.scope || "");
}

export function verificationPresentation(
  status: unknown,
  cacheBypassed: boolean | undefined,
  zh: boolean,
  demo = false,
): { label: string; tone: "readback" | "neutral" | "unverified" | "stopped" } {
  if (demo) return {
    label: zh ? "演示完成 · 未执行真实校验" : "Demo completed · No real verification",
    tone: "neutral",
  };
  switch (verificationStatus(status)) {
    case "readback_verified":
      return {
        label: cacheBypassed === false
          ? zh ? "所选范围读回通过 · 缓冲读取回退" : "Selected scope read-back passed · Buffered fallback"
          : cacheBypassed === true
            ? zh ? "所选范围读回通过" : "Selected scope read-back passed"
            : zh ? "所选范围读回通过 · 缓存策略未记录" : "Selected scope read-back passed · Cache policy unrecorded",
        tone: cacheBypassed === false || cacheBypassed === undefined ? "unverified" : "readback",
      };
    case "stream_verified":
      return { label: zh ? "流式检查通过（未读回目标）" : "Stream check passed · Destination not read back", tone: "neutral" };
    case "not_verified":
      return { label: zh ? "复制完成 · 未校验" : "Copy completed · Not verified", tone: "neutral" };
    case "failed":
      return { label: zh ? "校验失败" : "Verification failed", tone: "stopped" };
    default:
      return { label: zh ? "历史结果 · 待复核" : "Historical result · Reverification required", tone: "unverified" };
  }
}

export function safeFormatDescription(report: OffloadJobReport | null, zh: boolean, context?: LiveSafetyContext): string {
  if (report?.is_demo)
    return zh ? "浏览器演示不会读写素材，也不会确认格式化资格。" : "The browser demo does not read or write media or confirm format eligibility.";
  if (hasCurrentSafetyDecision(report, context))
    return zh ? `截至 ${report!.safety_decision!.evaluated_at} 满足整卡安全条件；设备或素材变化后需重新核验。`
      : `Whole-card safety conditions met as of ${report!.safety_decision!.evaluated_at}. Reverify after device or media changes.`;
  if (report?.safety_decision && (!context || report.safety_decision.historical
    || (report.safe_to_format === true && !context.live)))
    return zh ? "上次安全判定仅供记录；当前资格待重新核验，请保留源素材。" : "The saved decision is historical. Reverify current eligibility and keep the source.";
  if (verificationStatus(report?.verification_status) === "historical_unverified")
    return zh ? "历史报告缺少本次验证证据，请重新校验并保留源素材。" : "This historical report lacks current verification evidence. Reverify and keep the source.";
  return zh ? "尚未确认整卡格式化资格，请保留源素材。" : "Whole-card format eligibility has not been confirmed. Keep the source.";
}
