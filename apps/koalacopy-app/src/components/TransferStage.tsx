import {
  Check,
  ChevronDown,
  ChevronRight,
  Clock3,
  ExternalLink,
  FileText,
  LoaderCircle,
  Pause,
  Play,
  RotateCcw,
  Trash2,
  X,
} from "lucide-react";
import { useState } from "react";
import type { TransferQueueItem } from "../lib/useTransferQueue";
import type { OffloadJobReport, QueueRelocation } from "../types";
import { formatBytes, formatDuration, isTauriRuntime } from "../lib/api";
import { destinationRateLabel, finalSourceProgress, getPhaseLabel, phaseEta, sourceRateLabel } from "../lib/progress";
import { assessSafetyEvidence, hasCurrentSafetyDecision, safeFormatDescription, sourceScopeLabel, verificationPresentation } from "../lib/verification";
import { TransferRecovery, TransferResultDetails } from "./TransferRecovery";
import "./transfers.css";
interface Props {
  zh: boolean;
  items: TransferQueueItem[];
  paused: boolean;
  onCancel: (id: string) => void;
  onRetry: (id: string, indices?: number[]) => void;
  onAbandon?: (id: string) => Promise<void>;
  onRelocate?: (id: string, changes: QueueRelocation) => Promise<void>;
  onReload?: () => void;
  loading?: boolean;
  storageError?: string | null;
  onPause: () => void;
  onResume: () => void;
  onClearFinished: () => void;
  onOpenPath: (path: string) => void;
  getReportHtmlPath: (report: OffloadJobReport) => string | null;
}
const pct = (value: number, total: number) =>
  total ? Math.max(0, Math.min(100, (value / total) * 100)) : 0;
