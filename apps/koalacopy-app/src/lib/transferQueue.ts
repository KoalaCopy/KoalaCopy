import type {
  OffloadJobConfig,
  OffloadJobReport,
  SourceInspection,
  TelemetrySnapshot,
  ClaimedQueueJob,
  DurableQueueRecord,
  PersistentQueueSnapshot,
  QueueRelocation,
} from "../types";
import { hasCurrentSafetyDecision } from "./verification";

export type TransferQueueStatus =
  | "queued"
  | "running"
  | "completed"
  | "partial_success"
  | "interrupted"
  | "abandoned"
  | "failed"
  | "cancelled";

export interface QueueInput {
  /** Stable queue entry ID of the upstream copy, independent of retry job IDs. */
  dependsOnId?: string;
  cascadeSourceIndex?: number;
  config: Omit<OffloadJobConfig, "job_id"> & { job_id?: string };
  source: SourceInspection;
  sourceLabel: string;
  outputSubfolder: string;
  webhookUrl: string | null;
}

export interface TransferQueueItem {
  dependsOnId?: string;
  cascadeSourceIndex?: number;
  /** Stable queue entry ID. A retry receives a new config.job_id. */
  id: string;
  config: OffloadJobConfig;
  source: SourceInspection;
  sourceLabel: string;
  outputSubfolder: string;
  webhookUrl: string | null;
  status: TransferQueueStatus;
  snapshot: TelemetrySnapshot | null;
  report: OffloadJobReport | null;
  error: string | null;
  cancelling: boolean;
  claiming?: boolean;
  restored?: boolean;
  attemptCount?: number;
  recoveryIssues?: string[];
  /** UI lifetime only. Never persisted or restored as permission to erase. */
  liveSafetyValid?: boolean;
}

export interface TransferQueueOptions {
  onComplete?: (report: OffloadJobReport) => void | Promise<void>;
  onError?: (message: string) => void;
  zh?: boolean;
}

export interface TransferQueueState {
  items: TransferQueueItem[];
  activeItem: TransferQueueItem | null;
  running: boolean;
  /** Stops dispatch of the next item; the current native job keeps running. */
  paused: boolean;
  loading: boolean;
  storageError: string | null;
}

export interface TransferQueueActions {
  enqueue: (inputs: QueueInput[]) => Promise<boolean>;
  cancel: (id: string) => Promise<void>;
  retry: (id: string, destinationIndices?: number[]) => void | Promise<void>;
  abandon: (id: string) => Promise<void>;
  relocate: (id: string, changes: QueueRelocation) => Promise<void>;
  reload: () => Promise<void>;
  clearFinished: () => void;
  pauseQueue: () => void;
  resumeQueue: () => void;
  invalidateSafety: (reason: string) => void;
}

interface QueueDependencies {
  execute: (
    config: OffloadJobConfig,
    webhookUrl: string | null,
    onSnapshot: (snapshot: TelemetrySnapshot) => void,
  ) => Promise<OffloadJobReport>;
  cancel: (jobId: string) => Promise<boolean>;
  createId: () => string;
  load?: () => Promise<PersistentQueueSnapshot>;
  persist?: (items: TransferQueueItem[]) => Promise<DurableQueueRecord[]>;
  claim?: (id: string, targetIndices?: number[]) => Promise<ClaimedQueueJob>;
  requeue?: (id: string, targetIndices?: number[]) => Promise<DurableQueueRecord>;
  abandon?: (id: string) => Promise<DurableQueueRecord>;
  relocate?: (id: string, changes: QueueRelocation) => Promise<DurableQueueRecord>;
}

export interface TransferQueueController extends TransferQueueActions {
  getSnapshot: () => TransferQueueState;
  subscribe: (listener: () => void) => () => void;
  /** Reversible mount lifetime, including React StrictMode's effect replay. */
  attach: () => () => void;
}

function immutable<T>(value: T): T {
  if (value && typeof value === "object" && !Object.isFrozen(value)) {
    Object.values(value).forEach(immutable);
    Object.freeze(value);
  }
  return value;
}

