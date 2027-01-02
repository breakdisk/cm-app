"use client";
/** Where customers finish or leave a checkout, one row per screen. */
import { useCallback, useEffect, useState, type ReactNode } from "react";
import { GlassCard } from "@/components/ui/glass-card";
import { finishedText, getCheckoutSummary, type CheckoutScreen } from "@/lib/api/checkouts";
import { money } from "@/lib/box-orders/view";

const SCREENS: Record<string, string> = {
  packing_order: "Packing order",
  box_ready: "Box ready",
  box_booking: "Box booking",
  parcel_booking: "Parcel booking",
};

function Figure({ label, children }: { label: string; children: ReactNode }) {
  return (
    <div className="min-w-0">
      <dt className="text-[11px] uppercase tracking-wide text-white/45">{label}</dt>
      <dd className="mt-0.5 break-words font-mono text-sm text-white/80">{children}</dd>
    </div>
  );
}

export function CheckoutsSection() {
  const [data, setData] = useState<{ days: number; screens: CheckoutScreen[] } | null>(null);
  const [failed, setFailed] = useState(false);

  const load = useCallback(async () => {
    setFailed(false);
    try {
      setData(await getCheckoutSummary());
    } catch {
      setFailed(true);
    }
  }, []);
  useEffect(() => { void load(); }, [load]);

  if (failed) {
    return (
      <GlassCard className="p-4">
        <div role="alert" className="flex flex-wrap items-center gap-3">
          <p className="text-sm text-rose-300">The checkout counts could not be loaded.</p>
          <button type="button" onClick={() => void load()} className="min-h-11 rounded-lg border border-white/10 px-3 text-xs text-white/70 hover:bg-white/5">
            Try again
          </button>
        </div>
      </GlassCard>
    );
  }
  if (!data) return <GlassCard className="p-6 text-center"><p className="text-sm text-white/40">Loading…</p></GlassCard>;

  return (
    <GlassCard className="p-4 sm:p-5">
      <h2 className="font-heading text-sm font-semibold text-white">Checkouts</h2>
      <p className="mt-1 text-xs text-white/45">The last {data.days} days.</p>
      <ul className="mt-3 divide-y divide-white/5">
        {data.screens.map((s) => (
          <li key={s.screen} className="grid gap-2 py-3 lg:grid-cols-[1fr_3fr] lg:items-start">
            <h3 className="text-sm text-white">{SCREENS[s.screen] ?? s.screen}</h3>
            <dl className="grid grid-cols-2 gap-x-4 gap-y-3 sm:grid-cols-4">
              <Figure label="Opened">{s.opened}</Figure>
              <Figure label="Ordered">{s.ordered}</Figure>
              <Figure label="Finished">{finishedText(s.opened, s.ordered)}</Figure>
              <Figure label="Average order">
                {s.averages.length === 0
                  ? "—"
                  : s.averages.map((a) => <span key={a.currency} className="block">{money(a.average_cents, a.currency)}</span>)}
              </Figure>
            </dl>
          </li>
        ))}
      </ul>
    </GlassCard>
  );
}
