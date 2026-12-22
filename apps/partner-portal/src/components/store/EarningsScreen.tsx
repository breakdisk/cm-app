"use client";
/** Balance per currency, entries and settlements, one page at a time. Read only. */

import { useState } from "react";
import { useLocale, useTranslations } from "next-intl";
import { storeLedgerApi, type Settlement } from "@/lib/api/store-ledger";
import { formatMoney } from "@/lib/store/money";
import { EntryList, useDate } from "./EntryList";
import { Pager } from "./Pager";
import { Button, Code, Empty, LoadFailed, Loading, PageTitle, Panel } from "./ui";
import { useLoad } from "./use-load";

const PER_PAGE = 20;
const STATUSES = ["draft", "approved", "paid", "cancelled"];

function SettlementEntries({ id }: { id: string }) {
  const t = useTranslations("store.earnings");
  const [page, setPage] = useState(1);
  const { data, failed, reload } = useLoad(() => storeLedgerApi.settlement(id, page, PER_PAGE), page);

  if (failed) return <LoadFailed onRetry={reload} />;
  if (!data) return <Loading />;
  return (
    <div className="border-s-2 border-glass-border-bright ps-3">
      {data.entries.data.length === 0 ? <Empty>{t("noEntries")}</Empty> : <EntryList entries={data.entries.data} />}
      <Pager label={t("settlementPages")} page={page} pages={data.entries.total_pages} onPage={setPage} />
    </div>
  );
}

function SettlementRow({ settlement: s }: { settlement: Settlement }) {
  const t = useTranslations("store.earnings");
  const locale = useLocale();
  const date = useDate();
  const [open, setOpen] = useState(false);
  return (
    <li className="py-3">
      <div className="flex items-start justify-between gap-3">
        <div className="min-w-0">
          <p className="text-sm text-white">{t("period", { from: date(s.period_start), to: date(s.period_end) })}</p>
          <p className="text-xs text-white/60">
            {STATUSES.includes(s.status) ? t(`settlementStatus.${s.status}`) : s.status}
            {s.paid_at ? ` · ${date(s.paid_at)}` : ""} · {t("entryCount", { count: s.entry_count })}
          </p>
          {s.bank_reference && (
            <p className="text-xs text-white/60">{t("bankReference")} <Code>{s.bank_reference}</Code></p>
          )}
        </div>
        <bdi className="flex-shrink-0 font-mono text-sm font-semibold text-white">
          {formatMoney(s.total_cents, s.currency, locale)}
        </bdi>
      </div>
      <Button className="mt-2" aria-expanded={open} onClick={() => setOpen((v) => !v)}>
        {open ? t("hideEntries") : t("showEntries")}
      </Button>
      {open && <div className="mt-2"><SettlementEntries id={s.id} /></div>}
    </li>
  );
}

export function EarningsScreen() {
  const t = useTranslations("store.earnings");
  const locale = useLocale();
  const [entryPage, setEntryPage] = useState(1);
  const [settlementPage, setSettlementPage] = useState(1);
  const ledger = useLoad(() => storeLedgerApi.entries(entryPage, PER_PAGE), entryPage);
  const settlements = useLoad(() => storeLedgerApi.settlements(settlementPage, PER_PAGE), settlementPage);

  return (
    <div className="mx-auto max-w-5xl space-y-4">
      <PageTitle onRefresh={() => { void ledger.reload(); void settlements.reload(); }}>{t("title")}</PageTitle>

      <Panel title={t("balance")}>
        {ledger.failed ? (
          <LoadFailed onRetry={ledger.reload} />
        ) : !ledger.data ? (
          <Loading />
        ) : ledger.data.balances.length === 0 ? (
          <Empty>{t("noBalance")}</Empty>
        ) : (
          <ul className="flex flex-wrap gap-x-8 gap-y-2">
            {ledger.data.balances.map((b) => (
              <li key={b.currency}>
                <p className="text-xs text-white/60">{b.currency}</p>
                <bdi className="font-mono text-2xl font-bold text-green-signal">{formatMoney(b.balance_cents, b.currency, locale)}</bdi>
              </li>
            ))}
          </ul>
        )}
      </Panel>

      <div className="grid gap-4 lg:grid-cols-2 lg:items-start">
        <Panel title={t("entries")}>
          {ledger.failed ? (
            <LoadFailed onRetry={ledger.reload} />
          ) : !ledger.data ? (
            <Loading />
          ) : (
            <>
              {ledger.data.data.length === 0 ? <Empty>{t("noEntries")}</Empty> : <EntryList entries={ledger.data.data} />}
              <Pager label={t("entryPages")} page={entryPage} pages={ledger.data.total_pages} onPage={setEntryPage} />
            </>
          )}
        </Panel>

        <Panel title={t("settlements")}>
          {settlements.failed ? (
            <LoadFailed onRetry={settlements.reload} />
          ) : !settlements.data ? (
            <Loading />
          ) : (
            <>
              {settlements.data.data.length === 0 ? (
                <Empty>{t("noSettlements")}</Empty>
              ) : (
                <ul className="divide-y divide-glass-border">
                  {settlements.data.data.map((s) => <SettlementRow key={s.id} settlement={s} />)}
                </ul>
              )}
              <Pager label={t("settlementPages")} page={settlementPage} pages={settlements.data.total_pages} onPage={setSettlementPage} />
            </>
          )}
        </Panel>
      </div>
    </div>
  );
}
