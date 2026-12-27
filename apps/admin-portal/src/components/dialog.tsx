"use client";
/** A dialog that keeps focus, and a yes-or-no question built on it. */
import { useId, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";

const base =
  "inline-flex min-h-11 items-center justify-center gap-2 rounded-lg border px-4 text-sm font-medium transition-all " +
  "focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon disabled:cursor-not-allowed disabled:opacity-50";

export const button = {
  primary: cn(base, "border-cyan-neon/40 bg-cyan-neon/10 text-cyan-neon hover:bg-cyan-neon/20"),
  plain: cn(base, "border-glass-border bg-glass-100 text-white/70 hover:text-white"),
  danger: cn(base, "border-red-signal/40 bg-red-surface text-red-signal hover:bg-red-signal/20"),
};

export const field =
  "mt-1 min-h-11 w-full rounded-lg border border-glass-border bg-canvas-100 px-3 text-sm text-white " +
  "placeholder:text-white/30 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon";

/** The button is disabled while sending and loses the focus; the refusal takes it. */
export const focusRefusal = (node: HTMLElement | null) => node?.focus();

export function Dialog({
  title, onClose, closeLabel = "Close", children,
}: {
  title: ReactNode;
  onClose: () => void;
  closeLabel?: string;
  children: ReactNode;
}) {
  const ref = useDialogA11y<HTMLDivElement>(true, onClose);
  const id = useId();
  return createPortal(
    <div className="fixed inset-0 z-[60] flex items-end justify-center bg-black/70 backdrop-blur-sm sm:items-center sm:p-4">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={id}
        tabIndex={-1}
        className="max-h-[92vh] w-full overflow-y-auto rounded-t-2xl border border-glass-border bg-canvas-100 p-5 sm:max-w-md sm:rounded-2xl"
      >
        <div className="mb-4 flex items-start justify-between gap-3">
          <h2 id={id} className="min-w-0 break-words font-heading text-lg font-semibold text-white">{title}</h2>
          <button type="button" onClick={onClose} aria-label={closeLabel} className="-m-2 flex h-11 w-11 shrink-0 items-center justify-center rounded-md text-white/50 hover:text-white focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon">
            <X size={16} aria-hidden />
          </button>
        </div>
        {children}
      </div>
    </div>,
    document.body,
  );
}

export function ConfirmDialog({
  title, body, confirmLabel, danger, onConfirm, onClose,
  backLabel = "Back", workingLabel = "Working…", closeLabel,
}: {
  title: string;
  body: ReactNode;
  confirmLabel: string;
  danger?: boolean;
  /** Throws with a sentence to show when it is refused. */
  onConfirm: () => Promise<void>;
  onClose: () => void;
  backLabel?: string;
  workingLabel?: string;
  closeLabel?: string;
}) {
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);

  async function confirm() {
    setBusy(true);
    setError(null);
    try {
      await onConfirm();
    } catch (e) {
      setError(e instanceof Error ? e.message : "Something went wrong. Try again.");
      setBusy(false);
    }
  }

  return (
    <Dialog title={title} onClose={onClose} closeLabel={closeLabel}>
      <div className="space-y-4 text-sm text-white/70">
        <p className="break-words">{body}</p>
        {error && <p role="alert" tabIndex={-1} ref={focusRefusal} className="text-red-signal focus:outline-none">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={button.plain} onClick={onClose}>{backLabel}</button>
          <button type="button" className={danger ? button.danger : button.primary} disabled={busy} onClick={() => void confirm()}>
            {busy ? workingLabel : confirmLabel}
          </button>
        </div>
      </div>
    </Dialog>
  );
}
