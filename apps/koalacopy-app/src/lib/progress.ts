import type { DestinationTelemetry, JobPhase, TelemetrySnapshot } from "../types";

export function getPhaseLabel(
  phase: JobPhase | undefined,
  zh: boolean,
): string {
  const labels: Record<JobPhase, [string, string]> = {
    prechecking: ["正在检查文件", "Checking files"],
    copying: ["正在拷贝素材", "Copying media"],
    verifying: ["正在读回校验", "Verifying backups"],
    final_source_recheck: ["正在最终复核源素材", "Final source recheck"],
    generating_mhl_and_reports: ["正在完成归档", "Finalizing backup"],
    completed: ["任务已完成", "Backup completed"],
    partial_success: ["部分目标已完成", "Partially completed"],
    interrupted: ["中断待核对", "Interrupted · Review required"],
    cancelled: ["任务已取消", "Backup cancelled"],
    failed: ["任务未完成", "Backup failed"],
  };
  return phase && labels[phase] ? labels[phase][zh ? 0 : 1] : zh ? "等待开始" : "Ready to start";
}

const rate = (value: number | undefined) => typeof value === "number" && Number.isFinite(value) && value >= 0
  ? `${value.toFixed(0)} MB/s` : "—";

export function sourceRateLabel(snapshot: TelemetrySnapshot | null | undefined, zh: boolean): string {
  if (snapshot?.phase === "final_source_recheck")
    return `${zh ? "源复核" : "Source recheck"} ${rate(snapshot.final_source_recheck_mbps)}`;
  // Legacy throughput_mbps mixed source and target work; never relabel it as
  // a measured source read rate when the explicit new field is absent.
  return `${zh ? "源读取" : "Source read"} ${rate(snapshot?.source_read_mbps)}`;
}

export function destinationRateLabel(destination: DestinationTelemetry | undefined, phase: JobPhase | undefined, zh: boolean): string {
  if (destination?.error || ["failed", "cancelled", "interrupted"].includes(destination?.outcome || ""))
    return zh ? "目标读写已停止" : "Destination I/O stopped";
  if (phase === "final_source_recheck" || phase === "generating_mhl_and_reports")
    return zh ? "目标读写阶段已结束" : "Destination I/O phase ended";
  return `${zh ? "写入" : "Write"} ${rate(destination?.write_mbps)} · ${zh ? "读回" : "Read-back"} ${rate(destination?.readback_mbps)}`;
}

export function phaseEta(snapshot: TelemetrySnapshot | null | undefined, zh: boolean): { label: string; seconds: number } | null {
  // Copy/read-back work alternates per file and source prefetch can run ahead
  // of consumption. Even a legacy positive ETA cannot estimate that wall time.
  if (snapshot?.phase !== "final_source_recheck") return null;
  const seconds = snapshot?.eta_seconds;
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds <= 0) return null;
  if (snapshot?.destinations?.some(d => !!d.error || ["failed", "cancelled", "interrupted"].includes(d.outcome || ""))) return null;
  const positiveRate = (value: number | undefined) => typeof value === "number" && Number.isFinite(value) && value > 0;
  const progress = finalSourceProgress(snapshot);
  if (!positiveRate(snapshot.final_source_recheck_mbps) || !progress || progress.bytes >= progress.total) return null;
  return { label: zh ? "源复核估计剩余" : "Estimated source recheck left", seconds: Math.max(1, Math.ceil(seconds)) };
}

export function finalSourceProgress(snapshot: TelemetrySnapshot | null | undefined): { bytes: number; total: number; percent: number } | null {
  const bytes = snapshot?.final_source_recheck_bytes, total = snapshot?.total_bytes;
  if (snapshot?.phase !== "final_source_recheck" || typeof bytes !== "number" || !Number.isFinite(bytes) || bytes < 0
    || typeof total !== "number" || !Number.isFinite(total) || total <= 0) return null;
  return { bytes: Math.min(bytes, total), total, percent: Math.min(100, bytes * 100 / total) };
}
