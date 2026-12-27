"use client";
/** Where customers finish or leave a checkout, one row per screen. */
import { useCallback, useEffect, useState } from "react";
import { GlassCard } from "@/components/ui/glass-card";
import { finishedText, getCheckoutSummary, type CheckoutScreen } from "@/lib/api/checkouts";
import { money } from "@/lib/box-orders/view";

const SCREENS: Record<string, string> = {
  packing_order: "Packing order",
  box_ready: "Box ready",
  box_booking: "Box booking",
  parcel_booking: "Parcel booking",
};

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
          <button type="button" onClick={() => void load()} className="rounded-lg border border-white/10 px-3 py-1.5 text-xs text-white/70 hover:bg-white/5">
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
      <div className="mt-3 overflow-x-auto">
        <table className="w-full min-w-[520px] text-left text-sm">
          <thead>
            <tr className="text-[11px] uppercase tracking-wide text-white/40">
              <th className="py-2 pr-4 font-normal">Screen</th>
              <th className="py-2 pr-4 text-right font-normal">Opened</th>
              <th className="py-2 pr-4 text-right font-normal">Ordered</th>
              <th className="py-2 pr-4 text-right font-normal">Finished</th>
              <th className="py-2 text-right font-normal">Average order</th>
            </tr>
          </thead>
          <tbody className="divide-y divide-white/5 text-white/80">
            {data.screens.map((s) => (
              <tr key={s.screen}>
                <td className="py-2 pr-4">{SCREENS[s.screen] ?? s.screen}</td>
                <td className="py-2 pr-4 text-right font-mono">{s.opened}</td>
                <td className="py-2 pr-4 text-right font-mono">{s.ordered}</td>
                <td className="py-2 pr-4 text-right font-mono">{finishedText(s.opened, s.ordered)}</td>
                <td className="py-2 text-right font-mono">
                  {s.averages.length === 0
                    ? "—"
                    : s.averages.map((a) => <span key={a.currency} className="block">{money(a.average_cents, a.currency)}</span>)}
                </td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
    </GlassCard>
  );
}
