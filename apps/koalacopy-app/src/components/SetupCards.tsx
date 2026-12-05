import {
  useEffect,
  useRef,
  useState,
  type MouseEvent as ReactMouseEvent,
  type PointerEvent as ReactPointerEvent,
  type ReactNode,
} from "react";
import { createPortal } from "react-dom";
import {
  ArrowLeft,
  ArrowRight,
  LoaderCircle,
  LockKeyhole,
  Menu,
  Pencil,
  Plus,
  RefreshCw,
  TriangleAlert,
  X,
} from "lucide-react";
import type { DestinationSpec, SourceInspection, VolumeInfo } from "../types";
import { ejectDisk, formatBytes, openLocalPath, pickFolderDialog, renameDisk, verifyDiskMhl } from "../lib/api";
import { normalizeStoragePath, storageItemKind } from "../lib/storagePath";
import { partitionLayoutPresentation, sourceScopeLabel } from "../lib/verification";
import { DiskIcon, diskIdentityLabel } from "./DiskIcon";
import { DiskContextMenu, type DiskMenuAction } from "./DiskContextMenu";
import { DiskActionDialog, type DiskDialogState } from "./DiskActionDialog";
import "./disks.css";

export interface SelectedSource {
  path: string;
  label: string;
  info: SourceInspection | null;
  error?: string;
}

interface SetupCardsProps {
  zh: boolean;
  volumes: VolumeInfo[];
  sources: SelectedSource[];
  destinations: DestinationSpec[];
  inspectingPaths: string[];
  discoveringCameras?: boolean;
  onAddSource: (path?: string, label?: string) => void;
  onRemoveSource: (path: string) => void;
  onAddDestination: (path?: string, label?: string) => void;
  onRemoveDestination: (path: string) => void;
  onRefreshVolumes: () => Promise<void> | void;
  onRenameSource: (path: string, label: string) => void;
  centerContent?: ReactNode;
  footer?: ReactNode;
  centerView: "disks" | "transfers";
  onChangeView: (view: "disks" | "transfers") => void;
  transferCount: number;
  pendingCount: number;
  interactionDisabled?: boolean;
  diskOperationsBusy?: boolean;
  cascadeLinks?: Record<string, string>;
  onSetCascade?: (path: string, upstream: string, label: string) => void;
  onRenameVolume?: (path: string, label: string) => void;
}

type DiskRole = "source" | "destination" | "unassigned";
interface DiskItem {
  path: string;
  label: string;
  role: DiskRole;
  volume?: VolumeInfo;
}
interface DiskMenu {
  item: DiskItem;
  x: number;
  y: number;
}
interface DragPreview extends DiskItem {
  width: number;
  iconSize: number;
}
interface PointerDrag {
  item: DragPreview;
  pointerId: number;
  startX: number;
  startY: number;
  offsetX: number;
  offsetY: number;
  active: boolean;
  element: HTMLElement;
}
const nameOf = (path: string) =>
  path
    .replace(/[\\/]+$/, "")
    .split(/[\\/]/)
    .pop() || path;
const normalized = normalizeStoragePath;
const hiddenDisksStorageKey = "koalacopy.hidden-disks.v1";
const hiddenVolumeKey = (volume: VolumeInfo) => JSON.stringify([
  normalized(volume.mount_point), volume.name, volume.total_bytes,
]);
const pathWithin = (path: string, parent: string) => {
  const target = normalized(path);
  const root = normalized(parent);
  return target === root || target.startsWith(`${root}/`);
};
function containingVolume(volumes: VolumeInfo[], path: string) {
  const target = normalized(path);
  return volumes
    .filter((volume) => {
      const mount = normalized(volume.mount_point);
      return target === mount || target.startsWith(mount.endsWith("/") ? mount : `${mount}/`);
    })
    .sort((a, b) => b.mount_point.length - a.mount_point.length)[0];
}

