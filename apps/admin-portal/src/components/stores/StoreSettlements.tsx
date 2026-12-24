"use client";
/** Finance: what stores are owed, and settling it. Money is paid by bank. */
import { useState } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type SettlementStatus, type Unsettled } from "@/lib/api/stores";
import { usePermissions } from "@/hooks/usePermissions";
import { formatMoney } from "@/lib/stores/money";
import { AdjustmentDialog } from "./AdjustmentDialog";
import { DraftDialog } from "./DraftDialog";
import { Pager } from "./Pager";
import { SettlementItem } from "./SettlementItem";
import { Empty, Field, LoadFailure, Loading, Panel, btn, inputCls, useDates, useLoad } from "./ui";

const STATUSES: SettlementStatus[] = ["draft", "approved", "paid", "cancelled"];

export function StoreSettlements() {
  const t = useTranslations("stores");
  const date = useDates();
  const me = usePermissions().user?.sub;
  const [status, setStatus] = useState<SettlementStatus | "">("");
  const [page, setPage] = useState(1);
  const [owedPage, setOwedPage] = useState(1);
  const [drafting, setDrafting] = useState<Unsettled | null>(null);
  const [adjusting, setAdjusting] = useState(false);

  // Names only; a failure here must not hide the money.
  const directory = useLoad(() => createStoresApi().directory({}), "directory");
  const owed = useLoad(() => createStoresApi().unsettled(owedPage), String(owedPage));
  const settlements = useLoad(() => createStoresApi().settlements({ status: status || undefined, page }), `${status}:${page}`);

  const nameOf = (id: string) => directory.data?.find((s) => s.carrier_id === id)?.name ?? id.slice(0, 8);
  const refresh = () => {
    void owed.reload();
    void settlements.reload();
  };

  return (
    <div className="space-y-4">
      <Panel
        title={t("unsettledTitle")}
        action={<button type="button" className={btn.secondary} onClick={() => setAdjusting(true)}>{t("addAdjustment")}</button>}
      >
        {owed.failure ? <LoadFailure failure={owed.failure} onRetry={owed.reload} /> : null}
        {owed.loading && !owed.data && <Loading />}
        {owed.data?.data.length === 0 && <Empty>{t("noUnsettled")}</Empty>}
        <ul className="divide-y divide-glass-border">
          {owed.data?.data.map((u) => (
            <li key={`${u.carrier_id}:${u.currency}`} className="flex flex-wrap items-center justify-between gap-3 py-3">
              <div className="min-w-0">
                <p className="break-words text-sm font-semibold text-white">{nameOf(u.carrier_id)}</p>
                <p className="text-xs text-white/40">
                  {t("entryCount", { count: u.entry_count })} · {t("oldestEntry", { date: date(u.oldest_entry_at) })}
                </p>
              </div>
              <div className="flex flex-wrap items-center gap-3">
                <bdi className="font-mono text-base font-semibold text-white">{formatMoney(u.total_cents, u.currency)}</bdi>
                {u.total_cents > 0 && (
                  <button type="button" className={btn.primary} onClick={() => setDrafting(u)}>{t("draft")}</button>
                )}
              </div>
              {u.total_cents <= 0 && <p className="basis-full text-xs text-amber-signal">{t("nothingToPay")}</p>}
            </li>
          ))}
        </ul>
        <Pager page={owedPage} pages={owed.data?.total_pages} onPage={setOwedPage} />
      </Panel>

      <Panel title={t("settlementsTitle")}>
        <Field label={t("filterByStatus")} className="mb-2 max-w-xs">
          <select className={inputCls} value={status} onChange={(e) => { setStatus(e.target.value as SettlementStatus | ""); setPage(1); }}>
            <option value="">{t("all")}</option>
            {STATUSES.map((s) => <option key={s} value={s}>{t(`settlementStatus.${s}`)}</option>)}
          </select>
        </Field>
        {settlements.failure ? <LoadFailure failure={settlements.failure} onRetry={settlements.reload} /> : null}
        {settlements.loading && !settlements.data && <Loading />}
        {settlements.data?.data.length === 0 && <Empty>{t("noSettlements")}</Empty>}
        <ul className="divide-y divide-glass-border">
          {settlements.data?.data.map((s) => (
            <SettlementItem
              key={s.id}
              settlement={s}
              storeName={nameOf(s.carrier_id)}
              draftedByMe={!!me && s.created_by === me}
              onChanged={refresh}
            />
          ))}
        </ul>
        <Pager page={page} pages={settlements.data?.total_pages} onPage={setPage} />
      </Panel>

      {drafting && (
        <DraftDialog unsettled={drafting} storeName={nameOf(drafting.carrier_id)} onClose={() => setDrafting(null)} onDrafted={refresh} />
      )}
      {adjusting && <AdjustmentDialog onClose={() => setAdjusting(false)} onAdded={refresh} />}
    </div>
  );
}
