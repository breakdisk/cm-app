"use client";
/** The dialog shell and form pieces of the Box Orders screens. */
import { useId, type InputHTMLAttributes, type ReactNode } from "react";
import { createPortal } from "react-dom";
import { X } from "lucide-react";
import { useDialogA11y } from "@/lib/hooks/use-dialog-a11y";
import type { Address } from "@/lib/box-orders/view";

const button =
  "min-h-11 rounded-lg px-4 py-2 text-xs font-medium focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-300 disabled:opacity-40 disabled:cursor-not-allowed";
export const quietClass = `${button} bg-white/5 text-white/80 hover:bg-white/10`;
export const primaryClass = `${button} bg-emerald-500/15 text-emerald-300 hover:bg-emerald-500/25`;
export const dangerClass = `${button} bg-red-500/15 text-red-300 hover:bg-red-500/25`;
export const inputClass =
  "min-h-11 w-full min-w-0 rounded-lg border border-glass-border bg-glass-100 px-3 py-2 text-sm text-white outline-none focus:border-cyan-400/60";

export function Modal({ title, onClose, busy, children }: {
  title: string;
  onClose: () => void;
  /** While true the dialog cannot be closed. */
  busy?: boolean;
  children: ReactNode;
}) {
  const ref = useDialogA11y<HTMLDivElement>(true, () => { if (!busy) onClose(); });
  const titleId = useId();
  return createPortal(
    <div className="fixed inset-0 z-50 flex items-end justify-center bg-black/70 p-2 backdrop-blur-sm sm:items-center">
      <div
        ref={ref}
        role="dialog"
        aria-modal="true"
        aria-labelledby={titleId}
        tabIndex={-1}
        className="flex max-h-[92vh] w-full max-w-lg flex-col gap-4 overflow-y-auto overflow-x-hidden rounded-2xl border border-glass-border bg-[#0d1422] p-4 sm:p-6"
      >
        <div className="flex items-start justify-between gap-3">
          <h2 id={titleId} className="min-w-0 break-words font-heading text-base font-semibold text-white">{title}</h2>
          <button type="button" onClick={onClose} disabled={busy} aria-label="Close" className="flex h-11 w-11 shrink-0 items-center justify-center text-white/60 hover:text-white">
            <X aria-hidden className="h-4 w-4" />
          </button>
        </div>
        {children}
      </div>
    </div>,
    document.body,
  );
}

export function Field({ label, ...input }: { label: string } & InputHTMLAttributes<HTMLInputElement>) {
  return (
    <label className="block min-w-0 text-xs text-white/60">
      {label}
      <input {...input} className={`${inputClass} mt-1`} />
    </label>
  );
}

export function AddressFields({ value, onChange, fixedCountry }: {
  value: Address;
  onChange: (next: Address) => void;
  fixedCountry?: boolean;
}) {
  const set = (key: keyof Address) => (e: { target: { value: string } }) => onChange({ ...value, [key]: e.target.value });
  return (
    <div className="grid grid-cols-1 gap-2 sm:grid-cols-2">
      <div className="sm:col-span-2"><Field label="Street address" value={value.line1} onChange={set("line1")} /></div>
      <Field label="Barangay or area" value={value.barangay ?? ""} onChange={set("barangay")} />
      <Field label="City" value={value.city} onChange={set("city")} />
      <Field label="Province or emirate" value={value.province} onChange={set("province")} />
      <Field label="Postal code (optional)" value={value.postal_code} onChange={set("postal_code")} />
      {!fixedCountry && (
        <Field label="Country code" value={value.country_code} onChange={set("country_code")} maxLength={2} />
      )}
    </div>
  );
}

export function Notice({ children, tone = "amber" }: { children: ReactNode; tone?: "amber" | "green" }) {
  const colour = tone === "green" ? "border-emerald-400/30 text-emerald-300" : "border-amber-400/30 text-amber-300";
  return <p className={`break-words rounded-lg border bg-white/[0.03] px-3 py-2 text-xs ${colour}`}>{children}</p>;
}