function normalizedPath(path: string): string {
  const slashPath = path.replace(/\\/g, "/");
  const windows = /^[a-z]:/i.test(slashPath) || slashPath.startsWith("//");
  const prefix = slashPath.startsWith("//")
    ? "//"
    : slashPath.startsWith("/")
      ? "/"
      : "";
  const parts: string[] = [];
  for (const part of slashPath.split("/")) {
    if (!part || part === ".") continue;
    if (part === ".." && parts.length && parts[parts.length - 1] !== "..")
      parts.pop();
    else parts.push(part);
  }
  const result = prefix + parts.join("/");
  return windows ? result.toLowerCase() : result;
}

function resolvedOutputPaths(
  input: Pick<QueueInput, "config" | "outputSubfolder">,
): string[] {
  return input.config.destinations.map((destination) =>
    normalizedPath(
      destination.base_path.replace(/[\\/]+$/, "") +
        "/" +
        input.outputSubfolder.replace(/^[\\/]+/, ""),
    ),
  );
}

function outputPathsOverlap(left: string, right: string): boolean {
  const childPrefix = (path: string) =>
    path.endsWith("/") ? path : path + "/";
  return (
    left === right ||
    left.startsWith(childPrefix(right)) ||
    right.startsWith(childPrefix(left))
  );
}

/** Reserve separate output trees, even when the jobs read different source cards. */
function conflictingOutputPath(
  paths: string[],
  reserved: string[],
): string | null {
  const checked = [...reserved];
  for (const path of paths) {
    if (checked.some((existing) => outputPathsOverlap(path, existing)))
      return path;
    checked.push(path);
  }
  return null;
}

/** Destination order and labels do not change the physical work being queued. */
export function queueInputKey(
  input: Pick<QueueInput, "config" | "outputSubfolder">,
): string {
  const destinations = resolvedOutputPaths(input).sort();
  return JSON.stringify([
    normalizedPath(input.config.source_path),
    destinations,
  ]);
}

export function isQueueCancellation(error: unknown): boolean {
  return (
    ((error instanceof Error ||
      (typeof DOMException !== "undefined" && error instanceof DOMException)) &&
      error.name === "AbortError") ||
    /^(?:Error:\s*)?job cancel(?:led|ed) by operator$/i.test(String(error))
  );
}

const unfinished = (item: TransferQueueItem) =>
  item.status === "queued" || item.status === "running";
const errorText = (error: unknown) =>
  error instanceof Error ? error.message : String(error);

export function itemFromDurableRecord(record: DurableQueueRecord, restored = true): TransferQueueItem {
  const payload = record.ui_payload && typeof record.ui_payload === "object"
    ? record.ui_payload as Partial<TransferQueueItem> : {};
  const config = structuredClone(record.config);
  const report = record.latest_report ? { ...structuredClone(record.latest_report), safe_to_format: false } : null;
  if (report?.safety_decision) report.safety_decision = { ...report.safety_decision, historical: true, eligible: false };
  const interrupted = record.state === "running" || record.state === "cancelling";
  const status: TransferQueueStatus = record.state === "running" || record.state === "cancelling" ? "interrupted" : record.state;
  return {
    id: record.id,
    dependsOnId: record.depends_on_id || undefined,
    cascadeSourceIndex: record.cascade_source_index ?? undefined,
    config: { ...config, queue_entry_id: record.id, job_id: record.active_attempt_id || record.last_attempt_id || report?.job_id || config.job_id },
    source: { path: config.source_path, file_count: record.source_snapshot?.files.length ?? report?.total_files ?? payload.source?.file_count ?? 0,
      total_bytes: record.source_snapshot?.files.reduce((sum, file) => sum + file.size_bytes, 0) ?? report?.total_bytes ?? payload.source?.total_bytes ?? 0,
      detected_camera: payload.source?.detected_camera ?? null, upstream_mhl_generation: payload.source?.upstream_mhl_generation ?? null },
    sourceLabel: payload.sourceLabel || config.source_path.split(/[\\/]/).filter(Boolean).pop() || config.source_path,
    outputSubfolder: config.resolved_output_subfolder ?? payload.outputSubfolder ?? "",
    webhookUrl: payload.webhookUrl || null,
    status, snapshot: null, report, liveSafetyValid: false,
    error: record.last_error || (interrupted ? "上次任务未确认结束，需重新核对后继续。" : null),
    cancelling: false, claiming: false, restored, attemptCount: record.attempt_count,
    recoveryIssues: record.recovery_issues || [],
  };
}

