import { useEffect, useState } from "react";
import type { OffloadJobReport, PersistentQueueAttempt, QueueRelocation } from "../types";
import type { TransferQueueItem } from "../lib/transferQueue";
import { exportPersistentJobReport, getPersistentJobReport, isTauriRuntime, pickFolderDialog, listPersistentAttempts } from "../lib/api";
import { sourceScopeLabel } from "../lib/verification";

const recoverable = new Set(["partial_success", "failed", "cancelled", "interrupted"]);
export function repairTargets(item: TransferQueueItem): number[] {
  const missing = item.config.destinations.flatMap((_, index) => {
    const result = item.report?.destinations[index];
    return result?.outcome !== "completed" || result.delivery_status === "failed" ? [index] : [];
  });
  return missing.length ? missing : item.config.destinations.map((_, index) => index);
}

export function TransferRecovery({ item, zh, onRetry, onAbandon, onRelocate }: {
  item: TransferQueueItem;
  zh: boolean;
  onRetry: (id: string, indices?: number[]) => void | Promise<void>;
  onAbandon?: (id: string) => Promise<void>;
  onRelocate?: (id: string, changes: QueueRelocation) => Promise<void>;
}) {
  const [selected, setSelected] = useState(() => repairTargets(item));
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const pendingRepair = item.status === "queued" && !!item.restored && !!item.recoveryIssues?.length;
  const canRecover = recoverable.has(item.status) || pendingRepair;
  useEffect(() => { setSelected(repairTargets(item)); }, [item.report, item.status]);
  if (!canRecover) return null;
  async function relocate(index?: number) {
    setError(null);
    setBusy(true);
    try {
      const path = await pickFolderDialog(
        zh ? "重新定位原设备上的同一目录" : "Locate the same folder on the original device",
        index === undefined ? "source" : "destination",
      );
      if (!path) return;
      const changes = index === undefined ? { sourcePath: path }
        : { destinationPaths: item.config.destinations.map((_, i) => i === index ? path : null) };
      await onRelocate?.(item.id, changes);
    } catch (cause) { setError(String(cause)); } finally { setBusy(false); }
  }
  return <section className="transfer-recovery" aria-label={zh ? "本次会话重试与补拷" : "Retry and repair in this session"}>
    <strong>{item.status === "interrupted" ? zh ? "中断待核对" : "Interrupted · Review required"
      : item.status === "partial_success" ? zh ? "部分目标已完成" : "Some destinations completed"
      : zh ? "任务尚未全部完成" : "The job is not fully completed"}</strong>
    <p>{zh ? "可在本次会话内重试。继续前会核对原设备与文件内容，只补所选目标的缺失或失败副本。" : "You can retry within this session. Original devices and file contents are checked before repairing missing or failed copies on selected destinations."}</p>
    {(item.recoveryIssues || []).map((issue, index) => <p className="transfer-error" key={index}>{issue}</p>)}
    <div className="transfer-recovery-source">
      <code>{item.config.source_path}</code>
      {onRelocate && isTauriRuntime() && <button className="btn btn-ghost btn-small" disabled={busy} onClick={() => void relocate()}>
        {zh ? "重新定位源" : "Locate source"}
      </button>}
    </div>
    {item.config.destinations.map((destination, index) => <div className="transfer-recovery-target" key={index}>
      <label><input type="checkbox" checked={selected.includes(index)} disabled={busy || pendingRepair}
        onChange={(event) => setSelected((prior) => event.target.checked ? [...prior, index] : prior.filter((value) => value !== index))} />
        <span>{destination.label}<code>{destination.base_path}</code></span></label>
      {onRelocate && isTauriRuntime() && <button className="btn btn-ghost btn-small" disabled={busy} onClick={() => void relocate(index)}>
        {zh ? "重新定位" : "Locate"}
      </button>}
    </div>)}
    <p>{zh ? "重新定位仅接受同一设备上的原目录；身份无法确认时不会改为覆盖。" : "Relocation accepts the original directory on the same device. Unconfirmed identity does not enable overwriting."}</p>
    <div className="transfer-recovery-actions">
      {!pendingRepair && <button className="btn btn-primary btn-small" disabled={busy || !selected.length} onClick={() => {
        setBusy(true); setError(null);
        void Promise.resolve(onRetry(item.id, selected)).catch((cause) => setError(String(cause))).finally(() => setBusy(false));
      }}>
        {zh ? "加入队列复核 / 补拷" : "Queue verification / repair"}
      </button>}
      {onAbandon && <button className="btn btn-ghost btn-small" disabled={busy} onClick={() => {
        setBusy(true); setError(null);
        void onAbandon(item.id).catch((cause) => setError(String(cause))).finally(() => setBusy(false));
      }}>{zh ? "放弃补拷（保留已复制文件）" : "Abandon repair · Keep copied files"}</button>}
    </div>
    <p>{zh ? "队列暂停时，加入后点击“继续队列”开始；当前暂停状态保持不变。" : "If the queue is paused, select Resume queue after adding the repair. Its paused state is preserved."}</p>
    {error && <p className="transfer-error" role="alert">{error}</p>}
  </section>;
}

