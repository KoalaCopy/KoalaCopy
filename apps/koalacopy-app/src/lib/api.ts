import { Channel, invoke } from "@tauri-apps/api/core";
import { open, save } from "@tauri-apps/plugin-dialog";
import type {
  CameraSourceCandidate,
  MhlVerifyReport,
  NamingContext,
  OffloadJobConfig,
  OffloadJobReport,
  SourceInspection,
  TelemetrySnapshot,
  VolumeInfo,
  WorkflowPreset,
  DurableQueueRecord,
  PersistentQueueSnapshot,
  ClaimedQueueJob,
  QueueRelocation,
  PersistentQueueAttempt,
} from "../types";
import type { TransferQueueItem } from "./transferQueue";

export function isTauriRuntime(): boolean {
  return typeof window !== "undefined" && "__TAURI_INTERNALS__" in window;
}

export function formatBytes(bytes: number): string {
  if (bytes <= 0) return "0 B";
  const units = ["B", "KB", "MB", "GB", "TB"];
  const idx = Math.min(Math.floor(Math.log10(bytes) / 3), units.length - 1);
  const val = bytes / Math.pow(1000, idx);
  return `${val.toFixed(idx >= 3 ? 2 : 1)} ${units[idx]}`;
}

export function formatDuration(seconds: number): string {
  if (!Number.isFinite(seconds) || seconds < 0) return "0.0s";
  if (seconds < 60) {
    return `${seconds.toFixed(1)}s`;
  }
  const totalSecs = Math.round(seconds);
  const hrs = Math.floor(totalSecs / 3600);
  const mins = Math.floor((totalSecs % 3600) / 60);
  const secs = totalSecs % 60;
  if (hrs > 0) {
    return `${hrs}h ${String(mins).padStart(2, "0")}m ${String(secs).padStart(2, "0")}s`;
  }
  return `${String(mins).padStart(2, "0")}m ${String(secs).padStart(2, "0")}s`;
}

export async function openLocalPath(path: string): Promise<void> {
  if (!isTauriRuntime()) return;
  await invoke("open_local_path", { path });
}

let demoDestinationIndex = 0;
const demoCancellations = new Map<string, () => void>();

export async function pickFolderDialog(
  title: string,
  purpose: "source" | "destination" | "verify" = "source",
  defaultPath?: string,
): Promise<string | null> {
  if (!isTauriRuntime()) {
    if (defaultPath) return `${defaultPath.replace(/[\\/]+$/, "")}/${purpose === "verify" ? "Backup" : "Media"}`;
    if (purpose === "destination") {
      const paths = ["/Volumes/Work_SSD", "/Volumes/Shuttle_B"];
      return paths[demoDestinationIndex++ % paths.length];
    }
    return purpose === "verify" ? "/Volumes/Work_SSD" : "/Volumes/SONY_A001";
  }
  const selected = await open({
    directory: true,
    multiple: false,
    title,
    defaultPath,
  });
  return typeof selected === "string" ? selected : null;
}

export interface DiskFolder { name: string; path: string }
export interface DiskVerifyResult {
  reports: MhlVerifyReport[];
  errors: { path: string; message: string }[];
}
export async function listDiskFolders(path: string): Promise<DiskFolder[]> {
  if (!isTauriRuntime()) return ["DCIM", "PRIVATE", "Backup"].map(name => ({ name, path: `${path.replace(/[\\/]+$/, "")}/${name}` }));
  return invoke("list_disk_folders", { path });
}
export async function renameDisk(path: string, label: string): Promise<void> {
  if (!isTauriRuntime()) throw new Error("磁盘重命名需要 Windows 桌面版 / Requires the Windows desktop app.");
  await invoke("rename_disk", { path, label });
}
export async function ejectDisk(path: string): Promise<void> {
  if (!isTauriRuntime()) throw new Error("安全弹出需要 Windows 桌面版 / Requires the Windows desktop app.");
  await invoke("eject_disk", { path });
}
export async function verifyDiskMhl(path: string): Promise<DiskVerifyResult> {
  if (!isTauriRuntime()) return {
    reports: [],
    errors: [{ path, message: "浏览器演示未读取或校验真实文件 / Browser demo does not read or verify real files." }],
  };
  return invoke("verify_disk_mhl", { path });
}

