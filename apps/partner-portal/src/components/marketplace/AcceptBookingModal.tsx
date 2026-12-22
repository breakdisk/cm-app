"use client";

/**
 * Accept Booking Modal — carrier answers a truck booking by choosing who drives
 * it: one of its own drivers (dispatched to the driver app) or an outside driver
 * who is not on the app (the portal then records pickup and delivery by hand).
 * The same modal changes the driver of an accepted, not-yet-dispatched booking.
 */

import { useEffect, useRef, useState } from "react";
import { motion, AnimatePresence } from "framer-motion";
import { X, Check, Loader2, UserRound } from "lucide-react";
import { cn } from "@/lib/design-system/cn";
import { fetchCarrierDrivers, type CarrierDriver } from "@/lib/api/marketplace";

export interface AcceptModalBooking {
  id:            string;
  awb:           string;
  pickup_label:  string;
  dropoff_label: string;
}

interface Props {
  open:             boolean;
  onClose:          () => void;
  booking:          AcceptModalBooking | null;
  /** "accept" answers a pending booking; "change" swaps the driver on an accepted one. */
  mode:             "accept" | "change";
  currentDriverId?: string | null;
  /** Throws an Error with a readable message on refusal; the modal shows it. */
  onSubmit:         (driverId: string | null) => Promise<void>;
}

const OUTSIDE = "__outside__";

export function AcceptBookingModal({ open, onClose, booking, mode, currentDriverId, onSubmit }: Props) {
  const [drivers, setDrivers]     = useState<CarrierDriver[]>([]);
  const [loadError, setLoadError] = useState<string | null>(null);
  const [choice, setChoice]       = useState<string>(OUTSIDE);
  const [busy, setBusy]           = useState(false);
  const inFlight                  = useRef(false);
  const dialogRef                 = useRef<HTMLDivElement>(null);
  const triggerRef                = useRef<HTMLElement | null>(null);
  const [error, setError]         = useState<string | null>(null);

  useEffect(() => {
    if (!open) return;
    let cancelled = false;
    setError(null);
    setLoadError(null);
    setChoice(currentDriverId ?? OUTSIDE);
    fetchCarrierDrivers()
      .then((d) => { if (!cancelled) setDrivers(d); })
      .catch((e: unknown) => {
        if (!cancelled) setLoadError(e instanceof Error ? e.message : "Could not load your drivers.");
      });
    return () => { cancelled = true; };
  }, [open, currentDriverId]);

  // Focus moves into the dialog on open and back to the trigger on close; Escape closes unless saving.
  useEffect(() => {
    if (!open) return;
    triggerRef.current = document.activeElement as HTMLElement | null;
    const t = window.setTimeout(() => document.getElementById("booking-driver")?.focus(), 0);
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

  async function handleSubmit() {
    if (inFlight.current) return;
    inFlight.current = true;
    setBusy(true);
    setError(null);
    try {
      await onSubmit(choice === OUTSIDE ? null : choice);
    } catch (e) {
      setError(e instanceof Error ? e.message : "Could not save the driver.");
    } finally {
      inFlight.current = false;
      setBusy(false);
    }
  }

  const title = mode === "accept" ? "Accept Booking" : "Change Driver";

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
            aria-labelledby="accept-booking-title"
            onClick={(e) => e.stopPropagation()}
            className="max-h-[92vh] w-full max-w-md overflow-y-auto rounded-2xl border border-glass-border bg-canvas-100/95 shadow-2xl"
          >
            <div className="flex items-center justify-between gap-2 border-b border-glass-border px-4 py-3.5 sm:px-5">
              <div className="flex min-w-0 items-center gap-2">
                <div className="flex h-8 w-8 shrink-0 items-center justify-center rounded-lg border border-green-signal/30 bg-green-surface">
                  <UserRound className="h-4 w-4 text-green-signal" />
                </div>
                <div className="min-w-0">
                  <p id="accept-booking-title" className="font-heading text-sm font-semibold text-white">{title}</p>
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
                <label
                  htmlFor="booking-driver"
                  className="mb-1 block font-mono text-2xs uppercase tracking-wider text-white/50"
                >
                  Driver
                </label>
                <select
                  id="booking-driver"
                  value={choice}
                  onChange={(e) => setChoice(e.target.value)}
                  className="w-full rounded-lg border border-glass-border bg-canvas px-3 py-2 text-sm text-white focus:border-green-signal/50 focus:outline-none"
                >
                  <option value={OUTSIDE}>Outside driver (not on the app)</option>
                  {drivers.map((d) => (
                    <option key={d.id} value={d.id}>
                      {d.name}{d.compliance_status !== "compliant" ? ` (${d.compliance_status.replace(/_/g, " ")})` : ""}
                    </option>
                  ))}
                </select>
              </div>
              <p className="text-2xs text-white/40">
                {choice === OUTSIDE
                  ? "You will record pickup and delivery yourself from this page."
                  : "The job goes to this driver's app. Pickup and delivery are completed there."}
              </p>
              {loadError && (
                <p className="break-words text-2xs text-amber-400">
                  {loadError} You can still accept with an outside driver.
                </p>
              )}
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
                disabled={busy}
                className={cn(
                  "flex items-center gap-1.5 rounded-md border border-green-signal/40 bg-green-surface px-3 py-1.5 font-mono text-xs text-green-signal transition-all",
                  "hover:shadow-[0_0_10px_rgba(0,255,136,0.45)] disabled:cursor-not-allowed disabled:opacity-50",
                )}
              >
                {busy ? <Loader2 className="h-3 w-3 animate-spin" /> : <Check className="h-3 w-3" />}
                {busy ? "Saving…" : mode === "accept" ? "Accept Booking" : "Save Driver"}
              </button>
            </div>
          </motion.div>
        </motion.div>
      )}
    </AnimatePresence>
  );
}
