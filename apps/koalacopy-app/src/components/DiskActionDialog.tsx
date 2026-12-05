import { useEffect, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { LoaderCircle, X } from "lucide-react";
import { formatBytes, isTauriRuntime, type DiskVerifyResult } from "../lib/api";
import { mhlVerificationPassed } from "../lib/verification";
import "./disk-actions.css";

export interface DiskDialogState {
  kind: "label" | "rename" | "verify" | "source-info";
  path: string;
  label: string;
  busy?: boolean;
  error?: string;
  result?: DiskVerifyResult;
}

export function DiskActionDialog({ state, zh, onClose, onSubmit, children }: {
  state: DiskDialogState;
  zh: boolean;
  onClose: () => void;
  onSubmit: (value: string) => void;
  children?: ReactNode;
}) {
  const dialog = useRef<HTMLDialogElement>(null);
  const [value, setValue] = useState(state.label);
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    dialog.current?.showModal();
    dialog.current?.querySelector<HTMLInputElement>("input")?.select();
    return () => { dialog.current?.close(); previous?.focus(); };
  }, []);
  const verify = state.kind === "verify";
  const title = verify ? zh ? "MHL 校验" : "MHL verification"
    : state.kind === "source-info" ? zh ? "源信息" : "Source info"
    : state.kind === "label" ? zh ? "添加标签" : "Add label"
    : zh ? "重命名磁盘" : "Rename disk";
  const reports = state.result?.reports || [];
  const successful = isTauriRuntime() && reports.length > 0 && reports.every(mhlVerificationPassed) && !state.result?.errors.length;
  return createPortal(
    <dialog ref={dialog} className="disk-action-dialog" onCancel={(event) => {
      event.preventDefault();
      if (!state.busy) onClose();
    }} aria-labelledby="disk-action-title">
      <header><h2 id="disk-action-title">{title}</h2>
        <button type="button" className="disk-tool" disabled={state.busy} onClick={onClose} aria-label={zh ? "关闭" : "Close"}><X size={16} /></button>
      </header>
      <p className="disk-action-path">{state.path}</p>
      {state.kind === "source-info" ? <>
        {children}
        <footer><button type="button" className="btn" onClick={onClose}>{zh ? "关闭" : "Close"}</button></footer>
      </> : !verify ? <form onSubmit={(event) => { event.preventDefault(); if (!state.busy) onSubmit(value.trim()); }}>
        <label htmlFor="disk-action-value">{state.kind === "label" ? zh ? "素材标签" : "Source label" : zh ? "磁盘卷标" : "Volume name"}</label>
        <input id="disk-action-value" autoFocus value={value} disabled={state.busy} maxLength={state.kind === "rename" ? 32 : 120} onChange={(event) => setValue(event.target.value)} />
        <p className="disk-action-help">{state.kind === "label"
          ? zh ? "标签用于素材识别与归档命名，留空可恢复原名。保存后设为源素材，不修改磁盘卷标。" : "Labels identify sources and name backup folders. Leave blank to restore the name. Saving sets this item as a source without renaming the volume."
          : zh ? "将修改此磁盘在 Windows 中显示的卷标。" : "This changes the volume name displayed in Windows."}</p>
        {state.error && <p role="alert" className="disk-action-error">{state.error}</p>}
        <footer><button type="button" className="btn" disabled={state.busy} onClick={onClose}>{zh ? "取消" : "Cancel"}</button>
          <button type="submit" className="btn btn-primary" disabled={state.busy || (state.kind === "rename" && !value.trim())}>{state.busy && <LoaderCircle size={14} className="disk-spin" />}{zh ? "保存" : "Save"}</button></footer>
      </form> : <>
        {!isTauriRuntime() && <p className="disk-action-help">{zh ? "浏览器演示数据" : "Browser demonstration data"}</p>}
        {state.busy && <p className="disk-action-progress" role="status"><LoaderCircle size={18} className="disk-spin" />{zh ? "正在查找 ASC MHL 清单并读回校验文件…" : "Finding ASC MHL manifests and reading files for verification…"}</p>}
        {state.error && <p role="alert" className="disk-action-error">{state.error}</p>}
        {state.result && <div className="disk-verify-results">
          <p role="status" className={successful ? "disk-action-success" : "disk-action-error"}>{successful ? zh ? "校验通过" : "Verification passed" : zh ? "校验未通过或不完整" : "Verification failed or incomplete"}</p>
          <p>{reports.length} {zh ? "份清单" : "manifests"} · {reports.reduce((sum, report) => sum + report.checked_files, 0)} {zh ? "个文件" : "files"} · {formatBytes(reports.reduce((sum, report) => sum + report.verified_bytes, 0))}</p>
          <p className="disk-action-help">{zh ? "MHL 校验不代表源卡格式化资格；跟踪清单之外的文件不在其校验范围内。" : "MHL verification does not establish source-card format eligibility. Files outside a tracked manifest are not covered."}</p>
          {reports.map((report, index) => <details key={`${report.root_path}-${index}`} open={!mhlVerificationPassed(report)}>
            <summary>{report.root_path} · {isTauriRuntime() && mhlVerificationPassed(report) ? zh ? "严格校验通过" : "Strict verification passed" : zh ? "未通过或证据不完整" : "Failed or incomplete evidence"}</summary>
            <p>{zh ? "范围：" : "Scope: "}{report.scope === "complete_directory" ? zh ? "完整目录" : "Complete directory" : report.scope === "tracked_files" ? zh ? "清单跟踪文件" : "Tracked files" : zh ? "未确认" : "Unconfirmed"}
              {` · ${report.chain_generations || 0} ${zh ? "代清单" : "manifest generations"}`}</p>
            <p className="disk-action-help">{report.cache_bypassed === true
              ? zh ? "本次读回已使用请求的缓存绕过路径。" : "This read-back used the requested cache-bypass path."
              : zh ? "缓存绕过未确认；不能计为严格安全副本。" : "Cache bypass is unconfirmed; this cannot count as a strict safety copy."}</p>
            {!mhlVerificationPassed(report) && !report.mismatches.length && <p className="disk-action-error">{zh ? "清单为空、策略版本未知或严格验证证据缺失，不能判定通过。" : "An empty manifest, unknown policy version or missing strict evidence cannot pass."}</p>}
            {report.mismatches.map((mismatch, i) => <p className="disk-action-error" key={i}>{mismatch.rel_path}: {mismatch.reason}</p>)}
          </details>)}
          {state.result.errors.map((error, index) => <p className="disk-action-error" key={index}>{error.path}: {error.message}</p>)}
        </div>}
        <footer><button type="button" className="btn" disabled={state.busy} onClick={onClose}>{zh ? "关闭" : "Close"}</button></footer>
      </>}
    </dialog>, document.body,
  );
}