export async function fetchVolumes(): Promise<VolumeInfo[]> {
  if (!isTauriRuntime()) {
    return [
      {
        name: "SONY_CFX_A001",
        mount_point: "/Volumes/SONY_A001",
        file_system: "exFAT",
        total_bytes: 160_000_000_000,
        available_bytes: 32_000_000_000,
        is_removable: true,
        is_read_only: true,
        system_os: null,
        cloud_provider: null,
      },
      {
        name: "Work_NVMe_SSD",
        mount_point: "/Volumes/Work_SSD",
        file_system: "APFS",
        total_bytes: 2_000_000_000_000,
        available_bytes: 1_420_000_000_000,
        is_removable: true,
        is_read_only: false,
        system_os: null,
        cloud_provider: null,
      },
      {
        name: "Shuttle_RAID_B",
        mount_point: "/Volumes/Shuttle_B",
        file_system: "exFAT",
        total_bytes: 4_000_000_000_000,
        available_bytes: 3_100_000_000_000,
        is_removable: true,
        is_read_only: false,
        system_os: null,
        cloud_provider: null,
      },
    ];
  }
  return invoke<VolumeInfo[]>("list_volumes");
}

export async function discoverCameraSources(): Promise<CameraSourceCandidate[]> {
  if (!isTauriRuntime()) {
    return [{
      path: "/Volumes/SONY_A001/DCIM",
      label: "SONY_CFX_A001_DCIM",
    }];
  }
  return invoke<CameraSourceCandidate[]>("discover_camera_sources");
}

export async function inspectSourcePath(
  path: string,
): Promise<SourceInspection> {
  if (!isTauriRuntime()) {
    return {
      path,
      file_count: 48,
      total_bytes: 128_000_000_000,
      detected_camera: "Sony XAVC / Alpha / FX Cinema",
      upstream_mhl_generation: null,
    };
  }
  return invoke<SourceInspection>("inspect_source", { path });
}