export function TransferStage({
  zh,
  items,
  paused,
  onCancel,
  onRetry,
  onPause,
  onResume,
  onClearFinished,
  onOpenPath,
  getReportHtmlPath,
  onAbandon,
  onRelocate,
  onReload,
  loading,
  storageError,
}: Props) {
  const [expanded, setExpanded] = useState<string | null>(null);
  const pending = items.filter((i) => i.status === "queued").length;
  const running = items.some((i) => i.status === "running");
  const finished = items.filter(
    (i) => !["queued", "running"].includes(i.status),
  ).length;
  return (
    <section
      className="transfers-view"
      aria-label={zh ? "本次会话传输队列" : "Current session transfer queue"}
    >
      <div className="queue-toolbar">
        <span>
          {paused
            ? zh
              ? "队列已暂停"
              : "Queue paused"
            : running
              ? zh
                ? "正在传输"
                : "Transferring"
              : zh
                ? "本次会话传输"
                : "Session transfers"}
          {pending > 0 &&
            ` · ${pending} ${zh ? "个源素材等待中" : "sources waiting"}`}
        </span>
        <div>
          <button
            type="button"
            className="btn btn-ghost btn-small"
            onClick={paused ? onResume : onPause}
            disabled={loading || !!storageError || (!paused && !running && !pending)}
            title={
              zh
                ? "暂停排队不会中断正在执行的任务"
                : "Pausing the queue does not interrupt the active job"
            }
          >
            {paused ? <Play size={12} /> : <Pause size={12} />}{" "}
            {paused
              ? zh
                ? "继续队列"
                : "Resume queue"
              : zh
                ? "暂停排队"
                : "Pause queue"}
          </button>
          <button
            type="button"
            className="icon-button"
            disabled={!finished}
            aria-label={zh ? "本次会话收起已结束任务" : "Hide finished jobs for this session"}
            title={zh ? "收起已结束任务；会话记录在关闭应用后清除" : "Hide finished jobs; session records are cleared when the app closes"}
            onClick={onClearFinished}
          >
            <Trash2 size={14} />
          </button>
        </div>
      </div>
      {(loading || storageError) && <div className="queue-pause-note" role={storageError ? "alert" : "status"}>
        <span>{loading ? zh ? "正在读取本次会话任务，暂不开始传输…" : "Loading current-session jobs. Transfers are not starting…" : storageError}</span>
        {storageError && onReload && <button className="btn btn-small" onClick={onReload}>{zh ? "重新载入" : "Reload"}</button>}
      </div>}
      {!isTauriRuntime() && <p className="transfer-demo-note">
        {zh ? "浏览器演示 · 不读写真实素材，不提供校验或格式化凭证。" : "Browser demo · No real media transfer, verification or format evidence."}
      </p>}
      {paused && (
        <div className="queue-pause-note">
          <Pause size={13} />
          {zh
            ? "已暂停启动后续任务。当前传输将正常结束。"
            : "New jobs are paused. The active transfer will finish normally."}
        </div>
      )}
      <div
        className="transfer-list"
        tabIndex={0}
        role="region"
        aria-label={zh ? "传输任务" : "Transfer jobs"}
      >
        {items.length === 0 ? (
          <div className="transfer-empty">
            <Clock3 size={32} strokeWidth={1} />
            <strong>{zh ? "本次会话暂无任务" : "No jobs in this session"}</strong>
            <span>
              {zh
                ? "在磁盘页选择源素材与目标后，点击开始传输。"
                : "Choose sources and destinations in Disks, then click Start transfer."}
            </span>
          </div>
        ) : (
          items.map((item) => {
            const stopped =
              ["failed", "cancelled", "partial_success", "interrupted"].includes(item.status);
            const complete = item.status === "completed";
            const terminal = !["queued", "running"].includes(item.status);
            const safetyContext = { live: item.liveSafetyValid === true && !item.restored && complete, jobId: item.config.job_id };
            const safe = hasCurrentSafetyDecision(item.report, safetyContext);
            const safety = assessSafetyEvidence(item.report, zh);
            const policy = item.report?.safety_decision;
            const policyReasons = [...new Set([...(item.report?.safe_format_reasons || []), ...(policy?.reasons || []), ...safety.reasons])];
            const mode = item.config.verify_mode;
            const phase = item.snapshot?.phase;
            const sourceRecheck = finalSourceProgress(item.snapshot);
            const eta = phaseEta(item.snapshot, zh);
            const upstream = item.dependsOnId ? items.find((entry) => entry.id === item.dependsOnId) : undefined;
            const waitingForUpstream = item.status === "queued" && upstream?.status !== "completed" && !!item.dependsOnId;
            const upstreamStopped = !!upstream && ["failed", "cancelled", "partial_success", "interrupted", "abandoned"].includes(upstream.status);
            const reportPath = item.report && getReportHtmlPath(item.report);
            return (
              <div className={`transfer-job job-${item.status}`} key={item.id}>
                {item.status === "partial_success" && <p className="transfer-outcome-label">{zh ? "部分成功 · 后续队列已暂停" : "Partially completed · Queue paused"}</p>}
                {item.status === "interrupted" && <p className="transfer-outcome-label">{zh ? "本次任务已中断 · 待手动重试" : "Job interrupted · Awaiting manual retry"}</p>}
                {item.status === "abandoned" && <p className="transfer-outcome-label">{zh ? "已放弃补拷 · 已复制文件保留" : "Repair abandoned · Copied files retained"}</p>}
                {item.status === "running" && <div className="transfer-job-bottom">
                  <span>{sourceRateLabel(item.snapshot, zh)}
                    {sourceRecheck && ` · ${sourceRecheck.percent.toFixed(0)}% (${formatBytes(sourceRecheck.bytes)} / ${formatBytes(sourceRecheck.total)})`}</span>
                  {eta && <span>{eta.label} {formatDuration(eta.seconds)}</span>}
                </div>}
                {item.status === "running" && sourceRecheck && <div className="transfer-progress verifying"
                  role="progressbar" aria-label={zh ? "最终源复核进度" : "Final source recheck progress"}
                  aria-valuenow={Math.round(sourceRecheck.percent)} aria-valuemin={0} aria-valuemax={100}>
                  <span style={{ width: `${sourceRecheck.percent}%` }} />
                </div>}
                {item.config.destinations.map((destination, index) => {
                  const telemetry = item.snapshot?.destinations[index];
                  const result = item.report?.destinations[index];
                  const verification = verificationPresentation(
                    result?.verification_status, result?.cache_bypassed, zh, !!item.report?.is_demo,
                  );
                  const destinationComplete = result?.outcome === "completed" || (complete && !result?.outcome);
                  const destinationFailed = result?.outcome === "failed" || result?.outcome === "cancelled" || result?.outcome === "interrupted";
                  const liveFailed = !terminal && telemetry?.outcome === "failed";
                  const total =
                    item.snapshot?.total_bytes || item.source.total_bytes;
                  const copied = terminal && destinationComplete
                    ? 100
                    : pct(telemetry?.bytes_written || 0, total);
                  const verified = pct(telemetry?.bytes_verified || 0, total);
                  const value = terminal && destinationComplete
                    ? 100
                    : mode === "full_readback"
                      ? Math.min(99, copied * 0.5 + verified * 0.48)
                      : Math.min(99, copied * 0.98);
                  const progressClass = liveFailed || (terminal && destinationFailed)
                    ? "stopped"
                    : terminal && destinationComplete
                      ? safe
                        ? "complete"
                        : verification.tone
                      : phase === "verifying" || phase === "final_source_recheck" ||
                          phase === "generating_mhl_and_reports"
                        ? "verifying"
                        : "copying";
                  return (
                    <article
                      className="transfer-row"
                      key={destination.base_path}
                    >
                      <div className="transfer-route">
                        <span title={item.config.source_path}>
                          {item.sourceLabel}
                        </span>
                        <ChevronRight size={14} />
                        <strong title={destination.base_path}>
                          {destination.label}
                        </strong>
                        <span className="transfer-row-actions">
                          {index === 0 && (
                            <>
                              {item.status === "running" ||
                              item.status === "queued" ? (
                                <button
                                  type="button"
                                  className="icon-button"
                                  disabled={item.cancelling}
                                  aria-label={`${zh ? "取消" : "Cancel"} ${item.sourceLabel}`}
                                  title={
                                    zh
                                      ? "取消该源素材的全部传输"
                                      : "Cancel all destinations for this source"
                                  }
                                  onClick={() => onCancel(item.id)}
                                >
                                  {item.cancelling ? (
                                    <LoaderCircle size={13} className="spin" />
                                  ) : (
                                    <X size={13} />
                                  )}
                                </button>
                              ) : stopped ? (
                                <button
                                  type="button"
                                  className="icon-button"
                                  title={
                                    zh
                                      ? "重新加入队列并重新校验"
                                      : "Queue again and reverify"
                                  }
                                  aria-label={`${zh ? "重试" : "Retry"} ${item.sourceLabel}`}
                                  onClick={() => onRetry(item.id)}
                                >
                                  <RotateCcw size={13} />
                                </button>
                              ) : (
                                <Check
                                  size={14}
                                  aria-label={verification.label}
                                  className={
                                    safe ? "transfer-safe" : `transfer-result-${verification.tone}`
                                  }
                                />
                              )}
                            </>
                          )}
                          {isTauriRuntime() && terminal && result && (
                            <button
                              type="button"
                              className="icon-button"
                              aria-label={`${zh ? "打开" : "Open"} ${destination.label}`}
                              onClick={() => {
                                const path =
                                  item.report?.destinations[index]
                                    ?.resolved_path;
                                if (path) onOpenPath(path);
                              }}
                            >
                              <ExternalLink size={13} />
                            </button>
                          )}
                        </span>
                      </div>
                      <div
                        className="transfer-path mono"
                        title={
                          telemetry?.resolved_path ||
                          `${destination.base_path}/${item.outputSubfolder}`
                        }
                      >
                        {item.outputSubfolder}
                      </div>
                      <div
                        className={`transfer-progress ${progressClass}`}
                        role="progressbar"
                        aria-label={`${item.sourceLabel} → ${destination.label}`}
                        aria-valuenow={Math.round(value)}
                        aria-valuemin={0}
                        aria-valuemax={100}
                      >
                        <span style={{ width: `${value}%` }} />
                      </div>
                      <div className="transfer-stats">
                        <span>
                          {item.status === "queued"
                            ? waitingForUpstream
                              ? upstreamStopped
                                ? zh ? "上游未完成 · 等待重试" : "Upstream incomplete · Awaiting retry"
                                : zh ? "等待上游备份完成" : "Waiting for upstream backup"
                              : zh ? "等待中" : "Queued"
                            : terminal
                                ? destinationComplete
                                  ? `${item.restored ? zh ? "上次：" : "Previously: " : ""}${verification.label}${result?.delivery_status === "failed" ? zh ? " · 交付文件失败" : " · Delivery failed" : ""}`
                                  : destinationFailed
                                    ? zh ? "目标未完成" : "Destination incomplete"
                                    : item.status === "interrupted" ? zh ? "中断 · 待重新核对" : "Interrupted · Recheck required"
                                      : item.status === "abandoned" ? zh ? "已放弃补拷" : "Repair abandoned"
                                        : zh ? "结果待核对" : "Result requires review"
                                : liveFailed ? zh ? "目标失败 · 其余目标继续" : "Destination failed · Other targets continue"
                                  : item.claiming ? zh ? "正在核对执行条件" : "Checking execution conditions" : getPhaseLabel(phase, zh)}
                        </span>
                        <span>
                          {item.status === "running" && !liveFailed
                            ? destinationRateLabel(telemetry, phase, zh)
                            : formatBytes(total)}
                        </span>
                      </div>
                      {terminal && result?.error && <p className="transfer-error">{result.error}</p>}
                      {!terminal && telemetry?.error && <p className="transfer-error" role="alert">{telemetry.error}</p>}
                    </article>
                  );
                })}
                <div className="transfer-job-bottom">
                  <button
                    type="button"
                    className="transfer-detail-toggle"
                    aria-expanded={expanded === item.id}
                    onClick={() =>
                      setExpanded(expanded === item.id ? null : item.id)
                    }
                  >
                    {expanded === item.id ? (
                      <ChevronDown size={12} />
                    ) : (
                      <ChevronRight size={12} />
                    )}
                    <span>
                      {item.status === "running"
                        ? item.snapshot?.current_file ||
                          (zh ? "正在准备…" : "Preparing…")
                        : `${item.source.file_count} ${zh ? "个文件" : "files"} · ${mode === "full_readback" ? (zh ? "完整读回校验" : "Full read-back") : mode === "in_flight_stream" ? (zh ? "流式校验" : "In-flight checksum") : zh ? "仅拷贝" : "Copy only"}`}
                    </span>
                  </button>
                  {reportPath && isTauriRuntime() && (
                    <button
                      type="button"
                      className="icon-button"
                      aria-label={`${zh ? "查看报告" : "View report"} ${item.sourceLabel}`}
                      onClick={() => onOpenPath(reportPath)}
                    >
                      <FileText size={13} />
                    </button>
                  )}
                </div>
                {terminal && item.report && (
                  <div className={safe ? "transfer-policy-note transfer-safe" : "transfer-policy-note"}>
                    <p>{safeFormatDescription(item.report, zh, safetyContext)}</p>
                    <p>{sourceScopeLabel(item.report.source_scope_evidence, zh)}
                      {policy?.policy_version === 1 && ` · ${item.restored || policy.historical || policy.job_id !== item.config.job_id ? zh ? "已存证据：" : "Saved evidence: " : ""}${zh ? "独立合格副本" : "Independent qualified copies"} ${safety.independentCopies} / ${Math.max(2, policy.required_copies || 2)}`}</p>
                  </div>
                )}
                <TransferRecovery item={item} zh={zh} onRetry={onRetry} onAbandon={onAbandon} onRelocate={onRelocate} />
                {expanded === item.id && (
                  <div className="transfer-details">
                    <div>
                      <span>{zh ? "源素材" : "Source"}</span>
                      <code>{item.config.source_path}</code>
                    </div>
                    <div>
                      <span>{zh ? "算法" : "Checksums"}</span>
                      <code>
                        {item.config.algorithms.join(" + ").toUpperCase()}
                      </code>
                    </div>
                    {item.snapshot && (
                      <div>
                        <span>{zh ? "已用时间" : "Elapsed"}</span>
                        <span>
                          {formatDuration(item.snapshot.elapsed_secs)}
                        </span>
                      </div>
                    )}
                    {terminal && !!policyReasons.length && (
                      <ul className="transfer-policy-reasons">
                        {policyReasons.map((reason, index) => <li key={index}>{reason}</li>)}
                      </ul>
                    )}
                    <TransferResultDetails item={item} zh={zh} />
                  </div>
                )}
                {item.error && (
                  <p className="transfer-error" role="alert">
                    {item.error}
                  </p>
                )}
              </div>
            );
          })
        )}
      </div>
    </section>
  );
}
