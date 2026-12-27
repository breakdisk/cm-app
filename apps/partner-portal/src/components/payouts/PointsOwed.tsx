"use client";
/** Points customers used on the partner's boxes, one month at a time. */
import { useCallback, useEffect, useRef, useState } from "react";
import { useLocale, useTranslations } from "next-intl";
import { GlassCard } from "@/components/ui/glass-card";
import { byCurrency, getPointsOwed, pickupDate, type PointsEntry } from "@/lib/api/points-owed";
import { money } from "@/lib/box-orders/view";

function thisMonth(): string {
  const now = new Date();
  return `${now.getFullYear()}-${String(now.getMonth() + 1).padStart(2, "0")}`;
}

export function PointsOwed() {
  const t = useTranslations("payouts.points");
  const locale = useLocale();
  const [month, setMonth] = useState(thisMonth);
  const [entries, setEntries] = useState<PointsEntry[] | null>(null);
  const [failed, setFailed] = useState(false);
  const latest = useRef(0);

  const load = useCallback(async () => {
    const n = ++latest.current;
    setEntries(null);
    setFailed(false);
    try {
      const found = await getPointsOwed(month);
      if (n === latest.current) setEntries(found);
    } catch {
      if (n === latest.current) setFailed(true);
    }
  }, [month]);

  useEffect(() => { load(); }, [load]);

  const groups = byCurrency(entries ?? []);

  return (
    <GlassCard>
      <div className="flex flex-col gap-4">
        <div>
          <h2 className="font-heading text-sm font-semibold text-white">{t("heading")}</h2>
          <p className="mt-1 text-sm text-white/60">{t("who")}</p>
        </div>

        <label className="flex flex-col gap-1 text-xs text-white/60 sm:max-w-xs">
          {t("month")}
          <input
            type="month"
            value={month}
            onChange={(e) => e.target.value && setMonth(e.target.value)}
            className="min-h-11 w-full min-w-0 rounded-lg border border-glass-border bg-glass-100 px-3 text-sm text-white [color-scheme:dark]"
          />
        </label>

        {failed ? (
          <div role="alert" className="flex flex-wrap items-center gap-3">
            <p className="text-sm text-amber-signal">{t("failed")}</p>
            <button onClick={load} className="min-h-11 rounded-lg border border-glass-border px-3 text-xs text-white/60 hover:text-white">
              {t("retry")}
            </button>
          </div>
        ) : entries === null ? (
          <p role="status" className="text-sm text-white/40">{t("loading")}</p>
        ) : groups.length === 0 ? (
          <p role="status" className="text-sm text-white/60">{t("empty")}</p>
        ) : (
          groups.map((g) => (
            <section key={g.currency} aria-label={g.currency}>
              <p className="font-mono text-2xl font-bold text-green-signal">{money(g.total_cents, g.currency)}</p>
              <ul className="mt-2 divide-y divide-glass-border">
                {g.bookings.map((b) => (
                  <li key={b.shipment_id} className="flex items-baseline gap-4 py-2 text-xs">
                    <span className="flex min-w-0 flex-1 flex-col gap-x-4 gap-y-1 sm:flex-row">
                      <span className="break-all font-mono text-white" dir="ltr">{b.tracking_number}</span>
                      <span className="text-white/50">{pickupDate(b.picked_up_at, g.currency, locale)}</span>
                    </span>
                    <span className="shrink-0 font-mono text-white">{money(b.points_cents, g.currency)}</span>
                  </li>
                ))}
              </ul>
            </section>
          ))
        )}
      </div>
    </GlassCard>
  );
}
