"use client";
/**
 * The form behind every change to a company. It stays open with what was typed
 * when the change is refused, and a click outside does not close it.
 */
import { useState, type FormEvent, type ReactNode } from "react";
import { useTranslations } from "next-intl";
import { Dialog, button, field, focusRefusal } from "@/components/dialog";
import { dismissal } from "@/lib/platform/view";

export function ReasonDialog({
  title, hint, reasonNote, submitLabel, danger, valid = true, onSubmit, onClose, children,
}: {
  title: string;
  hint?: string;
  /** Who reads the reason. Absent when the change takes none. */
  reasonNote?: string;
  submitLabel: string;
  danger?: boolean;
  /** Whether the fields in `children` can be sent. */
  valid?: boolean;
  /** Throws with a sentence to show when it is refused. */
  onSubmit: (reason: string) => Promise<void>;
  onClose: () => void;
  children?: ReactNode;
}) {
  const t = useTranslations("platform");
  const [reason, setReason] = useState("");
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const length = reason.trim().length;
  const ready = valid && (!reasonNote || (length >= 3 && length <= 500));

  async function submit(e: FormEvent) {
    e.preventDefault();
    if (busy || !ready) return;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(reason.trim());
    } catch (err) {
      setError(err instanceof Error ? err.message : t("errors.general"));
      setBusy(false);
    }
  }

  return (
    <Dialog title={title} onClose={dismissal(busy, onClose)} closeLabel={t("close")}>
      <form onSubmit={(e) => void submit(e)} className="space-y-3 text-sm text-white/70">
        {hint && <p>{hint}</p>}
        {children}
        {reasonNote && (
          <div>
            <label className="block text-xs font-medium text-white/60">
              {t("actions.reason")}
              <textarea
                className={`${field} py-2`}
                rows={4}
                maxLength={500}
                required
                value={reason}
                onChange={(e) => setReason(e.target.value)}
              />
            </label>
            <p className="mt-1 text-xs text-white/50">{reasonNote} {t("actions.reasonLength")}</p>
          </div>
        )}
        {error && <p role="alert" tabIndex={-1} ref={focusRefusal} className="text-red-signal focus:outline-none">{error}</p>}
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={button.plain} disabled={busy} onClick={onClose}>{t("cancel")}</button>
          <button type="submit" className={danger ? button.danger : button.primary} disabled={busy || !ready}>
            {busy ? t("working") : submitLabel}
          </button>
        </div>
      </form>
    </Dialog>
  );
}
