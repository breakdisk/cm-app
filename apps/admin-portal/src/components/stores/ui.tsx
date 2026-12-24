"use client";
/** Small shared pieces of the store screens. */
import { useCallback, useEffect, useId, useMemo, useRef, useState, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { useLocale, useTranslations } from "next-intl";
import { AlertTriangle, CheckCircle2, CircleDashed, Clock, Info, Loader2, X, XCircle } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";
import { singleFlight } from "@/lib/stores/guard";
import { asFailure, requestErrorKey } from "@/lib/stores/refusals";

const focusRing = "focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon";
const buttonBase = cn(
  "inline-flex min-h-[44px] items-center justify-center gap-2 rounded-lg border px-4 text-sm font-medium transition-all",
  "disabled:cursor-not-allowed disabled:opacity-50",
  focusRing,
);

export const btn = {
  primary: cn(buttonBase, "border-cyan-neon/40 bg-cyan-neon/10 text-cyan-neon hover:bg-cyan-neon/20"),
  secondary: cn(buttonBase, "border-glass-border bg-glass-100 text-white/70 hover:text-white"),
  danger: cn(buttonBase, "border-red-signal/40 bg-red-surface text-red-signal hover:bg-red-signal/20"),
};

export const inputCls = cn(
  "mt-1 min-h-[44px] w-full rounded-lg border border-glass-border bg-canvas-100 px-3 text-base text-white sm:text-sm",
  "placeholder:text-white/30",
  focusRing,
);

export function Field({ label, hint, children, className }: { label: string; hint?: string; children: ReactNode; className?: string }) {
  return (
    <label className={cn("block text-xs font-medium text-white/60", className)}>
      {label}
      {children}
      {hint && <span className="mt-1 block text-2xs font-normal text-white/40">{hint}</span>}
    </label>
  );
}

export function Panel({ title, action, children }: { title: string; action?: ReactNode; children: ReactNode }) {
  const id = useId();
  return (
    <section aria-labelledby={id} className="glass-sm min-w-0 rounded-2xl p-4 sm:p-5">
      <div className="mb-4 flex flex-wrap items-center justify-between gap-2">
        <h2 id={id} className="font-heading text-base font-semibold text-white">{title}</h2>
        {action}
      </div>
      {children}
    </section>
  );
}

export type Tone = "good" | "waiting" | "warn" | "bad" | "quiet";

const TONES: Record<Tone, { cls: string; Icon: typeof Info }> = {
  good: { cls: "border-green-signal/30 text-green-signal", Icon: CheckCircle2 },
  waiting: { cls: "border-cyan-neon/30 text-cyan-neon", Icon: Clock },
  warn: { cls: "border-amber-signal/30 text-amber-signal", Icon: AlertTriangle },
  bad: { cls: "border-red-signal/30 text-red-signal", Icon: XCircle },
  quiet: { cls: "border-glass-border text-white/50", Icon: CircleDashed },
};

/** State is always a word and an icon, never colour alone. */
export function StateTag({ tone, children }: { tone: Tone; children: ReactNode }) {
  const { cls, Icon } = TONES[tone];
  return (
    <span className={cn("inline-flex items-center gap-1.5 whitespace-nowrap rounded-full border px-2.5 py-0.5 text-xs", cls)}>
      <Icon size={12} aria-hidden />
      {children}
    </span>
  );
}

/** A failed request in plain words, with the server's own wording under it. */
export function ErrorNote({ failure, messageKey }: { failure: unknown; messageKey?: string }) {
  const t = useTranslations("stores");
  if (!failure) return null;
  const { message, status } = asFailure(failure);
  return (
    <div role="alert" className="rounded-lg border border-red-signal/30 bg-red-surface p-3 text-sm text-red-signal">
      <p>{t(messageKey ?? requestErrorKey(failure))}</p>
      {status !== undefined && message && <p className="mt-1 break-words text-xs text-white/50" dir="ltr">{message}</p>}
    </div>
  );
}

/** Runs one submission at a time, so a double click sends once. */
export function useSubmit<A extends unknown[]>(action: (...args: A) => Promise<void>) {
  const [busy, setBusy] = useState(false);
  const [failure, setFailure] = useState<unknown>(null);
  const latest = useRef(action);
  latest.current = action;
  const run = useMemo(
    () =>
      singleFlight(async (...args: A) => {
        setBusy(true);
        setFailure(null);
        try {
          await latest.current(...args);
        } catch (e) {
          setFailure(e);
        } finally {
          setBusy(false);
        }
      }),
    [],
  );
  return { run, busy, failure };
}

/** Loads on mount and when `key` changes. A late answer for an old key is dropped. */
export function useLoad<T>(load: () => Promise<T>, key: string) {
  const [state, setState] = useState<{ data?: T; failure?: unknown; loading: boolean }>({ loading: true });
  const latest = useRef(load);
  latest.current = load;
  const turn = useRef(0);
  const reload = useCallback(async () => {
    const mine = ++turn.current;
    setState((s) => ({ ...s, loading: true, failure: undefined }));
    try {
      const data = await latest.current();
      if (mine === turn.current) setState({ data, loading: false });
    } catch (failure) {
      if (mine === turn.current) setState((s) => ({ ...s, failure, loading: false }));
    }
  }, []);
  useEffect(() => {
    void reload();
  }, [key, reload]);
  return { ...state, reload };
}

export function Loading() {
  const t = useTranslations("common");
  return (
    <p role="status" className="flex items-center gap-2 py-4 text-sm text-white/40">
      <Loader2 size={14} className="animate-spin" aria-hidden />
      {t("loading")}
    </p>
  );
}

export function LoadFailure({ failure, onRetry }: { failure: unknown; onRetry: () => void }) {
  const t = useTranslations("common");
  return (
    <div className="space-y-2">
      <ErrorNote failure={failure} />
      <button type="button" className={btn.secondary} onClick={onRetry}>{t("retry")}</button>
    </div>
  );
}

export function Empty({ children }: { children: ReactNode }) {
  return <p className="py-4 text-sm text-white/40">{children}</p>;
}

/** A dialog on the body, with focus trapped and Escape to close. */
export function Modal({ title, onClose, children }: { title: string; onClose: () => void; children: ReactNode }) {
  const t = useTranslations("stores");
  const ref = useDialogA11y<HTMLDivElement>(true, onClose);
  const id = useId();
  return createPortal(
    <div className="fixed inset-0 z-[60] flex items-end justify-center bg-black/70 p-0 backdrop-blur-sm sm:items-center sm:p-4">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={id}
        tabIndex={-1}
        className="max-h-[92vh] w-full overflow-y-auto rounded-t-2xl border border-glass-border bg-canvas-100 p-5 sm:max-w-md sm:rounded-2xl"
      >
        <div className="mb-4 flex items-start justify-between gap-3">
          <h2 id={id} className="font-heading text-lg font-semibold text-white">{title}</h2>
          <button type="button" onClick={onClose} aria-label={t("close")} className={cn("rounded-md p-2 text-white/50 hover:text-white", focusRing)}>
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
  title, body, confirmLabel, danger, errorKey, onConfirm, onClose,
}: {
  title: string;
  body: ReactNode;
  confirmLabel: string;
  danger?: boolean;
  /** The message key for a refusal, when the general one would mislead. */
  errorKey?: (failure: unknown) => string;
  onConfirm: () => Promise<void>;
  onClose: () => void;
}) {
  const t = useTranslations("stores");
  const { run, busy, failure } = useSubmit(async () => {
    await onConfirm();
    onClose();
  });
  return (
    <Modal title={title} onClose={onClose}>
      <div className="space-y-4 text-sm text-white/70">
        {body}
        <ErrorNote failure={failure} messageKey={failure && errorKey ? errorKey(failure) : undefined} />
        <div className="flex flex-col-reverse gap-2 sm:flex-row sm:justify-end">
          <button type="button" className={btn.secondary} onClick={onClose}>{t("back")}</button>
          <button type="button" className={danger ? btn.danger : btn.primary} disabled={busy} onClick={() => void run()}>
            {busy && <Loader2 size={14} className="animate-spin" aria-hidden />}
            {confirmLabel}
          </button>
        </div>
      </div>
    </Modal>
  );
}

export function useDates() {
  const locale = useLocale();
  return useMemo(() => {
    const format = new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" });
    return (iso: string) => format.format(new Date(iso));
  }, [locale]);
}

export const STORE_TONE = {
  applied: "waiting",
  active: "good",
  paused: "warn",
  suspended: "bad",
  offboarded: "quiet",
} as const;
