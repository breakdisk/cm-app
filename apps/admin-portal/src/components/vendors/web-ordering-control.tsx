"use client";
/** Turns ordering from a store's public page on or off, after a confirm. */
import { useState } from "react";
import { toast } from "sonner";

import { setWebOrdering, type AdminVendor } from "@/lib/api/vendors";

export function WebOrderingControl({
  vendor,
  onChanged,
}: {
  vendor: AdminVendor;
  onChanged: () => Promise<void>;
}) {
  const [busy, setBusy] = useState(false);
  const on = vendor.web_ordering_enabled;
  // An older server has no switch to show.
  if (on === undefined) return null;

  async function toggle() {
    const question = on
      ? `Stop taking web orders for ${vendor.name}? Its menu stays public.`
      : `Take web orders for ${vendor.name}? Anyone with its link will be able to order.`;
    if (!window.confirm(question)) return;
    setBusy(true);
    try {
      await setWebOrdering(vendor.id, !on);
      toast.success(`Web ordering is ${on ? "off" : "on"} for ${vendor.name}`);
      await onChanged();
    } catch (e) {
      toast.error(e instanceof Error ? e.message : "could not change web ordering");
    } finally {
      setBusy(false);
    }
  }

  return (
    <button
      type="button"
      role="switch"
      aria-checked={on}
      aria-label={`Web ordering for ${vendor.name}`}
      onClick={() => void toggle()}
      disabled={busy}
      className={`inline-flex min-h-11 shrink-0 items-center gap-2 self-start rounded-lg border px-3 text-xs font-medium disabled:opacity-40 sm:ml-auto sm:self-auto ${
        on ? "border-emerald-400/40 bg-emerald-400/10 text-emerald-300" : "border-white/10 text-white/70 hover:bg-white/5"
      }`}
    >
      Web ordering: {busy ? "saving…" : on ? "on" : "off"}
    </button>
  );
}