/** A single serial dispatcher, independent from React renders and effects. */
export function createTransferQueue(
  dependencies: QueueDependencies,
  getOptions: () => TransferQueueOptions = () => ({}),
): TransferQueueController {
  let state: TransferQueueState = immutable({
    items: [],
    activeItem: null,
    running: false,
    paused: false,
    loading: !!dependencies.load,
    storageError: null,
  });
  let attachments = 0;
  let pumpScheduled = false;
  let execution: {
    itemId: string;
    jobId: string;
    terminalSnapshot: boolean;
    pendingCancel?: boolean;
  } | null = null;
  const listeners = new Set<() => void>();
  const usedJobIds = new Set<string>();
  let hydration: Promise<void> | null = null;
  let enqueuePending = false;
  let startOnFirstEnqueue = false;
  const message = (zh: string, en: string) =>
    getOptions().zh === false ? en : zh;

  function reportError(text: string) {
    if (!attachments) return;
    // A consumer's notification handler must never change a native job outcome.
    try {
      getOptions().onError?.(text);
    } catch {
      /* Notification delivery is best effort. */
    }
  }

  function publish(items = state.items, paused = state.paused,
    flags: Partial<Pick<TransferQueueState, "loading" | "storageError">> = {}) {
    const activeItem = items.find((item) => item.status === "running") ?? null;
    state = immutable({
      items,
      paused,
      activeItem,
      running: activeItem !== null,
      loading: state.loading,
      storageError: state.storageError,
      ...flags,
    });
    if (attachments) listeners.forEach((listener) => listener());
  }

  function patchItem(
    id: string,
    patch: Partial<TransferQueueItem>,
    paused = state.paused,
  ) {
    publish(
      state.items.map((item) =>
        item.id === id ? { ...item, ...patch } : item,
      ),
      paused,
    );
  }

  function freshJobId() {
    let id: string;
    do {
      id = dependencies.createId();
    } while (usedJobIds.has(id));
    return id;
  }

  async function hydrate() {
    if (!dependencies.load || execution) return;
    publish(state.items, true, { loading: true, storageError: null });
    try {
      const loaded = await dependencies.load();
      const items = [...loaded.jobs].sort((a, b) => a.position - b.position).map((record) => itemFromDurableRecord(record));
      startOnFirstEnqueue = items.length === 0;
      for (const item of items) usedJobIds.add(item.config.job_id);
      publish(items, true, { loading: false, storageError: null });
    } catch (error) {
      const text = message("无法读取本次会话任务，传输已暂停：", "Could not load current-session jobs. Transfers paused: ") + errorText(error);
      publish(state.items, true, { loading: false, storageError: text });
      reportError(text);
    }
  }

  async function refreshEntry(id: string): Promise<TransferQueueItem | null> {
    if (!dependencies.load) return null;
    const loaded = await dependencies.load();
    const record = loaded.jobs.find((entry) => entry.id === id);
    if (!record) return null;
    return itemFromDurableRecord(record, false);
  }

  function schedulePump() {
    if (pumpScheduled || !attachments) return;
    pumpScheduled = true;
    queueMicrotask(() => {
      pumpScheduled = false;
      if (!attachments || state.paused || execution || state.loading || state.storageError || enqueuePending) return;
      const item = state.items.find((candidate) => {
        if (candidate.status !== "queued") return false;
        if (!candidate.dependsOnId) return true;
        const upstream = state.items.find((entry) => entry.id === candidate.dependsOnId);
        return upstream?.status === "completed"
          && upstream.report?.job_id === upstream.config.job_id;
      });
      if (!item) return;
      const token = {
        itemId: item.id,
        jobId: dependencies.claim ? "" : item.config.job_id,
        terminalSnapshot: false,
      };
      execution = token;
      const snapshot: TelemetrySnapshot = {
        job_id: token.jobId,
        phase: "prechecking",
        current_file: "",
        total_files: item.source.file_count,
        completed_files: 0,
        total_bytes: item.source.total_bytes,
        source_bytes_read: 0,
        elapsed_secs: 0,
        throughput_mbps: 0,
        eta_seconds: null,
        retries_triggered: 0,
        safe_to_format: false,
        destinations: item.config.destinations.map((destination) => ({
          label: destination.label,
          resolved_path:
            destination.base_path.replace(/[\\/]+$/, "") +
            "/" +
            item.outputSubfolder,
          bytes_written: 0,
          bytes_verified: 0,
          completed_files: 0,
        })),
      };
      patchItem(item.id, {
        status: "running",
        snapshot,
        cancelling: false,
        error: null,
        report: item.report,
        claiming: !!dependencies.claim,
      });
      // Any new media-writing attempt may invalidate older destination evidence.
      controller.invalidateSafety(message("新任务已开始，之前的安全资格需重新核验。", "A new transfer started. Reverify earlier safety eligibility."));
      void run(item, token);
    });
  }

  async function run(
    item: TransferQueueItem,
    token: NonNullable<typeof execution>,
  ) {
    try {
      let config = item.config;
      if (dependencies.claim) {
        const claimed = await dependencies.claim(item.id, item.config.repair_destination_indices);
        config = claimed.config;
        if (config.job_id !== claimed.attempt_id || config.queue_entry_id !== item.id)
          throw new Error(message("会话任务的执行标识不匹配。", "Session job attempt identifiers do not match."));
        token.jobId = claimed.attempt_id;
        usedJobIds.add(token.jobId);
        const canonical = itemFromDurableRecord(claimed.record, false);
        item = { ...canonical, config, status: "running", claiming: false, cancelling: !!token.pendingCancel, report: item.report };
        patchItem(item.id, { ...item, snapshot: null });
        if (token.pendingCancel) {
          const accepted = await dependencies.cancel(token.jobId);
          if (accepted) {
            const confirmed = await refreshEntry(item.id);
            if (!confirmed || !["cancelled", "abandoned"].includes(confirmed.status))
              throw new Error(message("停止结果尚未确认，请重新载入任务。", "Cancellation is not confirmed. Reload the job."));
            patchItem(item.id, confirmed);
            return;
          }
          patchItem(item.id, { cancelling: false });
          reportError(message("停止请求未被接受，任务按实际状态继续。", "The stop request was not accepted; the job continues."));
        }
      }
      if (item.dependsOnId && !dependencies.claim) {
        const parent = state.items.find((candidate) => candidate.id === item.dependsOnId);
        const report = parent?.report;
        const records = report?.files;
        const complete = parent?.status === "completed"
          && report?.job_id === parent.config.job_id
          && Array.isArray(records) && records.length > 0
          && records.length === report.total_files
          && records.every((record) => record && typeof record.rel_path === "string"
            && record.rel_path.length > 0 && Number.isSafeInteger(record.size_bytes)
            && record.size_bytes >= 0 && !record.error)
          && records.reduce((sum, record) => sum + record.size_bytes, 0) === report.total_bytes;
        if (!complete || !records)
          throw new Error(message(
            "上游传输缺少完整的成功文件清单，级联已停止。请重新完成上游传输。",
            "The upstream transfer has no complete successful file list. Cascade stopped; complete the upstream transfer again.",
          ));
        // Pin exactly the successful upstream payload. Never rescan all files
        // already present in that output folder or trust an earlier retry's list.
        const files = structuredClone(records);
        config = { ...item.config, cascade_source_records: files };
        const source = { ...item.source, file_count: files.length, total_bytes: report!.total_bytes };
        const currentSnapshot = state.items.find((candidate) => candidate.id === item.id)?.snapshot;
        patchItem(item.id, {
          config,
          source,
          snapshot: currentSnapshot
            ? { ...currentSnapshot, total_files: source.file_count, total_bytes: source.total_bytes }
            : null,
        });
      }
      const report = await dependencies.execute(
        config,
        item.webhookUrl,
        (incoming) => {
          if (
            execution !== token ||
            incoming.job_id !== token.jobId ||
            token.terminalSnapshot
          )
            return;
          const snapshot = structuredClone(incoming);
          if (["completed", "partial_success", "interrupted", "failed", "cancelled"].includes(snapshot.phase)) {
            token.terminalSnapshot = true;
            snapshot.throughput_mbps = 0;
            snapshot.eta_seconds = null;
          }
          // Telemetry is progress, not the final persisted verification decision.
          snapshot.safe_to_format = false;
          patchItem(item.id, { snapshot });
        },
      );
      if (execution !== token) return;
      if (report.job_id !== token.jobId)
        throw new Error(
          message(
            "任务报告与当前任务不匹配，队列已暂停。",
            "The report does not match the active job. Queue paused.",
          ),
        );
      const savedReport = immutable({
        ...structuredClone(report),
        safe_to_format: hasCurrentSafetyDecision(report, { live: !!dependencies.claim, jobId: token.jobId }),
      });
      const outcome = savedReport.outcome;
      const resultStatus: TransferQueueStatus = outcome && outcome !== "pending" ? outcome
        : dependencies.claim ? "interrupted" : "completed";
      const problem = ["partial_success", "failed", "interrupted"].includes(resultStatus);
      const lastSnapshot = state.items.find(
        (candidate) => candidate.id === item.id,
      )?.snapshot;
      patchItem(item.id, {
        status: resultStatus,
        report: savedReport,
        cancelling: false,
        error: savedReport.errors?.join("\n") || (outcome === "pending" ? message("任务结果尚未确认。", "The job result is not confirmed.") : null),
        claiming: false,
        restored: false,
        liveSafetyValid: savedReport.safe_to_format,
        snapshot: lastSnapshot
          ? {
              ...lastSnapshot,
              phase: resultStatus,
              safe_to_format: savedReport.safe_to_format,
              throughput_mbps: 0,
              eta_seconds: null,
            }
          : null,
      }, problem ? true : state.paused);
      if (attachments) {
        try {
          const callback = getOptions().onComplete?.(savedReport);
          if (callback)
            void Promise.resolve(callback).catch((error) =>
              reportError(errorText(error)),
            );
        } catch (error) {
          reportError(errorText(error));
        }
      }
    } catch (error) {
      if (execution !== token) return;
      const cancelled = isQueueCancellation(error);
      let persisted: TransferQueueItem | null = null;
      try { persisted = await refreshEntry(item.id); } catch { /* Keep the original execution error visible. */ }
      const lastSnapshot = state.items.find(
        (candidate) => candidate.id === item.id,
      )?.snapshot;
      patchItem(
        item.id,
        {
          status: persisted && !unfinished(persisted) ? persisted.status : cancelled ? "cancelled" : "failed",
          report: persisted?.report || item.report || null,
          error: cancelled ? null : errorText(error),
          cancelling: false,
          claiming: false,
          liveSafetyValid: false,
          snapshot: lastSnapshot
            ? {
                ...lastSnapshot,
                phase: cancelled ? "cancelled" : "failed",
                safe_to_format: false,
                throughput_mbps: 0,
                eta_seconds: null,
              }
            : null,
        },
        cancelled ? state.paused : true,
      );
      if (!cancelled) reportError(errorText(error));
    } finally {
      if (execution === token) execution = null;
      schedulePump();
    }
  }

  const controller: TransferQueueController = {
    getSnapshot: () => state,
    subscribe(listener) {
      listeners.add(listener);
      return () => {
        listeners.delete(listener);
      };
    },
    attach() {
      attachments += 1;
      if (dependencies.load && !hydration) hydration = hydrate();
      if (!dependencies.load || !state.loading) schedulePump();
      let attached = true;
      return () => {
        if (!attached) return;
        attached = false;
        attachments -= 1;
        // Do not cancel the native operation. Do not launch another while unmounted.
      };
    },
    async enqueue(inputs) {
      if (state.loading || state.storageError || enqueuePending) {
        reportError(message("会话任务记录尚未就绪，请等待或重新载入。", "Session job records are not ready. Wait or reload them."));
        return false;
      }
      if (!inputs.length) return false;
      const pending = state.items.filter(unfinished);
      const keys = new Set(pending.map(queueInputKey));
      const reservedOutputs = pending.flatMap(resolvedOutputPaths);
      const ids = new Set(usedJobIds);
      const additions: TransferQueueItem[] = [];
      try {
        for (const input of inputs) {
          const copied = structuredClone(input);
          if (
            !copied.config.source_path ||
            !copied.config.destinations.length ||
            copied.source.file_count <= 0
          ) {
            throw new Error(
              message(
                "请选择有效源素材和至少一个备份目标。",
                "Select valid source media and at least one destination.",
              ),
            );
          }
          const key = queueInputKey(copied);
          if (keys.has(key))
            throw new Error(
              message(
                "相同素材和备份路径已在队列中，未重复添加。",
                "The same source and output folders are already queued.",
              ),
            );
          const outputs = resolvedOutputPaths(copied);
          const conflict = conflictingOutputPath(outputs, reservedOutputs);
          if (conflict !== null)
            throw new Error(
              message(
                "备份输出目录存在重叠，请为各任务选择独立目录：",
                "Backup output folders overlap. Choose separate output folders: ",
              ) + conflict,
            );
          keys.add(key);
          reservedOutputs.push(...outputs);
          const jobId = copied.config.job_id || freshJobId();
          if (ids.has(jobId))
            throw new Error(
              message(
                "任务标识已使用，请为新任务生成独立标识。",
                "This job ID has already been used. Create a new job ID.",
              ),
            );
          ids.add(jobId);
          additions.push({
            ...copied,
            id: jobId,
            config: { ...copied.config, job_id: jobId, queue_entry_id: jobId, resolved_output_subfolder: copied.outputSubfolder },
            status: "queued",
            snapshot: null,
            report: null,
            error: null,
            cancelling: false,
          });
        }
        // Resolve against the complete atomic batch, allowing out-of-order input
        // while rejecting missing parents and cycles before reserving any IDs.
        const entries = new Map([...state.items, ...additions].map((item) => [item.id, item]));
        for (const item of additions) {
          const seen = new Set([item.id]);
          let parentId = item.dependsOnId;
          while (parentId) {
            const parent = entries.get(parentId);
            if (!parent || seen.has(parentId))
              throw new Error(message(
                "级联来源不存在或形成循环，未添加传输任务。",
                "The cascade source is missing or forms a cycle. No transfers were added.",
              ));
            seen.add(parentId);
            parentId = parent.dependsOnId;
          }
        }
      } catch (error) {
        reportError(errorText(error));
        return false;
      }
      enqueuePending = true;
      let accepted = additions;
      try {
        if (dependencies.persist) {
          const records = await dependencies.persist(additions);
          if (records.length !== additions.length || additions.some((item) => !records.some((record) => record.id === item.id)))
            throw new Error(message("会话任务回执不完整。", "The session queue receipt is incomplete."));
          accepted = records.sort((a, b) => a.position - b.position).map((record) => itemFromDurableRecord(record, false));
        }
      } catch (error) {
        const text = message("会话入队未确认，未启动传输，请重新载入会话任务：", "Session queue entry was not confirmed. No transfer started. Reload the session jobs: ") + errorText(error);
        publish(state.items, true, { storageError: text });
        reportError(text);
        return false;
      } finally { enqueuePending = false; }
      additions.forEach((item) => usedJobIds.add(item.config.job_id));
      publish([...state.items, ...accepted], startOnFirstEnqueue ? false : state.paused);
      startOnFirstEnqueue = false;
      schedulePump();
      return true;
    },
    async cancel(id) {
      const item = state.items.find((candidate) => candidate.id === id);
      if (!item || !unfinished(item)) return;
      if (item.status === "queued") {
        if (dependencies.abandon) {
          await controller.abandon(id);
          return;
        }
        patchItem(id, { status: "cancelled", cancelling: false, error: null });
        return;
      }
      if (item.cancelling || !execution || execution.itemId !== id) return;
      const token = execution;
      patchItem(id, { cancelling: true });
      if (item.claiming || !token.jobId) {
        token.pendingCancel = true;
        return;
      }
      try {
        const accepted = await dependencies.cancel(token.jobId);
        if (execution !== token) return;
        if (!accepted) {
          patchItem(id, { cancelling: false });
          reportError(
            message(
              "停止请求未被接受，任务仍按实际状态运行。",
              "The stop request was not accepted. The job is still being monitored.",
            ),
          );
        }
      } catch (error) {
        if (execution !== token) return;
        patchItem(id, { cancelling: false });
        reportError(errorText(error));
      }
      // Acceptance is only a request. execute() determines completed/cancelled/failed.
    },
    retry(id, destinationIndices) {
      if (state.loading || state.storageError || enqueuePending) {
        reportError(message("会话任务记录尚未就绪，请等待或重新载入。", "Session job records are not ready. Wait or reload them."));
        return;
      }
      const item = state.items.find((candidate) => candidate.id === id);
      if (!item || !["failed", "cancelled", "interrupted", "partial_success"].includes(item.status))
        return;
      if (destinationIndices && (!destinationIndices.length || destinationIndices.some((index) => !Number.isInteger(index) || index < 0 || index >= item.config.destinations.length))) {
        reportError(message("请选择有效的补拷目标。", "Select valid repair destinations."));
        return;
      }
      const key = queueInputKey(item);
      const pending = state.items.filter(unfinished);
      if (pending.some((candidate) => queueInputKey(candidate) === key)) {
        reportError(
          message(
            "该任务的素材与备份路径已在队列中，无法重复重试。",
            "The source and output folders are already queued; retry was not added.",
          ),
        );
        return;
      }
      const conflict = conflictingOutputPath(
        resolvedOutputPaths(item),
        pending.flatMap(resolvedOutputPaths),
      );
      if (conflict !== null) {
        reportError(
          message(
            "输出目录与队列中的任务重叠，无法重新加入队列：",
            "The output folder overlaps another queued job; retry was not added: ",
          ) + conflict,
        );
        return;
      }
      if (dependencies.requeue) {
        // Save the repair in the current session before claiming a new attempt;
        // reloading the UI while paused must retain the selected targets.
        enqueuePending = true;
        return (async () => {
          try {
            const record = await dependencies.requeue!(id, destinationIndices);
            if (record.id !== id || record.state !== "queued")
              throw new Error(message("补拷入队回执不匹配。", "The repair queue receipt does not match."));
            patchItem(id, itemFromDurableRecord(record, false));
          } catch (error) {
            const text = message("会话补拷入队未确认，未启动传输，请重新载入会话任务：", "Session repair entry was not confirmed. No transfer started. Reload the session jobs: ") + errorText(error);
            publish(state.items, true, { storageError: text });
            reportError(text);
          } finally {
            enqueuePending = false;
            schedulePump();
          }
        })();
      }
      const jobId = freshJobId();
      usedJobIds.add(jobId);
      patchItem(id, {
        config: {
          ...structuredClone(item.config),
          job_id: jobId,
          force_reverify: true,
          resume_from_job_id: item.config.job_id,
          repair_destination_indices: destinationIndices ? [...destinationIndices] : undefined,
        },
        status: "queued",
        snapshot: null,
        report: item.report,
        error: null,
        cancelling: false,
      });
      // Preserve the paused state after a failure. Resume is an explicit user action.
      schedulePump();
    },
    async abandon(id) {
      if (enqueuePending) return;
      const item = state.items.find((entry) => entry.id === id);
      if (!item || item.status === "running") return;
      try {
        const updated = dependencies.abandon ? itemFromDurableRecord(await dependencies.abandon(id), false)
          : { ...item, status: "abandoned" as const, cancelling: false };
        patchItem(id, updated);
      } catch (error) { reportError(errorText(error)); }
    },
    async relocate(id, changes) {
      if (enqueuePending) throw new Error(message("正在更新会话任务记录，请稍后重试。", "Session job records are being updated. Try again shortly."));
      const item = state.items.find((entry) => entry.id === id);
      if (!item || item.status === "running" || !dependencies.relocate) return;
      try {
        const updated = itemFromDurableRecord(await dependencies.relocate(id, changes), true);
        patchItem(id, updated, true);
      } catch (error) { reportError(errorText(error)); throw error; }
    },
    async reload() {
      if (execution || enqueuePending || state.loading) return;
      hydration = hydrate();
      await hydration;
    },
    clearFinished() {
      if (enqueuePending) return;
      // A finished ancestor remains needed to release (or retry) waiting copies.
      const retained = new Set(state.items.filter(unfinished).map((item) => item.id));
      const entries = new Map(state.items.map((item) => [item.id, item]));
      for (const id of retained) {
        const parentId = entries.get(id)?.dependsOnId;
        if (parentId) retained.add(parentId);
      }
      publish(state.items.filter((item) => retained.has(item.id)));
    },
    pauseQueue() {
      startOnFirstEnqueue = false;
      if (!state.paused) publish(state.items, true);
    },
    resumeQueue() {
      startOnFirstEnqueue = false;
      if (state.loading || state.storageError) return;
      if (state.paused) publish(state.items, false);
      schedulePump();
    },
    invalidateSafety(reason) {
      let changed = false;
      const items = state.items.map((item) => {
        if (!item.liveSafetyValid) return item;
        changed = true;
        const report = item.report ? { ...item.report, safe_to_format: false,
          safety_decision: item.report.safety_decision ? { ...item.report.safety_decision, historical: true, eligible: false } : undefined,
          safe_format_reasons: [...new Set([...(item.report.safe_format_reasons || []), reason])] } : null;
        return { ...item, report, liveSafetyValid: false };
      });
      if (changed) publish(items);
    },
  };
  return controller;
}