export function SetupCards({
  zh,
  volumes,
  sources,
  destinations,
  inspectingPaths,
  discoveringCameras = false,
  onAddSource,
  onRemoveSource,
  onAddDestination,
  onRemoveDestination,
  onRefreshVolumes,
  onRenameSource,
  centerContent,
  footer,
  centerView,
  onChangeView,
  transferCount,
  pendingCount,
  interactionDisabled = false,
  diskOperationsBusy = false,
  cascadeLinks = {},
  onSetCascade,
  onRenameVolume,
}: SetupCardsProps) {
  const [refreshing, setRefreshing] = useState(false);
  const [notice, setNotice] = useState("");
  const [menu, setMenu] = useState<DiskMenu | null>(null);
  const [dialog, setDialog] = useState<DiskDialogState | null>(null);
  const [operationBusy, setOperationBusy] = useState(false);
  const [hiddenDisks, setHiddenDisks] = useState<string[]>(() => {
    try {
      const saved: unknown = JSON.parse(localStorage.getItem(hiddenDisksStorageKey) ?? "[]");
      return Array.isArray(saved) ? saved.filter((entry): entry is string => typeof entry === "string") : [];
    } catch { return []; }
  });
  const [dragging, setDragging] = useState<DragPreview | null>(null);
  const [dropTarget, setDropTarget] = useState<DiskRole | null>(null);
  const [editingSource, setEditingSource] = useState<string | null>(null);
  const [selectedPath, setSelectedPath] = useState<string | null>(null);
  const workspaceRef = useRef<HTMLDivElement>(null);
  const pointerDragRef = useRef<PointerDrag | null>(null);
  const dragPreviewRef = useRef<HTMLDivElement>(null);
  const dragPositionRef = useRef({ x: 0, y: 0 });
  const dragFrameRef = useRef<number | null>(null);
  const suppressPointerClickRef = useRef(false);
  const cancelPointerDragRef = useRef<() => void>(() => {});
  const pointerActionsRef = useRef<{
    resolveItem: (path: string) => DiskItem | null;
    assign: (item: DiskItem, role: DiskRole) => void;
    disabled: boolean;
  } | null>(null);
  const sourceBytes = sources.reduce(
    (sum, source) => sum + (source.info?.total_bytes || 0),
    0,
  );
  const sourceFiles = sources.reduce(
    (sum, source) => sum + (source.info?.file_count || 0),
    0,
  );
  const scanning = inspectingPaths.length > 0;
  const protectedDiskBusy = diskOperationsBusy || scanning || discoveringCameras || operationBusy;
  const sourceIncomplete = sources.some(
    (source) => !source.info || !!source.error,
  );
  const destinationCountsByVolume = new Map<string, number>();
  for (const destination of destinations) {
    const volume = containingVolume(volumes, destination.base_path);
    if (!volume) continue;
    const key = normalized(volume.mount_point);
    destinationCountsByVolume.set(
      key,
      (destinationCountsByVolume.get(key) || 0) + 1,
    );
  }
  const assignedMounts = new Set(
    [
      ...sources.map(
        (source) => containingVolume(volumes, source.path)?.mount_point,
      ),
      ...destinations.map(
        (destination) =>
          containingVolume(volumes, destination.base_path)?.mount_point,
      ),
    ]
      .filter((path): path is string => !!path)
      .map(normalized),
  );
  const availableVolumes = volumes.filter(
    (volume) => !assignedMounts.has(normalized(volume.mount_point)) && !hiddenDisks.includes(hiddenVolumeKey(volume)),
  );

  useEffect(() => {
    try { localStorage.setItem(hiddenDisksStorageKey, JSON.stringify(hiddenDisks)); }
    catch { /* Keep hiding available for this session if storage is unavailable. */ }
  }, [hiddenDisks]);

  useEffect(() => {
    if (!selectedPath) return;
    const paths = [
      ...volumes.map((volume) => volume.mount_point),
      ...sources.map((source) => source.path),
      ...destinations.map((destination) => destination.base_path),
    ];
    if (!paths.some((path) => normalized(path) === selectedPath)) {
      setSelectedPath(null);
    }
  }, [selectedPath, volumes, sources, destinations]);

  useEffect(() => {
    if (interactionDisabled) {
      setMenu(null);
      cancelPointerDragRef.current();
    }
  }, [interactionDisabled]);

  useEffect(() => {
    if (!notice) return;
    const timer = window.setTimeout(() => setNotice(""), 5000);
    return () => window.clearTimeout(timer);
  }, [notice]);

  const resolveItem = (path: string): DiskItem | null => {
    const key = normalized(path);
    const source = sources.find((item) => normalized(item.path) === key);
    if (source)
      return {
        path: source.path,
        label: source.label,
        role: "source",
        volume: containingVolume(volumes, source.path),
      };
    const destination = destinations.find(
      (item) => normalized(item.base_path) === key,
    );
    if (destination)
      return {
        path: destination.base_path,
        label: destination.label,
        role: "destination",
        volume: containingVolume(volumes, destination.base_path),
      };
    const volume = volumes.find((item) => normalized(item.mount_point) === key);
    return volume
      ? {
          path: volume.mount_point,
          label: volume.name || volume.mount_point,
          role: "unassigned",
          volume,
        }
      : null;
  };
  const openMenu = (
    item: DiskItem,
    x: number,
    y: number,
    trigger: HTMLElement | null,
  ) => {
    if (interactionDisabled || operationBusy || dialog) return;
    setSelectedPath(normalized(item.path));
    trigger?.focus({ preventScroll: true });
    setMenu({ item, x, y });
  };
  const menuFromButton = (
    event: ReactMouseEvent<HTMLElement>,
    item: DiskItem,
  ) => {
    event.stopPropagation();
    const rect = event.currentTarget.getBoundingClientRect();
    openMenu(item, rect.right - 200, rect.bottom + 4, event.currentTarget);
  };
  const contextMenu = (event: ReactMouseEvent<HTMLElement>, item: DiskItem) => {
    if (event.target instanceof HTMLInputElement) return;
    event.preventDefault();
    const trigger =
      event.target instanceof Element
        ? event.target.closest<HTMLElement>("button")
        : null;
    openMenu(
      item,
      event.clientX,
      event.clientY,
      trigger ||
        event.currentTarget.querySelector<HTMLElement>(".disk-picture-button"),
    );
  };
  const assign = (item: DiskItem, role: DiskRole) => {
    setMenu(null);
    if (interactionDisabled || operationBusy) return;
    if (role === "destination" && item.volume?.is_read_only) {
      setNotice(
        zh
          ? "此设备为只读，不能用作备份目标。"
          : "This device is read-only and cannot be a destination.",
      );
      return;
    }
    if (role === item.role) return;
    if (role === "source") onAddSource(item.path, item.label);
    if (role === "destination") onAddDestination(item.path, item.label);
    if (role === "unassigned") {
      if (item.role === "source") onRemoveSource(item.path);
      if (item.role === "destination") onRemoveDestination(item.path);
    }
  };
  const originalLabel = (path: string) => {
    const volume = containingVolume(volumes, path);
    return volume && normalized(volume.mount_point) === normalized(path)
      ? volume.name || volume.mount_point : nameOf(path);
  };
  const unassignItem = (item: DiskItem) => {
    if (item.role === "source") onRemoveSource(item.path);
    if (item.role === "destination") onRemoveDestination(item.path);
  };
  const removeVolumeAssignments = (item: DiskItem) => {
    const root = item.volume?.mount_point || item.path;
    sources.filter((source) => pathWithin(source.path, root)).forEach((source) => onRemoveSource(source.path));
    destinations.filter((destination) => pathWithin(destination.base_path, root)).forEach((destination) => onRemoveDestination(destination.base_path));
  };
  const cascadeSourceFor = (path: string) => Object.entries(cascadeLinks)
    .find(([target]) => normalized(target) === normalized(path))?.[1];
  const cascadeCandidates = (item: DiskItem) => {
    if (!onSetCascade || item.volume?.is_read_only) return [];
    return destinations.filter((destination) => {
      if (normalized(destination.base_path) === normalized(item.path)) return false;
      const upstreamVolume = containingVolume(volumes, destination.base_path);
      if (item.volume && upstreamVolume && normalized(item.volume.mount_point) === normalized(upstreamVolume.mount_point)) return false;
      const seen = new Set<string>([normalized(item.path)]);
      let cursor: string | undefined = destination.base_path;
      while (cursor) {
        const key = normalized(cursor);
        if (seen.has(key)) return false;
        seen.add(key);
        cursor = cascadeSourceFor(cursor);
      }
      return true;
    }).map((destination) => ({ path: destination.base_path, label: destination.label }));
  };
  const verifyPath = async (path: string, label: string) => {
    if (protectedDiskBusy) {
      setNotice(zh ? "请等待传输、扫描或磁盘操作结束后再校验。" : "Wait for transfers, scans, and disk operations to finish before verifying.");
      return;
    }
    setDialog({ kind: "verify", path, label, busy: true });
    setOperationBusy(true);
    try {
      const result = await verifyDiskMhl(path);
      setDialog({ kind: "verify", path, label, result });
    } catch (error) {
      setDialog({ kind: "verify", path, label, error: String(error) });
    } finally { setOperationBusy(false); }
  };
  const handleDiskAction = async (item: DiskItem, action: DiskMenuAction, selectedFolder?: string) => {
    setMenu(null);
    if (interactionDisabled || operationBusy) return;
    try {
      if (action === "source" || action === "destination") {
        assign(item, action);
      } else if (action === "unassign") {
        unassignItem(item);
      } else if (action === "label") {
        setDialog({ kind: "label", path: item.path, label: item.label });
      } else if (action === "source-info" && item.role === "source") {
        setDialog({ kind: "source-info", path: item.path, label: item.label });
      } else if (action === "rename") {
        if (protectedDiskBusy) return;
        const volume = item.volume;
        if (!volume || normalized(item.path) !== normalized(volume.mount_point)) return;
        setDialog({ kind: "rename", path: volume.mount_point, label: volume.name });
      } else if (action === "source-folder" || action === "destination-folder") {
        const purpose = action === "source-folder" ? "source" : "destination";
        const path = selectedFolder || await pickFolderDialog(
          purpose === "source" ? zh ? "选择源素材文件夹" : "Select source folder"
            : zh ? "选择目标文件夹" : "Select destination folder",
          purpose, item.path,
        );
        if (!path) return;
        if (item.volume && !pathWithin(path, item.volume.mount_point)) {
          setNotice(zh ? "请选择此磁盘内的文件夹。" : "Choose a folder on this disk.");
          return;
        }
        if (purpose === "destination" && containingVolume(volumes, path)?.is_read_only) {
          setNotice(zh ? "只读磁盘不能作为备份目标。" : "Read-only disks cannot be destinations.");
          return;
        }
        if (normalized(path) === normalized(item.path)) {
          assign(item, purpose);
          return;
        }
        unassignItem(item);
        if (purpose === "source") onAddSource(path, originalLabel(path));
        else onAddDestination(path, originalLabel(path));
      } else if (action === "cascade") {
        if (selectedFolder === "") {
          onSetCascade?.(item.path, "", item.label);
          return;
        }
        if (!selectedFolder || !cascadeCandidates(item).some((candidate) => normalized(candidate.path) === normalized(selectedFolder))) return;
        onSetCascade?.(item.path, selectedFolder, item.label);
      } else if (action === "verify-disk") {
        await verifyPath(item.path, item.label);
      } else if (action === "verify-folder") {
        if (protectedDiskBusy) return;
        const path = await pickFolderDialog(zh ? "选择要校验的文件夹" : "Select folder to verify", "verify", item.path);
        if (path) await verifyPath(path, nameOf(path));
      } else if (action === "eject") {
        if (protectedDiskBusy || !item.volume) return;
        setOperationBusy(true);
        try {
          await ejectDisk(item.volume.mount_point);
          removeVolumeAssignments(item);
          await onRefreshVolumes();
          setNotice(zh ? `${item.volume.name || item.path} 已安全弹出。` : `${item.volume.name || item.path} was safely ejected.`);
        } finally { setOperationBusy(false); }
      } else if (action === "hide") {
        if (item.volume) {
          const key = hiddenVolumeKey(item.volume);
          setHiddenDisks((previous) => previous.includes(key) ? previous : [...previous, key]);
          removeVolumeAssignments(item);
        } else unassignItem(item);
        setSelectedPath(null);
      } else if (action === "open") {
        await openLocalPath(item.path);
      }
    } catch (error) { setNotice(String(error)); }
  };
  const submitDiskDialog = async (value: string) => {
    if (!dialog || dialog.busy) return;
    if (dialog.kind === "label") {
      const label = value || originalLabel(dialog.path);
      const item = resolveItem(dialog.path);
      if (item?.role === "source") onRenameSource(dialog.path, label);
      else onAddSource(dialog.path, label);
      setDialog(null);
    } else if (dialog.kind === "rename") {
      if (protectedDiskBusy) {
        setDialog({ ...dialog, error: zh ? "请等待传输、扫描或磁盘操作结束后再重命名。" : "Wait for transfers, scans, and disk operations to finish before renaming." });
        return;
      }
      setOperationBusy(true);
      setDialog({ ...dialog, busy: true, error: undefined });
      try {
        await renameDisk(dialog.path, value);
        onRenameVolume?.(dialog.path, value);
        setDialog(null);
        await onRefreshVolumes();
      } catch (error) {
        setDialog({ ...dialog, busy: false, error: String(error) });
      } finally { setOperationBusy(false); }
    }
  };
  pointerActionsRef.current = {
    resolveItem,
    assign,
    disabled: interactionDisabled || operationBusy || !!dialog,
  };

  useEffect(() => {
    const roleAtPoint = (x: number, y: number): DiskRole | null => {
      const zone = document
        .elementFromPoint(x, y)
        ?.closest<HTMLElement>("[data-disk-drop-target]");
      if (!zone || !workspaceRef.current?.contains(zone)) return null;
      const role = zone.dataset.diskDropTarget;
      // Only the visible add card accepts assignments. Side panels, their
      // whitespace, and existing disks must never act as implicit drop zones.
      if (role === "source" || role === "destination") {
        return zone.classList.contains("disk-add-tile") &&
          !zone.matches(":disabled") ? role : null;
      }
      return role === "unassigned" ? role : null;
    };
    const clearDrag = (updateState = true) => {
      const drag = pointerDragRef.current;
      pointerDragRef.current = null;
      if (dragFrameRef.current !== null) {
        window.cancelAnimationFrame(dragFrameRef.current);
        dragFrameRef.current = null;
      }
      if (drag?.element.hasPointerCapture(drag.pointerId)) {
        drag.element.releasePointerCapture(drag.pointerId);
      }
      if (updateState) {
        setDragging(null);
        setDropTarget(null);
      }
    };
    const cancel = () => {
      if (pointerDragRef.current?.active)
        suppressPointerClickRef.current = true;
      clearDrag();
    };
    cancelPointerDragRef.current = cancel;
    const resetClickSuppression = () => {
      suppressPointerClickRef.current = false;
    };
    const move = (event: PointerEvent) => {
      const drag = pointerDragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      if (pointerActionsRef.current?.disabled || !drag.element.isConnected) {
        cancel();
        return;
      }
      dragPositionRef.current = {
        x: event.clientX - drag.offsetX,
        y: event.clientY - drag.offsetY,
      };
      if (!drag.active) {
        if (
          Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY) <
          6
        )
          return;
        drag.active = true;
        try {
          drag.element.setPointerCapture(event.pointerId);
        } catch {
          /* Window listeners still track this pointer. */
        }
        window.getSelection()?.removeAllRanges();
        setDragging(drag.item);
        setMenu(null);
      }
      event.preventDefault();
      if (dragFrameRef.current === null) {
        dragFrameRef.current = window.requestAnimationFrame(() => {
          dragFrameRef.current = null;
          const preview = dragPreviewRef.current;
          const { x, y } = dragPositionRef.current;
          if (preview) preview.style.transform = `translate3d(${x}px, ${y}px, 0)`;
        });
      }
      setDropTarget(roleAtPoint(event.clientX, event.clientY));
    };
    const up = (event: PointerEvent) => {
      const drag = pointerDragRef.current;
      if (!drag || drag.pointerId !== event.pointerId) return;
      const moved =
        drag.active ||
        Math.hypot(event.clientX - drag.startX, event.clientY - drag.startY) >=
          6;
      const role = moved ? roleAtPoint(event.clientX, event.clientY) : null;
      if (moved) {
        event.preventDefault();
        suppressPointerClickRef.current = true;
      }
      clearDrag();
      if (moved && role && !pointerActionsRef.current?.disabled) {
        const item = pointerActionsRef.current?.resolveItem(drag.item.path);
        if (item) pointerActionsRef.current?.assign(item, role);
      }
    };
    const cancelEvent = (event: PointerEvent) => {
      if (pointerDragRef.current?.pointerId === event.pointerId) cancel();
    };
    const cancelOnEscape = (event: KeyboardEvent) => {
      if (event.key === "Escape" && !(event.target instanceof HTMLInputElement)) {
        setSelectedPath(null);
      }
      if (event.key === "Escape" && pointerDragRef.current) {
        event.preventDefault();
        cancel();
      }
    };
    const suppressDragClick = (event: MouseEvent) => {
      if (!suppressPointerClickRef.current || event.detail === 0) return;
      suppressPointerClickRef.current = false;
      event.preventDefault();
      event.stopImmediatePropagation();
    };
    window.addEventListener("pointerdown", resetClickSuppression, true);
    window.addEventListener("pointermove", move, {
      capture: true,
      passive: false,
    });
    window.addEventListener("pointerup", up, { capture: true, passive: false });
    window.addEventListener("pointercancel", cancelEvent, true);
    window.addEventListener("lostpointercapture", cancelEvent, true);
    window.addEventListener("blur", cancel);
    window.addEventListener("keydown", cancelOnEscape);
    window.addEventListener("click", suppressDragClick, true);
    return () => {
      window.removeEventListener("pointerdown", resetClickSuppression, true);
      window.removeEventListener("pointermove", move, true);
      window.removeEventListener("pointerup", up, true);
      window.removeEventListener("pointercancel", cancelEvent, true);
      window.removeEventListener("lostpointercapture", cancelEvent, true);
      window.removeEventListener("blur", cancel);
      window.removeEventListener("keydown", cancelOnEscape);
      window.removeEventListener("click", suppressDragClick, true);
      cancelPointerDragRef.current = () => {};
      clearDrag(false);
    };
  }, []);

  const pointerDown = (
    event: ReactPointerEvent<HTMLElement>,
    item: DiskItem,
  ) => {
    if (
      interactionDisabled ||
      event.button !== 0 ||
      !event.isPrimary ||
      pointerDragRef.current
    )
      return;
    if (
      event.target instanceof Element &&
      event.target.closest(
        "input, textarea, select, [contenteditable], .disk-more, .disk-name-editable",
      )
    )
      return;
    setSelectedPath(normalized(item.path));
    const rect = event.currentTarget.getBoundingClientRect();
    const iconRect = event.currentTarget
      .querySelector(".disk-picture-button > .disk-icon")
      ?.getBoundingClientRect();
    pointerDragRef.current = {
      item: { ...item, width: rect.width, iconSize: iconRect?.width || 88 },
      pointerId: event.pointerId,
      startX: event.clientX,
      startY: event.clientY,
      offsetX: event.clientX - rect.left,
      offsetY: event.clientY - (iconRect?.top ?? rect.top),
      active: false,
      element: event.currentTarget,
    };
  };
  const refresh = async () => {
    setRefreshing(true);
    try {
      await onRefreshVolumes();
    } catch (error) {
      setNotice(String(error));
    } finally {
      setRefreshing(false);
    }
  };
  const diskEvents = (item: DiskItem) => ({
    draggable: false,
    onClick: () => {
      if (!interactionDisabled) setSelectedPath(normalized(item.path));
    },
    onPointerDown: (event: ReactPointerEvent<HTMLElement>) =>
      pointerDown(event, item),
    onContextMenu: (event: ReactMouseEvent<HTMLElement>) =>
      contextMenu(event, item),
  });
  const renderIcon = (item: DiskItem) => {
    const kind = storageItemKind(item.path, item.volume?.mount_point);
    const selectLabel = kind === "folder"
      ? zh ? "选择文件夹" : "Select folder"
      : zh ? "选择磁盘" : "Select disk";
    const identityLabel = diskIdentityLabel(item.volume?.system_os, item.volume?.cloud_provider, zh);
    return (
      <>
        <div className="disk-picture">
          <button
            type="button"
            className="disk-picture-button"
            onClick={() => {
              if (!interactionDisabled) setSelectedPath(normalized(item.path));
            }}
            aria-label={[`${selectLabel} · ${item.label}`, identityLabel].filter(Boolean).join(" · ")}
            aria-pressed={selectedPath === normalized(item.path)}
            title={[item.path, identityLabel].filter(Boolean).join("\n")}
          >
            <DiskIcon
              size={88}
              kind={kind}
              systemOs={item.volume?.system_os}
              cloudProvider={item.volume?.cloud_provider}
              zh={zh}
            />
          </button>
          {item.volume?.is_read_only && (
            <span
              className="disk-readonly"
              title={zh ? "只读设备" : "Read-only device"}
            >
              <LockKeyhole size={12} />
            </span>
          )}
        </div>
        <button
          type="button"
          className="disk-more"
          onClick={(event) => menuFromButton(event, item)}
          aria-label={`${zh ? "更多操作" : "More actions"} · ${item.label}`}
          aria-haspopup="menu"
          title={zh ? "更多操作" : "More actions"}
        >
          <Menu size={18} strokeWidth={1.8} />
        </button>
      </>
    );
  };
  const renderAddTile = (role: "source" | "destination") => {
    const source = role === "source";
    const blocked = !!dragging && !source && !!dragging.volume?.is_read_only;
    const over = !!dragging && dropTarget === role;
    const label = source
      ? zh ? "添加源素材" : "Add source"
      : zh ? "添加备份目标" : "Add destination";
    const message = blocked
      ? zh ? "只读磁盘不能作为目标" : "Read-only disks cannot be destinations"
      : over
        ? source
          ? zh ? "松开以添加源素材" : "Release to add source"
          : zh ? "松开以添加备份目标" : "Release to add destination"
        : source
          ? zh ? "拖到此处添加源素材" : "Drop here to add source"
          : zh ? "拖到此处添加备份目标" : "Drop here to add destination";
    const CueIcon = blocked ? LockKeyhole : over ? source ? ArrowLeft : ArrowRight : Plus;
    return (
      <button
        type="button"
        className={`disk-tile disk-add-tile ${dragging ? "is-drop-ready" : ""} ${blocked ? "is-drop-unavailable" : ""} ${over ? "is-drop-target" : ""} ${over && blocked ? "is-drop-blocked" : ""}`}
        data-disk-drop-target={role}
        aria-label={label}
        aria-disabled={blocked || undefined}
        title={dragging ? message : source
          ? zh ? "选择源素材目录" : "Choose a source folder"
          : zh ? "选择备份目标目录" : "Choose a destination folder"}
        disabled={interactionDisabled || operationBusy}
        onClick={() => {
          // A release is handled by the pointer dispatcher, never by the
          // folder picker. Keep the card hit-testable throughout the drag.
          if (dragging || pointerDragRef.current?.active) return;
          setSelectedPath(null);
          if (source) onAddSource();
          else onAddDestination();
        }}
      >
        {dragging ? <span className="disk-add-cue" role="status">
          <CueIcon size={28} strokeWidth={1.5} aria-hidden="true" />
          <span>{message}</span>
        </span> : <Plus size={32} strokeWidth={1.5} aria-hidden="true" />}
      </button>
    );
  };

  const renderSourceDetails = (path: string) => {
    const source = sources.find((candidate) => normalized(candidate.path) === normalized(path));
    if (!source) return null;
    const volume = containingVolume(volumes, path);
    const layout = (source.info?.source_scope_evidence?.source_device || volume?.device_topology)?.partition_layout;
    const partition = partitionLayoutPresentation(layout, zh);
    const inspecting = inspectingPaths.some((candidate) => normalized(candidate) === normalized(path));
    return <div className="disk-source-details">
      <p>{source.info?.source_scope_evidence ? sourceScopeLabel(source.info.source_scope_evidence, zh)
        : storageItemKind(path, volume?.mount_point) === "disk"
          ? zh ? "卷根目录 · 整卡范围待确认" : "Volume root · Whole-card scope unconfirmed"
          : zh ? "所选目录 · 范围待确认" : "Selected directory · Scope unconfirmed"}</p>
      {inspecting ? <p className="disk-scanning">{zh ? "正在扫描…" : "Scanning…"}</p>
        : source.info && <p>{source.info.file_count} {zh ? "个文件" : "files"} · {formatBytes(source.info.total_bytes)}</p>}
      {source.error && <p className="disk-error">{source.error}</p>}
      <details open>
        <summary className={partition.confirmedScope ? undefined : "disk-warning"}>{partition.label}</summary>
        <p>{partition.detail}</p>
        {layout?.status === "confirmed" && layout.complete && <p>
          {layout.partition_style?.toUpperCase()} · {layout.partition_count} {zh ? "个分区" : "partitions"}
          {layout.method === "windows_ioctl_query_only" && (zh ? " · Windows 只读布局查询" : " · Windows read-only layout query")}
        </p>}
        {layout?.reason && <p>{layout.reason}</p>}
        {layout?.error_code != null && <p>{zh ? "系统错误码：" : "System error code: "}{layout.error_code}</p>}
        <p>{partition.action}</p>
      </details>
      {volume && normalized(path) !== normalized(volume.mount_point) && <button
        type="button" className="btn" disabled={protectedDiskBusy}
        title={zh ? "将本卷已选子目录替换为卷根目录，重新扫描范围；其他卷保持不变。" : "Replace selected folders on this volume with its root and scan again. Other volumes are retained."}
        onClick={() => {
          setDialog(null);
          onAddSource(volume.mount_point, volume.name || volume.mount_point);
        }}>
        {zh ? "改用整卷根目录" : "Use whole volume root"}
      </button>}
    </div>;
  };

  return (
    <div
      ref={workspaceRef}
      className={`disks-workspace ${dragging ? "is-dragging" : ""}`}
      inert={interactionDisabled || operationBusy || undefined}
      onPointerDown={(event) => {
        if (event.target instanceof Element &&
          !event.target.closest(".disk-tile, .disk-actions-menu, .disk-action-dialog")) {
          setSelectedPath(null);
        }
      }}
    >
      <section
        className="disk-side disk-sources"
        aria-label={zh ? "源素材" : "Sources"}
      >
        <header className="disk-side-heading">
          <h2>
            {zh ? "源素材" : "Sources"}
            {sources.length > 0 && <span>{sources.length}</span>}
            {discoveringCameras && (
              <span
                role="status"
                aria-label={zh ? "正在识别相机存储卡" : "Detecting camera cards"}
                title={zh ? "正在识别相机存储卡…" : "Detecting camera cards…"}
              >
                <LoaderCircle size={12} className="disk-spin" />
              </span>
            )}
          </h2>
        </header>
        <div className="disk-side-list">
          {renderAddTile("source")}
          {sources.map((source) => {
            const item: DiskItem = {
              path: source.path,
              label: source.label || nameOf(source.path),
              role: "source",
              volume: containingVolume(volumes, source.path),
            };
            const inspecting = inspectingPaths.some(
              (path) => normalized(path) === normalized(source.path),
            );
            return (
              <div
                className={`disk-tile disk-assigned ${selectedPath === normalized(item.path) ? "is-selected" : ""} ${source.error ? "has-error" : ""}`}
                key={source.path}
                {...diskEvents(item)}
              >
                {renderIcon(item)}
                {editingSource === source.path ? (
                  <SourceNameEditor
                    label={item.label}
                    zh={zh}
                    onSave={(label) => onRenameSource(source.path, label || originalLabel(source.path))}
                    onClose={() => setEditingSource(null)}
                  />
                ) : (
                  <button
                    type="button"
                    className="disk-name disk-name-editable"
                    title={`${zh ? "编辑素材标签" : "Edit source label"} · ${source.path}`}
                    onClick={() => setEditingSource(source.path)}
                  >
                    {item.label}
                    <Pencil size={11} />
                  </button>
                )}
                {inspecting ? (
                  <p className="disk-detail disk-scanning" role="status">
                    <LoaderCircle size={12} className="disk-spin" />
                    {zh ? "正在扫描…" : "Scanning…"}
                  </p>
                ) : source.error ? (
                  <p className="disk-detail disk-error" role="alert" title={source.error}>
                    <TriangleAlert size={12} />
                    {zh ? "扫描失败" : "Scan failed"}
                  </p>
                ) : source.info ? (
                  <p
                    className={`disk-detail ${source.info.file_count === 0 ? "disk-warning" : ""}`}
                    title={source.info.file_count === 0
                      ? zh ? "没有可传输的文件" : "No files to transfer"
                      : undefined}
                  >
                    {source.info.file_count === 0 && <TriangleAlert size={12} />}
                    {formatBytes(source.info.total_bytes)}
                  </p>
                ) : (
                  <p className="disk-detail disk-secondary">
                    {zh ? "等待扫描" : "Waiting to scan"}
                  </p>
                )}
              </div>
            );
          })}
        </div>
        {sources.length > 0 && (
          <footer
            className="disk-side-summary"
            title={zh ? `${sourceFiles} 个已扫描文件` : `${sourceFiles} scanned files`}
          >
            <span>{sources.length} {zh ? "个源" : "sources"}</span>
            <span>
              {scanning
                ? zh ? "扫描中" : "Scanning"
                : `${formatBytes(sourceBytes)}${sourceIncomplete ? (zh ? " 已扫描" : " scanned") : ""}`}
            </span>
          </footer>
        )}
      </section>

      <section className="disk-center" aria-label={zh ? "工作区" : "Workspace"}>
        <header className="disk-center-toolbar">
          <nav
            className="disk-view-switch"
            aria-label={zh ? "工作区视图" : "Workspace views"}
          >
            <button
              type="button"
              className={centerView === "disks" ? "is-active" : ""}
              aria-pressed={centerView === "disks"}
              onClick={() => onChangeView("disks")}
            >
              {zh ? "磁盘" : "Disks"}
            </button>
            <button
              type="button"
              className={centerView === "transfers" ? "is-active" : ""}
              aria-pressed={centerView === "transfers"}
              onClick={() => onChangeView("transfers")}
              title={
                zh
                  ? `${pendingCount} 个传输等待开始`
                  : `${pendingCount} transfers pending`
              }
            >
              {zh ? "传输" : "Transfers"}
              {transferCount > 0 && <span>{transferCount}</span>}
            </button>
          </nav>
          {centerView === "disks" && (
            <button
              type="button"
              className="disk-tool"
              disabled={refreshing}
              onClick={() => void refresh()}
              title={zh ? "刷新磁盘" : "Refresh disks"}
              aria-label={zh ? "刷新磁盘" : "Refresh disks"}
            >
              <RefreshCw size={15} className={refreshing ? "disk-spin" : ""} />
            </button>
          )}
        </header>
        {notice && (
          <div className="disk-notice" role="status">
            <TriangleAlert size={14} />
            <span>{notice}</span>
            <button
              type="button"
              className="disk-tool"
              onClick={() => setNotice("")}
              aria-label={zh ? "关闭提示" : "Dismiss message"}
            >
              <X size={14} />
            </button>
          </div>
        )}
        {centerView === "disks" ? (
          <div
            className="disk-center-content disk-grid-surface"
            data-disk-drop-target="unassigned"
          >
            <div className="disk-grid">
              {availableVolumes.map((volume) => {
                const item: DiskItem = {
                  path: volume.mount_point,
                  label: volume.name || volume.mount_point,
                  role: "unassigned",
                  volume,
                };
                return (
                  <div
                    className={`disk-tile ${selectedPath === normalized(item.path) ? "is-selected" : ""}`}
                    key={item.path}
                    {...diskEvents(item)}
                  >
                    {renderIcon(item)}
                    <span
                      className="disk-name"
                      title={`${item.label} · ${item.path}`}
                    >
                      {item.label}
                    </span>
                    <p className="disk-detail">
                      {volume.cloud_provider && volume.total_bytes === 0
                        ? zh ? "容量未知" : "Capacity unknown"
                        : formatBytes(volume.total_bytes)}
                    </p>
                  </div>
                );
              })}
            </div>
            {hiddenDisks.length > 0 && <div className="disk-hidden-bar">
              <button type="button" onClick={() => setHiddenDisks([])}>
                {zh ? `显示隐藏的磁盘 (${hiddenDisks.length})` : `Show hidden disks (${hiddenDisks.length})`}
              </button>
            </div>}
            {availableVolumes.length === 0 && (
              <div className="disk-center-empty">
                <p>
                  {volumes.some((volume) => hiddenDisks.includes(hiddenVolumeKey(volume)))
                    ? zh ? "磁盘已分配或隐藏" : "Disks are assigned or hidden"
                    : volumes.length
                    ? zh
                      ? "所有磁盘均已分配"
                      : "All disks are assigned"
                    : zh
                      ? "未发现存储设备"
                      : "No storage devices found"}
                </p>
                <span>
                  {volumes.length
                    ? zh
                      ? "拖回此处可移除选择，或从两侧选择其他文件夹。"
                      : "Drop a selected disk here to unassign it, or browse for another folder."
                    : zh
                      ? "连接磁盘后刷新，或从两侧选择文件夹。"
                      : "Connect a disk and refresh, or choose folders from either side."}
                </span>
              </div>
            )}
          </div>
        ) : (
          <div className={`disk-center-content disk-content-${centerView}`}>
            {centerContent}
          </div>
        )}
        {footer && <footer className="disk-center-footer">{footer}</footer>}
      </section>

      <section
        className="disk-side disk-destinations"
        aria-label={zh ? "备份目标" : "Destinations"}
      >
        <header className="disk-side-heading">
          <h2>
            {zh ? "备份目标" : "Destinations"}
            {destinations.length > 0 && <span>{destinations.length}</span>}
          </h2>
        </header>
        <div className="disk-side-list">
          {renderAddTile("destination")}
          {destinations.map((destination) => {
            const volume = containingVolume(volumes, destination.base_path);
            const item: DiskItem = {
              path: destination.base_path,
              label: destination.label || nameOf(destination.base_path),
              role: "destination",
              volume,
            };
            const targetsOnVolume = volume
              ? destinationCountsByVolume.get(normalized(volume.mount_point)) ||
                1
              : 1;
            const requiredBytes = sourceBytes * targetsOnVolume;
            const capacityUnknown = !!volume?.cloud_provider && volume.total_bytes === 0;
            const lowSpace = !!volume && !capacityUnknown && volume.available_bytes < requiredBytes;
            const spaceWarning = targetsOnVolume > 1
              ? zh
                ? `同卷 ${targetsOnVolume} 个目标共需 ${formatBytes(requiredBytes)}`
                : `${targetsOnVolume} targets on this disk need ${formatBytes(requiredBytes)}`
              : zh
                ? `至少需要 ${formatBytes(requiredBytes)}`
                : `Needs at least ${formatBytes(requiredBytes)}`;
            return (
              <div
                className={`disk-tile disk-assigned ${selectedPath === normalized(item.path) ? "is-selected" : ""} ${lowSpace || volume?.is_read_only ? "has-warning" : ""}`}
                key={item.path}
                {...diskEvents(item)}
              >
                {renderIcon(item)}
                <span
                  className="disk-name"
                  title={`${item.label} · ${item.path}`}
                >
                  {item.label}
                </span>
                <p
                  className={`disk-detail ${lowSpace || volume?.is_read_only ? "disk-warning" : ""}`}
                  title={volume?.is_read_only
                    ? zh ? "只读设备，无法写入" : "Read-only device; cannot write"
                    : lowSpace ? spaceWarning : undefined}
                >
                  {(lowSpace || volume?.is_read_only) && <TriangleAlert size={12} />}
                  {volume && !capacityUnknown
                    ? `${formatBytes(volume.available_bytes)} ${zh ? "可用" : "free"}`
                    : zh ? "容量未知" : "Capacity unknown"}
                </p>
                {cascadeSourceFor(item.path) && <p className="disk-cascade-note" title={cascadeSourceFor(item.path)}>
                  {zh ? "级联自 " : "Via "}{destinations.find((candidate) => normalized(candidate.base_path) === normalized(cascadeSourceFor(item.path) || ""))?.label || nameOf(cascadeSourceFor(item.path) || "")}
                </p>}
              </div>
            );
          })}
        </div>
        {destinations.length > 0 && (
          <footer className="disk-side-summary">
            <span>{destinations.length} {zh ? "个目标" : "destinations"}</span>
            <span>{Object.keys(cascadeLinks).length ? zh ? "含级联备份" : "Includes cascading" : zh ? "并行写入" : "Parallel write"}</span>
          </footer>
        )}
      </section>

      {dragging &&
        !interactionDisabled &&
        createPortal(
          <div
            ref={dragPreviewRef}
            className="disk-drag-preview"
            aria-hidden="true"
            style={{
              width: dragging.width,
              transform: `translate3d(${dragPositionRef.current.x}px, ${dragPositionRef.current.y}px, 0)`,
            }}
          >
            <DiskIcon
              size={dragging.iconSize}
              kind={storageItemKind(dragging.path, dragging.volume?.mount_point)}
              systemOs={dragging.volume?.system_os}
              cloudProvider={dragging.volume?.cloud_provider}
              zh={zh}
            />
            <span className="disk-drag-label">{dragging.label}</span>
          </div>,
          document.body,
        )}
      {menu && !interactionDisabled && <DiskContextMenu
        zh={zh} x={menu.x} y={menu.y} label={menu.item.label} path={menu.item.path}
        role={menu.item.role} readOnly={!!menu.item.volume?.is_read_only}
        canRename={!!menu.item.volume && !menu.item.volume.is_read_only && !menu.item.volume.cloud_provider &&
          !menu.item.volume.system_os && normalized(menu.item.path) === normalized(menu.item.volume.mount_point)}
        canEject={!!menu.item.volume?.is_removable && !menu.item.volume.system_os && !menu.item.volume.cloud_provider}
        busy={protectedDiskBusy} cascadeSources={cascadeCandidates(menu.item)}
        isCascaded={!!cascadeSourceFor(menu.item.path)}
        onClose={() => setMenu(null)}
        onAction={(action, path) => void handleDiskAction(menu.item, action, path)}
      />}
      {dialog && <DiskActionDialog key={`${dialog.kind}:${dialog.path}`} state={dialog} zh={zh}
        onClose={() => { if (!dialog.busy) setDialog(null); }}
        onSubmit={(value) => void submitDiskDialog(value)}
      >{dialog.kind === "source-info" && renderSourceDetails(dialog.path)}</DiskActionDialog>}
    </div>
  );
}

function SourceNameEditor({
  label,
  zh,
  onSave,
  onClose,
}: {
  label: string;
  zh: boolean;
  onSave: (label: string) => void;
  onClose: () => void;
}) {
  const [value, setValue] = useState(label);
  const inputRef = useRef<HTMLInputElement>(null);
  const cancelled = useRef(false);
  useEffect(() => {
    inputRef.current?.focus();
    inputRef.current?.select();
  }, []);
  return (
    <input
      ref={inputRef}
      className="disk-label-input"
      value={value}
      aria-label={zh ? "素材标签" : "Source label"}
      onChange={(event) => setValue(event.target.value)}
      onBlur={() => {
        if (!cancelled.current && value.trim() !== label)
          onSave(value.trim());
        onClose();
      }}
      onKeyDown={(event) => {
        event.stopPropagation();
        if (event.key === "Enter") {
          event.preventDefault();
          event.currentTarget.blur();
        }
        if (event.key === "Escape") {
          event.preventDefault();
          cancelled.current = true;
          onClose();
        }
      }}
    />
  );
}
