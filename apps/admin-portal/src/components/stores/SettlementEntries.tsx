"use client";
import { useState } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi } from "@/lib/api/stores";
import { formatMoney } from "@/lib/stores/money";
import { Pager } from "./Pager";
import { Empty, LoadFailure, Loading, useDates, useLoad } from "./ui";

export function SettlementEntries({ id }: { id: string }) {
  const t = useTranslations("stores");
  const date = useDates();
  const [page, setPage] = useState(1);
  const { data, loading, failure, reload } = useLoad(() => createStoresApi().settlement(id, page), `${id}:${page}`);

  if (failure) return <LoadFailure failure={failure} onRetry={reload} />;
  if (loading && !data) return <Loading />;
  if (!data) return null;

  return (
    <div className="rounded-lg border border-glass-border px-3">
      {data.entries.data.length === 0 && <Empty>{t("noEntries")}</Empty>}
      <ul className="divide-y divide-glass-border">
        {data.entries.data.map((e) => (
          <li key={e.id} className="flex flex-wrap items-center justify-between gap-2 py-2">
            <div className="min-w-0 text-xs">
              <p className="text-white/80">
                {t(`entryType.${e.entry_type}`)}
                {e.awb && <> · <bdi className="break-all font-mono">{e.awb}</bdi></>}
              </p>
              <p className="break-words text-white/40">
                {date(e.occurred_at)}
                {e.reason && <> · {e.reason}</>}
              </p>
            </div>
            <bdi className="font-mono text-sm text-white">{formatMoney(e.amount_cents, e.currency)}</bdi>
          </li>
        ))}
      </ul>
      <div className="pb-2">
        <Pager page={page} pages={data.entries.total_pages} onPage={setPage} />
      </div>
    </div>
  );
}
