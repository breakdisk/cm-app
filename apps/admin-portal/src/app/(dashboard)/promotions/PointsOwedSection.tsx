"use client";
/** Points customers used on partners' boxes: what each partner is owed for a month. */
import { useCallback, useEffect, useRef, useState } from "react";
import { GlassCard } from "@/components/ui/glass-card";
import { byPartner, getCarrierNames, getPointsOwed, pickupDate, type PointsEntry } from "@/lib/api/checkouts";
import { money } from "@/lib/box-orders/view";

function thisMonth(): string {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}`;
}

export function PointsOwedSection() {
  const [month, setMonth] = useState(thisMonth);
  const [data, setData] = useState<{ entries: PointsEntry[]; names: Map<string, string> } | null>(null);
  const [failed, setFailed] = useState(false);
  const latest = useRef(0);

  const load = useCallback(async () => {
    const n = ++latest.current;
    setData(null);
    setFailed(false);
    try {
      // Without names the rows show partner ids; the amounts still matter.
      const [entries, names] = await Promise.all([
        getPointsOwed(month),
        getCarrierNames().catch(() => new Map<string, string>()),
      ]);
      if (n === latest.current) setData({ entries, names });
    } catch {
      if (n === latest.current) setFailed(true);
    }
  }, [month]);
  useEffect(() => { void load(); }, [load]);

  const partners = data ? byPartner(data.entries, data.names) : [];

  return (
    <div className="space-y-4">
      <GlassCard className="p-4 sm:p-5">
        <h2 className="font-heading text-sm font-semibold text-white">Points owed to partners</h2>
        <label className="mt-3 block sm:max-w-xs">
          <span className="mb-1 block text-[11px] uppercase tracking-wide text-white/40">Month</span>
          <input
            type="month"
            value={month}
            onChange={(e) => e.target.value && setMonth(e.target.value)}
            className="min-h-11 w-full min-w-0 rounded-lg border border-white/10 bg-white/[0.03] px-3 py-2 text-sm text-white [color-scheme:dark] focus:border-cyan-400/50 focus:outline-none"
          />
        </label>
      </GlassCard>

      {failed ? (
        <GlassCard className="p-4">
          <div role="alert" className="flex flex-wrap items-center gap-3">
            <p className="text-sm text-rose-300">The points could not be loaded.</p>
            <button type="button" onClick={() => void load()} className="min-h-11 rounded-lg border border-white/10 px-3 text-xs text-white/70 hover:bg-white/5">
              Try again
            </button>
          </div>
        </GlassCard>
      ) : !data ? (
        <GlassCard className="p-6 text-center"><p className="text-sm text-white/40">Loading…</p></GlassCard>
      ) : partners.length === 0 ? (
        <GlassCard className="p-6 text-center"><p className="text-sm text-white/55">No points were used in this month.</p></GlassCard>
      ) : (
        partners.map((p) => (
          <GlassCard key={p.carrierId} className="p-4 sm:p-5">
            <h3 className="break-words font-heading text-sm font-semibold text-white">{p.name}</h3>
            {p.entries.map((e) => (
              <section key={e.currency} aria-label={`${p.name} ${e.currency}`} className="mt-3">
                <p className="font-mono text-xl font-bold text-emerald-300">{money(e.total_cents, e.currency)}</p>
                <ul className="mt-1 divide-y divide-white/5">
                  {e.bookings.map((b) => (
                    <li key={b.shipment_id} className="flex items-baseline gap-4 py-2 text-xs">
                      <span className="flex min-w-0 flex-1 flex-col gap-x-4 gap-y-1 sm:flex-row">
                        <span className="break-all font-mono text-white">{b.tracking_number}</span>
                        <span className="text-white/50">{pickupDate(b.picked_up_at, e.currency)}</span>
                      </span>
                      <span className="shrink-0 font-mono text-white">{money(b.points_cents, e.currency)}</span>
                    </li>
                  ))}
                </ul>
              </section>
            ))}
          </GlassCard>
        ))
      )}
    </div>
  );
}