export function reportProblems(report: OffloadJobReport): { path: string; target: string; stage: string; reason: string }[] {
  return report.files.flatMap((file) => {
    const errors = (file.destinations || []).filter((evidence) => !!evidence.error).map((evidence) => ({
      path: file.rel_path, target: evidence.destination_path, stage: evidence.error_stage || evidence.verification_method,
      reason: evidence.error!,
    }));
    if (file.error && !errors.length) errors.push({ path: file.rel_path, target: "", stage: "", reason: file.error });
    return errors;
  });
}

export function TransferResultDetails({ item, zh }: { item: TransferQueueItem; zh: boolean }) {
  const [report, setReport] = useState(item.report);
  const [busy, setBusy] = useState(false);
  const [message, setMessage] = useState<string | null>(null);
  const [attempts, setAttempts] = useState<PersistentQueueAttempt[]>([]);
  useEffect(() => { setReport(item.report); setMessage(null); setAttempts([]); }, [item.report, item.config.job_id]);
  const jobId = report?.job_id || item.config.job_id;
  const errors = report ? reportProblems(report) : [];
  const native = isTauriRuntime();
  async function readReport() {
    setBusy(true); setMessage(null);
    try {
      const history = await listPersistentAttempts(item.id);
      setAttempts(history);
      const loaded = history.find((attempt) => attempt.attempt_id === jobId)?.report || await getPersistentJobReport(jobId);
      if (loaded) setReport(loaded);
      else setMessage(zh ? "此尝试尚无结果报告；状态和错误保留在本次会话队列中。" : "This attempt has no report yet. Its state and error remain in the current session queue.");
    } catch (error) { setMessage(String(error)); } finally { setBusy(false); }
  }
  async function exportReport(format: "json" | "html" | "csv") {
    setBusy(true); setMessage(null);
    try {
      const saved = await exportPersistentJobReport(jobId, format);
      if (saved) setMessage((zh ? "已导出：" : "Exported: ") + saved);
    } catch (error) { setMessage(String(error)); } finally { setBusy(false); }
  }
  return <div className="transfer-result-details">
    <p>{zh ? "尝试编号：" : "Attempt: "}<code>{jobId}</code>
      {item.attemptCount ? ` · ${item.attemptCount} ${zh ? "次尝试" : "attempts"}` : ""}</p>
    {item.restored && <p>{zh ? "显示本次会话中上次执行的结果；重试时会重新核验。" : "Showing the previous attempt from this session. Retrying rechecks the copies."}</p>}
    {native && <div className="transfer-result-actions">
      <button className="btn btn-ghost btn-small" disabled={busy || item.status === "running"} onClick={() => void readReport()}>{zh ? "读取会话结果" : "Load session result"}</button>
      {(["json", "html", "csv"] as const).map((format) => <button key={format} className="btn btn-ghost btn-small" disabled={busy || !report} onClick={() => void exportReport(format)}>{zh ? "导出 " : "Export "}{format.toUpperCase()}</button>)}
    </div>}
    {attempts.length > 0 && <label className="transfer-attempt-picker">{zh ? "本次会话尝试：" : "Session attempts: "}
      <select value={jobId} disabled={busy} onChange={(event) => {
        const selected = attempts.find((attempt) => attempt.attempt_id === event.target.value);
        if (selected?.report) setReport(selected.report);
        else setMessage(selected?.error || (zh ? "此尝试没有完整报告；状态保留在本次会话中。" : "This attempt has no full report; its state is retained in this session."));
      }}>
        {attempts.map((attempt) => <option key={attempt.attempt_id} value={attempt.attempt_id}>#{attempt.sequence} · {attempt.started_at} · {attempt.state}</option>)}
      </select>
    </label>}
    {report && <>
      <p>{zh ? "结果时间：" : "Result time: "}{report.finished_at}</p>
      <p>{zh ? "记录范围：" : "Recorded scope: "}{sourceScopeLabel(report.source_scope_evidence, zh)}</p>
      {report.source_scope_evidence && <details className="transfer-scope-details">
        <summary>{zh ? "范围清单与排除项" : "Scope inventory and exclusions"}</summary>
        <code>{report.source_scope_evidence.root_path}</code>
        <p>{report.source_scope_evidence.inventory_files} {zh ? "个文件" : "files"} · {report.source_scope_evidence.complete_inventory ? zh ? "清单完整" : "Complete inventory" : zh ? "清单未确认完整" : "Inventory completeness unconfirmed"}</p>
        {report.source_scope_evidence.exclusion_rules.map((rule, index) => <p key={`rule-${index}`}>{zh ? "排除规则：" : "Exclusion rule: "}{rule}</p>)}
        {report.source_scope_evidence.excluded_paths.slice(0, 100).map((path, index) => <code key={`excluded-${index}`}>{path}</code>)}
        {report.source_scope_evidence.excluded_paths.length > 100 && <p>{zh ? "更多排除路径请查看导出报告。" : "See the exported report for additional excluded paths."}</p>}
        {report.source_scope_evidence.scan_errors.map((error, index) => <p className="transfer-error" key={`scan-${index}`}>{error}</p>)}
      </details>}
      {(report.errors || []).map((error, index) => <p className="transfer-error" key={`job-${index}`}>{error}</p>)}
      {(report.delivery_errors || []).map((error, index) => <p className="transfer-warning" key={`delivery-${index}`}>{zh ? "交付文件：" : "Delivery: "}{error}</p>)}
      {report.destinations.map((destination, index) => <div className="transfer-result-target" key={index}>
        <strong>{destination.label}</strong><code>{destination.resolved_path}</code>
        {report.safety_decision?.destinations[index] && <>
          <p>{zh ? "设备识别：" : "Device classification: "}{report.safety_decision.destinations[index].device.classification}
            {` · ${zh ? "物理设备" : "Physical devices"}: ${report.safety_decision.destinations[index].device.physical_device_ids.join(", ") || (zh ? "未知" : "Unknown")}`}</p>
          <p>{zh ? "MHL 状态：" : "MHL status: "}{report.safety_decision.destinations[index].mhl_status}</p>
          {report.safety_decision.destinations[index].reasons.map((reason, j) => <p className="transfer-warning" key={`safety-${j}`}>{reason}</p>)}
        </>}
        {destination.error && <p className="transfer-error">{destination.error}</p>}
        {(destination.delivery_errors || []).map((error, j) => <p className="transfer-warning" key={j}>{zh ? "交付文件未完成：" : "Delivery incomplete: "}{error}</p>)}
      </div>)}
      {errors.length > 0 && <div className="transfer-file-errors">
        <strong>{zh ? "问题文件" : "File issues"} ({errors.length})</strong>
        {errors.slice(0, 100).map((error, index) => <div key={index}>
          <code>{error.path}</code><code>{error.target}</code><p>{error.stage ? `${error.stage}: ` : ""}{error.reason}</p>
        </div>)}
        {errors.length > 100 && <p>{zh ? "界面显示前 100 项，导出结果可查看全部问题。" : "Showing the first 100 issues. Export the result for all issues."}</p>}
      </div>}
    </>}
    {message && <p role="status">{message}</p>}
  </div>;
}
