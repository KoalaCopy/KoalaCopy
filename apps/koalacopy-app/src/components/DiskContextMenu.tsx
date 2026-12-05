import {
  useEffect,
  useLayoutEffect,
  useRef,
  useState,
  type KeyboardEvent as ReactKeyboardEvent,
} from "react";
import { createPortal } from "react-dom";
import { ChevronRight, LoaderCircle } from "lucide-react";
import { listDiskFolders } from "../lib/api";
import "./disk-menu.css";

export type DiskMenuAction =
  | "label" | "source" | "destination" | "unassign"
  | "verify-disk" | "verify-folder" | "eject" | "rename" | "hide" | "open"
  | "source-folder" | "destination-folder" | "cascade" | "source-info";

export interface DiskContextMenuProps {
  zh: boolean;
  x: number;
  y: number;
  label: string;
  path: string;
  role: "source" | "destination" | "unassigned";
  readOnly: boolean;
  canRename: boolean;
  canEject: boolean;
  busy: boolean;
  isCascaded?: boolean;
  cascadeSources: Array<{ path: string; label: string }>;
  onAction: (action: DiskMenuAction, path?: string) => void;
  onClose: () => void;
}

type Submenu = "source-folder" | "destination-folder" | "cascade" | "verification";
const enabledButtons = (element: HTMLElement | null) => Array.from(
  element?.querySelectorAll<HTMLButtonElement>('button[role="menuitem"]:not(:disabled)') || [],
);
const clamp = (value: number, max: number) => Math.max(8, Math.min(value, max));

