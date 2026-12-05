import { useEffect, useRef, type ReactNode } from "react";
import { X } from "lucide-react";
export function PreferencesDialog({
  title,
  children,
  onClose,
  closeLabel,
}: {
  title: string;
  children: ReactNode;
  onClose: () => void;
  closeLabel: string;
}) {
  const ref = useRef<HTMLDivElement>(null);
  const onCloseRef = useRef(onClose);
  onCloseRef.current = onClose;
  useEffect(() => {
    const previous = document.activeElement as HTMLElement | null;
    const restoreTarget =
      previous && previous !== document.body
        ? previous
        : document.querySelector<HTMLElement>("[data-preferences-trigger]");
    ref.current?.querySelector<HTMLButtonElement>("button")?.focus();
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape") {
        e.preventDefault();
        e.stopPropagation();
        onCloseRef.current();
      }
      if (e.key !== "Tab") return;
      const focusable = Array.from(
        ref.current?.querySelectorAll<HTMLElement>(
          'button:not(:disabled),input:not(:disabled),select:not(:disabled),[tabindex="0"]',
        ) || [],
      ).filter((el) => el.getClientRects().length > 0);
      const first = focusable[0],
        last = focusable.at(-1);
      if (e.shiftKey && document.activeElement === first) {
        e.preventDefault();
        last?.focus();
      } else if (!e.shiftKey && document.activeElement === last) {
        e.preventDefault();
        first?.focus();
      }
    }
    document.addEventListener("keydown", onKey, true);
    return () => {
      document.removeEventListener("keydown", onKey, true);
      requestAnimationFrame(() => {
        if (document.activeElement === document.body) {
          const target = restoreTarget?.isConnected
            ? restoreTarget
            : document.querySelector<HTMLElement>("[data-preferences-trigger]");
          target?.focus();
        }
      });
    };
  }, []);
  return (
    <div
      className="preferences-scrim"
      onMouseDown={(e) => {
        if (e.target === e.currentTarget) onClose();
      }}
    >
      <div
        className="preferences-dialog"
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby="preferences-title"
      >
        <header className="preferences-titlebar">
          <h1 id="preferences-title">{title}</h1>
          <button
            type="button"
            className="icon-button"
            onClick={onClose}
            aria-label={closeLabel}
          >
            <X size={16} />
          </button>
        </header>
        {children}
      </div>
    </div>
  );
}
