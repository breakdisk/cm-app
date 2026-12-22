"use client";

/**
 * Dispute Modal — the merchant explains what went wrong with a truck booking.
 * Mobile-first: a bottom sheet at 375 px, a centred dialog from `sm` up.
 */

import { useEffect, useRef, useState } from "react";
import { motion, AnimatePresence } from "framer-motion";
import { X, Loader2, AlertTriangle } from "lucide-react";
import { cn } from "@/lib/design-system/cn";

export const DISPUTE_REASON_MAX = 1000;

export interface DisputeModalBooking {
  id:            string;
  awb:           string;
  pickup_label:  string;
  dropoff_label: string;
}

interface Props {
  open:     boolean;
  onClose:  () => void;
  booking:  DisputeModalBooking | null;
  /** Throws an Error with a readable message on refusal; the modal shows it. */
  onSubmit: (reason: string) => Promise<void>;
}

const TITLE_ID  = "dispute-booking-title";
const REASON_ID = "dispute-reason";

export function DisputeModal({ open, onClose, booking, onSubmit }: Props) {
  const [reason, setReason] = useState("");
  const [busy, setBusy]     = useState(false);
  const [error, setError]   = useState<string | null>(null);
  const inFlight            = useRef(false);
  const triggerRef          = useRef<HTMLElement | null>(null);
  const onCloseRef          = useRef(onClose);
  onCloseRef.current = onClose;

  // Fresh form each time the dialog opens.
  useEffect(() => {
    if (open) { setReason(""); setError(null); }
  }, [open, booking?.id]);

  // Focus into the textarea on open and back to the trigger on close; Escape closes unless submitting.
  useEffect(() => {
    if (!open) return;
    triggerRef.current = document.activeElement as HTMLElement | null;
    const t = window.setTimeout(() => document.getElementById(REASON_ID)?.focus(), 0);
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !inFlight.current) onCloseRef.current();
    }
    document.addEventListener("keydown", onKey);
    return () => {
      window.clearTimeout(t);
      document.removeEventListener("keydown", onKey);
      triggerRef.current?.focus?.();
    };
  }, [open]);

  const trimmed = reason.trim();

  async function handleSubmit() {
    if (inFlight.current || trimmed === "") return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(trimmed);
    } catch (e) {
      setError(e instanceof Error && e.message ? e.message : "Could not raise the dispute.");
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  return (
    <AnimatePresence>
      {open && booking && (
        <motion.div
          initial={{ opacity: 0 }}
          animate={{ opacity: 1 }}
          exit={{ opacity: 0 }}
          onClick={() => { if (!inFlight.current) onClose(); }}
          className="fixed inset-0 z-50 flex items-end justify-center bg-black/70 p-3 backdrop-blur-sm sm:items-center sm:p-4"
        >
          <motion.div
            initial={{ opacity: 0, scale: 0.96, y: 8 }}
            animate={{ opacity: 1, scale: 1,    y: 0 }}
            exit={{    opacity: 0, scale: 0.96, y: 8 }}
            transition={{ duration: 0.18, ease: [0.16, 1, 0.3, 1] }}
            role="dialog"
            aria-modal="true"
            aria-labelledby={TITLE_ID}
            onClick={(e) => e.stopPropagation()}
            className="max-h-[92vh] w-full max-w-md overflow-y-auto rounded-2xl border border-glass-border bg-canvas shadow-2xl"
          >
            <div className="flex items-center justify-between gap-2 border-b border-glass-border px-4 py-3.5 sm:px-5">
              <div className="flex min-w-0 items-center gap-2">
                <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-red-signal/30 bg-red-surface">
                  <AlertTriangle className="h-4 w-4 text-red-signal" aria-hidden="true" />
                </div>
                <div className="min-w-0">
                  <p id={TITLE_ID} className="font-heading text-sm font-semibold text-white">Raise a dispute</p>
                  <p className="truncate font-mono text-2xs text-white/40">{booking.awb}</p>
                </div>
              </div>
              <button
                onClick={onClose}
                disabled={busy}
                aria-label="Close"
                title="Close"
                className="rounded-md p-1 text-white/40 transition-colors hover:bg-glass-100 hover:text-white disabled:opacity-50"
              >
                <X className="h-4 w-4" aria-hidden="true" />
              </button>
            </div>

            <div className="border-b border-glass-border bg-glass-100/40 px-4 py-3 sm:px-5">
              <p className="break-words text-xs text-white/60">
                <span className="text-white/90">{booking.pickup_label}</span>
                <span className="mx-1.5 text-white/30">→</span>
                <span className="text-white/90">{booking.dropoff_label}</span>
              </p>
            </div>

            <div className="space-y-3 px-4 py-4 sm:px-5">
              <div>
                <label
                  htmlFor={REASON_ID}
                  className="mb-1 block font-mono text-2xs uppercase tracking-wider text-white/50"
                >
                  What went wrong?
                </label>
                <textarea
                  id={REASON_ID}
                  value={reason}
                  onChange={(e) => setReason(e.target.value)}
                  maxLength={DISPUTE_REASON_MAX}
                  rows={5}
                  disabled={busy}
                  className="w-full resize-y rounded-lg border border-glass-border bg-canvas px-3 py-2 text-sm text-white placeholder-white/30 focus:border-red-signal/50 focus:outline-none disabled:opacity-60"
                />
                <p aria-live="polite" className="mt-1 text-right font-mono text-2xs text-white/40">
                  {reason.length}/{DISPUTE_REASON_MAX}
                </p>
              </div>
              <p className="text-2xs text-white/40">
                A booking can be disputed once. Our operations team reviews it and settles it as delivered or cancelled.
              </p>
              {error && (
                <p role="alert" className="break-words rounded-md border border-red-signal/40 bg-red-surface px-3 py-2 text-xs text-red-signal">
                  {error}
                </p>
              )}
            </div>

            <div className="flex flex-wrap items-center justify-end gap-2 border-t border-glass-border px-4 py-3 sm:px-5">
              <button
                onClick={onClose}
                disabled={busy}
                className="rounded-md border border-glass-border px-3 py-1.5 font-mono text-xs text-white/70 transition-colors hover:bg-glass-100 disabled:opacity-50"
              >
                Cancel
              </button>
              <button
                onClick={handleSubmit}
                disabled={busy || trimmed === ""}
                className={cn(
                  "flex items-center gap-1.5 rounded-md border border-red-signal/50 bg-red-signal/10 px-3 py-1.5 font-mono text-xs text-red-signal transition-all",
                  "hover:bg-red-signal/20 disabled:cursor-not-allowed disabled:opacity-50",
                )}
              >
                {busy && <Loader2 className="h-3 w-3 animate-spin" aria-hidden="true" />}
                {busy ? "Submitting…" : "Submit dispute"}
              </button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
