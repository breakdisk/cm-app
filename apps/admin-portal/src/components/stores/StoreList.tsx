"use client";
import { useState } from "react";
import Link from "next/link";
import { useRouter } from "next/navigation";
import { useTranslations } from "next-intl";
import { Plus } from "lucide-react";
import { createStoresApi, type StoreStatus } from "@/lib/api/stores";
import { formatMoney } from "@/lib/stores/money";
import { cn } from "@/lib/design-system/cn";
import { AddStoreDialog } from "./AddStoreDialog";
import { Empty, LoadFailure, Loading, STORE_TONE, StateTag, btn, useLoad } from "./ui";

const STATUSES: StoreStatus[] = ["applied", "active", "paused", "suspended", "offboarded"];
const PAGE = 50;

export function StoreList() {
  const t = useTranslations("stores");
  const router = useRouter();
  const [status, setStatus] = useState<StoreStatus | undefined>();
  const [limitPages, setPages] = useState(1);
  const [adding, setAdding] = useState(false);

  // The list carries no total, so "more" is offered while pages come back full.
  const { data, loading, failure, reload } = useLoad(async () => {
    const api = createStoresApi();
    const pages = await Promise.all(
      Array.from({ length: limitPages }, (_, i) => api.list({ status, limit: PAGE, offset: i * PAGE })),
    );
    return pages.flat();
  }, `${status ?? "all"}:${limitPages}`);

  return (
    <div className="space-y-4">
      <div className="flex flex-wrap items-center justify-between gap-3">
        <div role="group" aria-label={t("filterByStatus")} className="flex flex-wrap gap-1">
          {[undefined, ...STATUSES].map((s) => (
            <button
              key={s ?? "all"}
              type="button"
              aria-pressed={status === s}
              onClick={() => { setStatus(s); setPages(1); }}
              className={cn(btn.secondary, "px-3 text-xs", status === s && "border-purple-plasma/50 bg-purple-surface text-purple-plasma underline")}
            >
              {s ? t(`status.${s}`) : t("all")}
            </button>
          ))}
        </div>
        <button type="button" className={btn.primary} onClick={() => setAdding(true)}>
          <Plus size={14} aria-hidden />
          {t("addStore")}
        </button>
      </div>

      {failure ? <LoadFailure failure={failure} onRetry={reload} /> : null}
      {loading && <Loading />}
      {!loading && !failure && data?.length === 0 && <Empty>{t("noStores")}</Empty>}

      <ul className="grid grid-cols-1 gap-3 md:grid-cols-2 xl:grid-cols-3">
        {data?.map((s) => (
          <li key={s.carrier_id} className="min-w-0">
            <Link
              href={`/stores/${s.carrier_id}`}
              className="glass-sm block h-full rounded-2xl p-4 hover:border-purple-plasma/40 focus:outline-none focus-visible:ring-2 focus-visible:ring-cyan-neon"
            >
              <div className="flex items-start justify-between gap-2">
                <span className="min-w-0 break-words font-heading font-semibold text-white">{s.name}</span>
                <StateTag tone={STORE_TONE[s.status]}>{t(`status.${s.status}`)}</StateTag>
              </div>
              <p className="mt-1 truncate text-xs text-white/40" dir="ltr">{s.contact_email}</p>
              <p className="mt-3 text-xs text-white/60">
                {s.rate
                  ? t("rateSummary", { fee: formatMoney(s.rate.delivery_fee_cents, s.rate.currency) })
                  : t("noRateInForce")}
              </p>
              <p className="text-xs text-white/40">{t("capacitySummary", { count: s.daily_capacity })}</p>
            </Link>
          </li>
        ))}
      </ul>

      {data && data.length === limitPages * PAGE && (
        <button type="button" className={btn.secondary} disabled={loading} onClick={() => setPages((n) => n + 1)}>
          {t("showMore")}
        </button>
      )}

      {adding && (
        <AddStoreDialog onClose={() => setAdding(false)} onAdded={(s) => router.push(`/stores/${s.carrier_id}`)} />
      )}
    </div>
  );
}