export async function resolveTemplatePreview(
  template: string,
  context: NamingContext,
): Promise<string> {
  if (!isTauriRuntime()) {
    // Match the native resolver so the preview and resulting folder agree.
    const sanitize = (value: string) =>
      value
        .trim()
        .replace(/[<>:"/\\|?*\x00-\x1f\x7f-\x9f]/g, "_")
        .replace(/^\.+|\.+$/g, "");
    if (!template.trim()) return sanitize(context.roll);
    const values: Record<string, string> = {
      date: context.date_yyyymmdd,
      project: context.project,
      day: context.day,
      cam: context.cam,
      roll: context.roll,
      card_label: context.card_label,
      seq: String(context.sequence).padStart(3, "0"),
    };
    return template
      .trim()
      .replace(
        /\{(date|project|day|cam|roll|card_label|seq)\}/g,
        (_, key: string) => sanitize(values[key]),
      )
      .split(/[\\/]/)
      .map(sanitize)
      .filter(Boolean)
      .join("/");
  }
  return invoke<string>("preview_resolved_template", { template, context });
}

export async function executeOffloadJob(
  config: OffloadJobConfig,
  webhookUrl: string | null,
  onSnapshot: (snap: TelemetrySnapshot) => void,
): Promise<OffloadJobReport> {
  if (!isTauriRuntime()) {
    return runBrowserDemoSimulation(config, onSnapshot);
  }

  const channel = new Channel<TelemetrySnapshot>();
  channel.onmessage = (message) => {
    onSnapshot(message);
  };

  return invoke<OffloadJobReport>("start_offload_job", {
    config,
    webhookUrl,
    onTelemetry: channel,
  });
}

export async function cancelActiveJob(jobId: string): Promise<boolean> {
  if (!isTauriRuntime()) {
    const cancel = demoCancellations.get(jobId);
    if (!cancel) return false;
    cancel();
    return true;
  }
  return invoke<boolean>("cancel_offload_job", { jobId });
}

export async function verifyMhlDirectory(
  path: string,
): Promise<MhlVerifyReport> {
  if (!isTauriRuntime()) {
    throw new Error("真实 MHL 校验需要桌面应用 / Real MHL verification requires the desktop app.");
  }
  return invoke<MhlVerifyReport>("verify_mhl_folder", { path });
}

export async function fetchRecentReports(): Promise<OffloadJobReport[]> {
  if (!isTauriRuntime()) return [];
  return invoke<OffloadJobReport[]>("list_recent_reports");
}

export async function loadPersistentQueue(): Promise<PersistentQueueSnapshot> {
  return invoke("load_persistent_queue");
}

export async function persistQueuedItems(items: TransferQueueItem[]): Promise<DurableQueueRecord[]> {
  return invoke("enqueue_persistent_jobs", { jobs: items.map((item) => ({
    id: item.id,
    config: item.config,
    depends_on_id: item.dependsOnId || null,
    cascade_source_index: item.cascadeSourceIndex ?? null,
    ui_payload: item,
  })) });
}

export async function claimPersistentJob(id: string, targetIndices?: number[]): Promise<ClaimedQueueJob> {
  return invoke("claim_persistent_job", { id, targetIndices: targetIndices || null });
}
export async function requeuePersistentJob(id: string, targetIndices?: number[]): Promise<DurableQueueRecord> {
  return invoke("requeue_persistent_job", { id, targetIndices: targetIndices || null });
}
export async function abandonPersistentJob(id: string): Promise<DurableQueueRecord> {
  return invoke("abandon_persistent_job", { id });
}
export async function relocatePersistentJob(id: string, changes: QueueRelocation): Promise<DurableQueueRecord> {
  return invoke("relocate_persistent_job", { id, ...changes });
}
export async function getPersistentJobReport(jobId: string): Promise<OffloadJobReport | null> {
  if (!isTauriRuntime()) return null;
  return invoke("get_persistent_job_report", { jobId });
}
export async function listPersistentAttempts(id: string): Promise<PersistentQueueAttempt[]> {
  if (!isTauriRuntime()) return [];
  return invoke("list_persistent_attempts", { id });
}
export async function exportPersistentJobReport(jobId: string, format: "json" | "html" | "csv"): Promise<string | null> {
  if (!isTauriRuntime()) throw new Error("导出本地结果需要桌面应用 / Export requires the desktop app.");
  const outputPath = await save({ title: "导出任务结果 / Export job result", defaultPath: `koalacopy-${jobId}.${format}`,
    filters: [{ name: format.toUpperCase(), extensions: [format] }] });
  if (!outputPath) return null;
  return invoke("export_job_report", { jobId, format, outputPath });
}

export async function fetchPresets(): Promise<WorkflowPreset[]> {
  if (!isTauriRuntime()) return [];
  return invoke<WorkflowPreset[]>("list_presets");
}

export async function persistPreset(preset: WorkflowPreset): Promise<void> {
  if (!isTauriRuntime()) return;
  await invoke("save_preset", { preset });
}

async function runBrowserDemoSimulation(
  config: OffloadJobConfig,
  onSnapshot: (snap: TelemetrySnapshot) => void,
): Promise<OffloadJobReport> {
  const demoBytes = 128_000_000_000;
  const demoCount = 48;
  const files = config.cascade_source_records
    ? structuredClone(config.cascade_source_records)
    : Array.from({ length: demoCount }, (_, index) => ({
        rel_path: `PRIVATE/M4ROOT/CLIP/C${String(index + 1).padStart(4, "0")}.MP4`,
        size_bytes: Math.floor(demoBytes / demoCount) + (index < demoBytes % demoCount ? 1 : 0),
        // Synthetic records belong only to this browser preview's simulated media.
        hashes: Object.fromEntries(config.algorithms.map((algorithm) => [
          algorithm,
          (index + 1).toString(16).padStart(algorithm === "sha256" ? 64 : algorithm === "md5" || algorithm === "xxh128" ? 32 : 16, "0"),
        ])),
        retries: 0,
        verified: false,
        verification_status: "not_verified" as const,
        destinations: [],
        error: null,
      }));
  const totalBytes = files.reduce((sum, file) => sum + file.size_bytes, 0);
  const totalFiles = files.length;
  const resolvedSubfolder = await resolveTemplatePreview(
    config.naming_template,
    config.naming_context,
  );
  const destinationPaths = config.destinations.map(
    (d) => `${d.base_path.replace(/[\\/]+$/, "")}/${resolvedSubfolder}`,
  );
  const startedAt = new Date();
  const readback = config.verify_mode === "full_readback";
  const copySteps = readback ? 12 : 22;
  const finalStep = 24;
  for (const file of files) {
    file.verified = false;
    file.verification_status = "not_verified";
    file.destinations = [];
  }
  const verifyLabel = {
    full_readback: "Source + Physical Read-back",
    in_flight_stream: "In-Flight Stream Hash",
    none: "Unverified Copy",
  }[config.verify_mode];
  return new Promise((resolve, reject) => {
    let step = 0;
    let snapshot: TelemetrySnapshot = {
      job_id: config.job_id,
      phase: "prechecking",
      current_file: "",
      total_files: totalFiles,
      completed_files: 0,
      total_bytes: totalBytes,
      source_bytes_read: 0,
      elapsed_secs: 0,
      throughput_mbps: 0,
      eta_seconds: 12,
      retries_triggered: 0,
      safe_to_format: false,
      destinations: config.destinations.map((d, index) => ({
        label: d.label,
        resolved_path: destinationPaths[index],
        bytes_written: 0,
        bytes_verified: 0,
        completed_files: 0,
      })),
    };
    const timer = setInterval(() => {
      step += 1;
      const copyRatio = Math.min(step / copySteps, 1);
      const verifyRatio = readback
        ? Math.max(0, Math.min((step - copySteps) / 10, 1))
        : 0;
      const isDone = step >= finalStep;
      const elapsed = (Date.now() - startedAt.getTime()) / 1000;
      const completedRatio = readback ? verifyRatio : copyRatio;

      snapshot = {
        job_id: config.job_id,
        phase: isDone
          ? "completed"
          : step > 22
            ? "generating_mhl_and_reports"
            : step <= copySteps
              ? "copying"
              : "verifying",
        current_file:
          step > 22
            ? ""
            : files[Math.min(totalFiles - 1, Math.max(0, Math.ceil(
                (readback && step > copySteps ? verifyRatio : copyRatio) * totalFiles,
              ) - 1))]?.rel_path || "",
        total_files: totalFiles,
        completed_files: Math.floor(completedRatio * totalFiles),
        total_bytes: totalBytes,
        source_bytes_read: Math.floor(copyRatio * totalBytes),
        elapsed_secs: elapsed,
        throughput_mbps:
          step > 22
            ? 0
            : totalBytes /
              1_000_000 /
              ((step <= copySteps ? copySteps : 10) * 0.5),
        eta_seconds: Math.max((finalStep - step) * 0.5, 0),
        retries_triggered: 0,
        safe_to_format: false,
        destinations: config.destinations.map((d, idx) => ({
          label: d.label,
          resolved_path: destinationPaths[idx],
          bytes_written: Math.floor(copyRatio * totalBytes),
          bytes_verified: Math.floor(verifyRatio * totalBytes),
          completed_files: Math.floor(completedRatio * totalFiles),
        })),
      };
      onSnapshot(snapshot);

      if (isDone) {
        clearInterval(timer);
        demoCancellations.delete(config.job_id);
        const now = new Date().toISOString();
        resolve({
          job_id: config.job_id,
          project_name: config.naming_context.project,
          camera_and_roll: `${config.naming_context.cam}_${config.naming_context.roll}`,
          operator_name: config.operator_name,
          detected_camera_format: "Sony XAVC / Alpha / FX Cinema",
          source_path: config.source_path,
          verify_mode: verifyLabel,
          algorithms: config.algorithms,
          started_at: startedAt.toISOString(),
          finished_at: now,
          duration_secs: elapsed,
          total_files: totalFiles,
          total_bytes: totalBytes,
          average_speed_mbps: totalBytes / 1_000_000 / Math.max(elapsed, 0.001),
          safe_to_format: false,
          verification_status: "not_verified",
          safe_format_reasons: ["浏览器演示未执行真实文件复制或校验。"],
          is_demo: true,
          files,
          destinations: config.destinations.map((d, idx) => ({
            label: d.label,
            resolved_path: destinationPaths[idx],
            mhl_manifest_path: null,
            html_report_path: null,
            cache_bypassed: false,
            verification_status: "not_verified",
            status: "DEMO",
          })),
        });
      }
    }, 500);
    demoCancellations.set(config.job_id, () => {
      clearInterval(timer);
      demoCancellations.delete(config.job_id);
      onSnapshot({
        ...snapshot,
        phase: "cancelled",
        throughput_mbps: 0,
        eta_seconds: null,
        safe_to_format: false,
      });
      reject(new DOMException("Preview backup cancelled", "AbortError"));
    });
    onSnapshot(snapshot);
  });
}