export function DiskContextMenu({
  zh, x, y, label, path, role, readOnly, canRename, canEject, busy,
  cascadeSources, isCascaded = false, onAction, onClose,
}: DiskContextMenuProps) {
  const rootRef = useRef<HTMLDivElement>(null);
  const submenuRef = useRef<HTMLDivElement>(null);
  const triggerRefs = useRef<Partial<Record<Submenu, HTMLButtonElement | null>>>({});
  const restoreFocusRef = useRef<HTMLElement | null>(
    document.activeElement instanceof HTMLElement ? document.activeElement : null,
  );
  const callbacksRef = useRef({ onClose, onAction });
  callbacksRef.current = { onClose, onAction };
  const keyboardOpenRef = useRef(false);
  const [submenu, setSubmenu] = useState<Submenu | null>(null);
  const [rootPosition, setRootPosition] = useState({ left: x, top: y });
  const [subPosition, setSubPosition] = useState({ left: x, top: y });
  const [folders, setFolders] = useState<Array<{ name: string; path: string }>>([]);
  const [foldersLoading, setFoldersLoading] = useState(false);
  const [foldersError, setFoldersError] = useState("");

  useLayoutEffect(() => {
    const position = () => {
      const rect = rootRef.current?.getBoundingClientRect();
      if (rect) setRootPosition({
        left: clamp(x, window.innerWidth - rect.width - 8),
        top: clamp(y, window.innerHeight - rect.height - 8),
      });
    };
    position();
    window.addEventListener("resize", position);
    return () => window.removeEventListener("resize", position);
  }, [x, y, role]);

  useLayoutEffect(() => {
    if (!submenu) return;
    const position = () => {
      const anchor = triggerRefs.current[submenu]?.getBoundingClientRect();
      const child = submenuRef.current?.getBoundingClientRect();
      const parent = rootRef.current?.getBoundingClientRect();
      if (!anchor || !child || !parent) return;
      const right = parent.right - 1;
      const left = right + child.width <= window.innerWidth - 8
        ? right : parent.left - child.width + 1;
      setSubPosition({
        left: clamp(left, window.innerWidth - child.width - 8),
        top: clamp(anchor.top - 4, window.innerHeight - child.height - 8),
      });
    };
    position();
    window.addEventListener("resize", position);
    const parent = rootRef.current;
    parent?.addEventListener("scroll", position);
    if (keyboardOpenRef.current) {
      enabledButtons(submenuRef.current)[0]?.focus({ preventScroll: true });
      keyboardOpenRef.current = false;
    }
    return () => {
      window.removeEventListener("resize", position);
      parent?.removeEventListener("scroll", position);
    };
  }, [submenu, folders, foldersLoading, foldersError, rootPosition]);

  useEffect(() => {
    const previousFocus = restoreFocusRef.current;
    enabledButtons(rootRef.current)[0]?.focus({ preventScroll: true });
    const outside = (event: PointerEvent) => {
      if (event.target instanceof Node &&
          !rootRef.current?.contains(event.target) &&
          !submenuRef.current?.contains(event.target)) callbacksRef.current.onClose();
    };
    const blur = () => callbacksRef.current.onClose();
    document.addEventListener("pointerdown", outside, true);
    window.addEventListener("blur", blur);
    return () => {
      document.removeEventListener("pointerdown", outside, true);
      window.removeEventListener("blur", blur);
      if (previousFocus?.isConnected) previousFocus.focus({ preventScroll: true });
    };
  }, []);

  useEffect(() => {
    if (submenu !== "source-folder" && submenu !== "destination-folder") return;
    let current = true;
    setFoldersLoading(true);
    setFoldersError("");
    setFolders([]);
    listDiskFolders(path).then((items) => {
      if (current) setFolders(items);
    }).catch((error: unknown) => {
      if (current) setFoldersError(String(error));
    }).finally(() => {
      if (current) setFoldersLoading(false);
    });
    return () => { current = false; };
  }, [submenu, path]);

  useEffect(() => {
    if (busy && submenu === "verification") setSubmenu(null);
  }, [busy, submenu]);

  const act = (action: DiskMenuAction, selectedPath?: string) => {
    callbacksRef.current.onClose();
    callbacksRef.current.onAction(action, selectedPath);
  };
  const openSubmenu = (next: Submenu, keyboard = false) => {
    keyboardOpenRef.current = keyboard;
    if (submenu === next && keyboard) {
      enabledButtons(submenuRef.current)[0]?.focus({ preventScroll: true });
      keyboardOpenRef.current = false;
    }
    setSubmenu(next);
  };
  const closeSubmenu = () => {
    if (submenu) triggerRefs.current[submenu]?.focus({ preventScroll: true });
    setSubmenu(null);
  };
  const onKey = (event: ReactKeyboardEvent<HTMLDivElement>) => {
    const inSubmenu = submenuRef.current?.contains(event.target as Node);
    if (event.key === "Escape") {
      event.preventDefault();
      event.stopPropagation();
      if (submenu) closeSubmenu();
      else callbacksRef.current.onClose();
    } else if (event.key === "Tab") {
      event.preventDefault();
      callbacksRef.current.onClose();
    } else if (event.key === "ArrowLeft" && submenu) {
      event.preventDefault();
      closeSubmenu();
    } else if (event.key === "ArrowRight" && !inSubmenu) {
      const key = (event.target as HTMLElement).dataset.submenu as Submenu | undefined;
      if (key && !(event.target as HTMLButtonElement).disabled) {
        event.preventDefault();
        openSubmenu(key, true);
      }
    } else if (["ArrowDown", "ArrowUp", "Home", "End"].includes(event.key)) {
      event.preventDefault();
      const buttons = enabledButtons(inSubmenu ? submenuRef.current : rootRef.current);
      if (!buttons.length) return;
      const current = buttons.indexOf(document.activeElement as HTMLButtonElement);
      const index = event.key === "Home" ? 0 : event.key === "End" ? buttons.length - 1
        : (current + (event.key === "ArrowDown" ? 1 : -1) + buttons.length) % buttons.length;
      buttons[index]?.focus();
      if (!inSubmenu) setSubmenu(null);
    }
  };
  const waiting = zh ? "请等待传输、扫描或磁盘操作结束" : "Wait for transfers, scans, and disk operations to finish";
  const readonlyReason = zh ? "此磁盘为只读" : "This disk is read-only";
  const item = (action: DiskMenuAction, text: string, disabled = false, reason = "") => (
    <button type="button" role="menuitem" disabled={disabled || (busy && (action === "rename" || action === "eject"))}
      title={busy && (action === "rename" || action === "eject") ? waiting : reason || text}
      onMouseEnter={() => setSubmenu(null)} onClick={() => act(action)}>
      <span>{text}</span>
    </button>
  );
  const branch = (key: Submenu, text: string, disabled = false, reason = "") => (
    <button type="button" role="menuitem" data-submenu={key}
      ref={(element) => { triggerRefs.current[key] = element; }}
      aria-haspopup="menu" aria-expanded={submenu === key}
      disabled={disabled || (busy && key === "verification")} title={busy && key === "verification" ? waiting : reason || text}
      className={submenu === key ? "is-expanded" : undefined}
      onMouseEnter={() => {
        if (!disabled && !(busy && key === "verification")) openSubmenu(key);
        else setSubmenu(null);
      }}
      onClick={(event) => openSubmenu(key, event.detail === 0)}>
      <span>{text}</span><ChevronRight size={12} aria-hidden="true" />
    </button>
  );
  const divider = <div className="disk-actions-divider" role="separator" />;
  const subTitle = submenu === "source-folder" ? (zh ? "源文件夹" : "Source Folder")
    : submenu === "destination-folder" ? (zh ? "目标文件夹" : "Destination Folder")
    : submenu === "cascade" ? (zh ? "级联来源" : "Cascade from") : (zh ? "校验" : "Verification");

  return createPortal(<>
    <div ref={rootRef} role="menu" aria-label={zh ? `${label} 的磁盘操作` : `Disk actions for ${label}`}
      className="disk-actions-menu" style={rootPosition} onKeyDown={onKey}
      onClick={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}>
      {item("label", zh ? "添加标签…" : "Add Label…")}
      {role === "source" && item("source-info", zh ? "源信息…" : "Source info…")}
      {divider}
      {branch("source-folder", zh ? "源文件夹" : "Source Folder")}
      {branch("destination-folder", zh ? "目标文件夹" : "Destination Folder", readOnly, readOnly ? readonlyReason : "")}
      {divider}
      {item("source", zh ? "设为源素材" : "Set as Source", role === "source",
        role === "source" ? (zh ? "已经是源素材" : "Already a source") : "")}
      {item("destination", zh ? "设为备份目标" : "Set as Destination", readOnly || role === "destination",
        readOnly ? readonlyReason : role === "destination" ? (zh ? "已经是备份目标" : "Already a destination") : "")}
      {branch("cascade", zh ? "级联来源…" : "Cascade from…", readOnly || (!cascadeSources.length && !isCascaded),
        readOnly ? readonlyReason : !cascadeSources.length && !isCascaded
          ? (zh ? "请先添加另一个备份目标" : "Add another destination first") : "")}
      {divider}
      {branch("verification", zh ? "校验" : "Verification")}
      {divider}
      {item("eject", zh ? `弹出 ${label}` : `Eject ${label}`, !canEject,
        !canEject ? (zh ? "此磁盘当前不可安全弹出" : "This disk cannot currently be safely ejected") : "")}
      {item("rename", zh ? `重命名 ${label}` : `Rename ${label}`, !canRename,
        !canRename ? (zh ? "此磁盘不支持重命名" : "This disk cannot be renamed") : "")}
      {item("hide", zh ? `隐藏 ${label}` : `Hide ${label}`)}
      <button type="button" role="menuitem" onMouseEnter={() => setSubmenu(null)}
        onClick={() => act("open")} title={path}>
        <span>{zh ? "在资源管理器中打开" : "Open in Explorer"}</span>
      </button>
      {role !== "unassigned" && <>{divider}{item("unassign", role === "source"
        ? (zh ? "从源素材移除" : "Remove from Sources")
        : (zh ? "从备份目标移除" : "Remove from Destinations"))}</>}
    </div>
    {submenu && <div ref={submenuRef} role="menu" aria-label={subTitle}
      className="disk-actions-menu disk-actions-submenu" style={subPosition}
      onKeyDown={onKey} onClick={(event) => event.stopPropagation()}
      onContextMenu={(event) => event.preventDefault()}>
      {(submenu === "source-folder" || submenu === "destination-folder") && <>
        <button type="button" role="menuitem" onClick={() => act(submenu)}>
          <span>{zh ? "浏览并选择文件夹…" : "Browse…"}</span>
        </button>
        {divider}
        {foldersLoading && <div className="disk-actions-status" role="status">
          <LoaderCircle className="disk-menu-loading" size={13} />{zh ? "正在读取文件夹…" : "Loading folders…"}
        </div>}
        {foldersError && <div className="disk-actions-status is-error" role="status" title={foldersError}>
          {zh ? "无法读取文件夹，请使用浏览。" : "Cannot list folders. Use Browse."}
        </div>}
        {!foldersLoading && !foldersError && !folders.length && <div className="disk-actions-status">
          {zh ? "没有子文件夹" : "No subfolders"}
        </div>}
        {folders.map((folder) => <button type="button" role="menuitem" key={folder.path}
          title={folder.path} onClick={() => act(submenu, folder.path)}><span>{folder.name}</span></button>)}
      </>}
      {submenu === "cascade" && isCascaded && <>
        <button type="button" role="menuitem" onClick={() => act("cascade", "")}>
          <span>{zh ? "直接从源复制" : "Copy directly from source"}</span>
        </button>
        {cascadeSources.length > 0 && divider}
      </>}
      {submenu === "cascade" && cascadeSources.map((source) => <button type="button" role="menuitem"
        key={source.path} title={source.path} onClick={() => act("cascade", source.path)}>
        <span>{source.label}</span>
      </button>)}
      {submenu === "verification" && <>
        <button type="button" role="menuitem" onClick={() => act("verify-disk")} title={path}>
          <span>{zh ? `校验 ${label}…` : `Verify ${label}…`}</span>
        </button>
        <button type="button" role="menuitem" onClick={() => act("verify-folder")}>
          <span>{zh ? "校验文件夹…" : "Verify Folder…"}</span>
        </button>
      </>}
    </div>}
  </>, document.body);
}
