"use client";

/**
 * Deliver Modal — carrier marks an outside-driver booking delivered. Only for
 * bookings with no driver on the app; app drivers complete delivery themselves.
 * Moves the booking from `in_transit` to `delivered` and opens the merchant's
 * dispute window.
 */

import { useEffect, useRef, useState } from "react";
import { motion, AnimatePresence } from "framer-motion";
import { X, PackageCheck, Loader2 } from "lucide-react";
import { cn } from "@/lib/design-system/cn";

export interface DeliverModalBooking {
  id:            string;
  awb:           string;
  pickup_label:  string;
  dropoff_label: string;
}

interface Props {
  open:      boolean;
  onClose:   () => void;
  booking:   DeliverModalBooking | null;
  /** Throws an Error with a readable message on refusal; the modal shows it. */
  onConfirm: (input: { received_by?: string; notes?: string }) => Promise<void>;
}

export function DeliverModal({ open, onClose, booking, onConfirm }: Props) {
  const [receivedBy, setReceivedBy] = useState("");
  const [notes, setNotes]           = useState("");
  const [busy, setBusy]             = useState(false);
  const inFlight                    = useRef(false);
  const dialogRef                   = useRef<HTMLDivElement>(null);
  const triggerRef                  = useRef<HTMLElement | null>(null);
  const [error, setError]           = useState<string | null>(null);

  // Focus moves into the dialog on open and back to the trigger on close; Escape closes unless saving.
  useEffect(() => {
    if (!open) return;
    triggerRef.current = document.activeElement as HTMLElement | null;
    const t = window.setTimeout(() => document.getElementById("deliver-received-by")?.focus(), 0);
    function onKey(e: KeyboardEvent) {
      if (e.key === "Escape" && !inFlight.current) onClose();
    }
    document.addEventListener("keydown", onKey);
    return () => {
      window.clearTimeout(t);
      document.removeEventListener("keydown", onKey);
      triggerRef.current?.focus?.();
    };
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [open]);

  async function handleConfirm() {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      const input: { received_by?: string; notes?: string } = {};
      if (receivedBy.trim()) input.received_by = receivedBy.trim();
      if (notes.trim())      input.notes = notes.trim();
      await onConfirm(input);
      setReceivedBy("");
      setNotes("");
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not mark the booking delivered.");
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
            ref={dialogRef}
            role="dialog"
            aria-modal="true"
            aria-labelledby="deliver-booking-title"
            onClick={(e) => e.stopPropagation()}
            className="max-h-[92vh] w-full max-w-md overflow-y-auto rounded-2xl border border-glass-border bg-canvas-100/95 shadow-2xl"
          >
            <div className="flex items-center justify-between gap-2 border-b border-glass-border px-4 py-3.5 sm:px-5">
              <div className="flex min-w-0 items-center gap-2">
                <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-green-signal/30 bg-green-surface">
                  <PackageCheck className="h-4 w-4 text-green-signal" />
                </div>
                <div className="min-w-0">
                  <p id="deliver-booking-title" className="font-heading text-sm font-semibold text-white">Mark Delivered</p>
                  <p className="truncate font-mono text-2xs text-white/40">{booking.awb}</p>
                </div>
              </div>
              <button
                onClick={onClose}
                disabled={busy}
                aria-label="Close"
                className="rounded-md p-1 text-white/40 transition-colors hover:bg-glass-100 hover:text-white disabled:opacity-50"
                title="Close"
              >
                <X className="h-4 w-4" />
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
                <label htmlFor="deliver-received-by" className="mb-1 block font-mono text-2xs uppercase tracking-wider text-white/50">
                  Received by (optional)
                </label>
                <input
                  id="deliver-received-by"
                  value={receivedBy}
                  onChange={(e) => setReceivedBy(e.target.value)}
                  maxLength={200}
                  placeholder="Name of the person who received the cargo"
                  className="w-full rounded-lg border border-glass-border bg-canvas px-3 py-2 text-sm text-white placeholder-white/25 focus:border-green-signal/50 focus:outline-none"
                />
              </div>
              <div>
                <label htmlFor="deliver-notes" className="mb-1 block font-mono text-2xs uppercase tracking-wider text-white/50">
                  Delivery notes (optional)
                </label>
                <textarea
                  id="deliver-notes"
                  value={notes}
                  onChange={(e) => setNotes(e.target.value)}
                  maxLength={1000}
                  rows={2}
                  placeholder="Condition, seal #, anything the merchant should know…"
                  className="w-full resize-none rounded-lg border border-glass-border bg-canvas px-3 py-2 text-sm text-white placeholder-white/25 focus:border-green-signal/50 focus:outline-none"
                />
              </div>
              <p className="text-2xs text-white/40">
                Confirming marks the booking <span className="font-mono text-cyan-neon">delivered</span> and
                opens the merchant&apos;s window to raise a dispute.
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
                onClick={handleConfirm}
                disabled={busy}
                className={cn(
                  "flex items-center gap-1.5 rounded-md border border-green-signal/40 bg-green-surface px-3 py-1.5 font-mono text-xs text-green-signal transition-all",
                  "hover:shadow-[0_0_10px_rgba(0,255,136,0.45)] disabled:cursor-not-allowed disabled:opacity-50",
                )}
              >
                {busy ? <Loader2 className="h-3 w-3 animate-spin" /> : <PackageCheck className="h-3 w-3" />}
                {busy ? "Saving…" : "Confirm Delivery"}
              </button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
