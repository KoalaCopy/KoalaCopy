import { useEffect, useState } from "react";
import { getCurrentWindow } from "@tauri-apps/api/window";
import { Settings2 } from "lucide-react";
import { isTauriRuntime } from "../lib/api";
import "./navigation.css";
interface Props {
  zh: boolean;
  onOpenSettings: () => void;
}

// Match the visible contours, not just the SVG viewport: library glyphs have
// different internal padding. Keep the restore state in the same 10px footprint.
const WINDOW_CONTROL_PATHS = {
  minimize: "M2.5 7.5h9",
  maximize: "M2.5 2.5h9v9h-9z",
  restore: "M4.5 4.5v-2h7v7h-2M2.5 4.5h7v7h-7z",
  close: "M2.5 2.5l9 9m0-9-9 9",
};

function WindowControlIcon({ icon }: { icon: keyof typeof WINDOW_CONTROL_PATHS }) {
  return (
    <svg
      width={14}
      height={14}
      viewBox="0 0 14 14"
      fill="none"
      stroke="currentColor"
      strokeWidth={1}
      strokeLinecap="round"
      strokeLinejoin="round"
      aria-hidden="true"
      focusable="false"
    >
      <path d={WINDOW_CONTROL_PATHS[icon]} />
    </svg>
  );
}

export function HeaderBar({
  zh,
  onOpenSettings,
}: Props) {
  const native = isTauriRuntime();
  const [maximized, setMaximized] = useState(false);
  useEffect(() => {
    if (!native) return;
    const win = getCurrentWindow();
    let disposed = false;
    let unlisten: (() => void) | undefined;
    void win.isMaximized().then((v) => {
      if (!disposed) setMaximized(v);
    });
    void win
      .onResized(async () => {
        const v = await win.isMaximized();
        if (!disposed) setMaximized(v);
      })
      .then((fn) => {
        if (disposed) fn();
        else unlisten = fn;
      });
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [native]);
  const drag = (e: React.MouseEvent<HTMLElement>) => {
    if (
      !native ||
      e.button !== 0 ||
      (e.target as HTMLElement).closest("button")
    )
      return;
    if (e.detail === 2) void getCurrentWindow().toggleMaximize();
    else void getCurrentWindow().startDragging();
  };
  return (
    <header
      className="native-titlebar"
      onMouseDown={drag}
      data-tauri-drag-region
    >
      <div className="native-titlebar-tools">
        <div className="native-brand">
          <img
            className="native-brand-icon"
            src="/logo.png"
            width={22}
            height={22}
            alt=""
            aria-hidden="true"
            draggable={false}
          />
          <span>{zh ? "考拉拷卡 KoalaCopy" : "KoalaCopy"}</span>
        </div>
        <button
          type="button"
          className="titlebar-icon"
          aria-label={zh ? "偏好设置" : "Preferences"}
          title={zh ? "偏好设置 · Ctrl+," : "Preferences · Ctrl+,"}
          data-preferences-trigger
          onClick={onOpenSettings}
        >
          <Settings2 size={14} />
        </button>
      </div>
      <div className="native-titlebar-actions">
        {native && (
          <div className="native-window-controls">
            <button
              type="button"
              className="titlebar-icon"
              aria-label={zh ? "最小化" : "Minimize"}
              onClick={() => void getCurrentWindow().minimize()}
            >
              <WindowControlIcon icon="minimize" />
            </button>
            <button
              type="button"
              className="titlebar-icon"
              aria-label={
                maximized
                  ? zh
                    ? "还原窗口"
                    : "Restore window"
                  : zh
                    ? "最大化"
                    : "Maximize"
              }
              onClick={() => void getCurrentWindow().toggleMaximize()}
            >
              <WindowControlIcon icon={maximized ? "restore" : "maximize"} />
            </button>
            <button
              type="button"
              className="titlebar-icon"
              aria-label={zh ? "关闭窗口" : "Close window"}
              onClick={() => void getCurrentWindow().close()}
            >
              <WindowControlIcon icon="close" />
            </button>
          </div>
        )}
      </div>
    </header>
  );
}
