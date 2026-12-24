"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Rate, type Store } from "@/lib/api/stores";
import { usePermissions } from "@/hooks/usePermissions";
import { formatMoney, parseAmountToCents } from "@/lib/stores/money";
import { Empty, ErrorNote, Field, LoadFailure, Loading, Panel, StateTag, btn, inputCls, useDates, useSubmit, type useLoad } from "./ui";

const MAX_FEE_CENTS = 10_000_000;

export function RatesPanel({
  store, rates, onAdded,
}: {
  store: Store;
  rates: ReturnType<typeof useLoad<Rate[]>>;
  onAdded: () => void;
}) {
  const t = useTranslations("stores");
  const date = useDates();
  const currency = usePermissions().user?.currency;
  const [fee, setFee] = useState("");
  const [failFee, setFailFee] = useState("");
  const [from, setFrom] = useState("");
  const [invalid, setInvalid] = useState(false);

  const { run, busy, failure } = useSubmit(async () => {
    const delivery = parseAmountToCents(fee);
    const failed = parseAmountToCents(failFee);
    const bad =
      delivery === null || delivery < 1 || delivery > MAX_FEE_CENTS ||
      failed === null || failed > MAX_FEE_CENTS;
    setInvalid(bad);
    if (bad) return;
    await createStoresApi().addRate(store.carrier_id, {
      delivery_fee_cents: delivery,
      failed_attempt_fee_cents: failed,
      // Empty means now, by the server's clock.
      effective_from: from ? new Date(from).toISOString() : undefined,
    });
    setFee("");
    setFailFee("");
    setFrom("");
    onAdded();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  const stateOf = (r: Rate) =>
    r.id === store.rate?.id
      ? { tone: "good" as const, key: "rateInForce" }
      : new Date(r.effective_from).getTime() > Date.now()
        ? { tone: "waiting" as const, key: "rateUpcoming" }
        : { tone: "quiet" as const, key: "rateReplaced" };

  return (
    <Panel title={t("ratesTitle")}>
      {rates.failure ? <LoadFailure failure={rates.failure} onRetry={rates.reload} /> : null}
      {rates.loading && !rates.data && <Loading />}
      {rates.data?.length === 0 && <Empty>{t("noRates")}</Empty>}
      <ul className="divide-y divide-glass-border">
        {rates.data?.map((r) => {
          const state = stateOf(r);
          return (
            <li key={r.id} className="flex flex-wrap items-center justify-between gap-2 py-3">
              <div className="min-w-0 text-sm text-white">
                <p>{t("deliveryFeeLine", { amount: formatMoney(r.delivery_fee_cents, r.currency) })}</p>
                <p className="text-white/60">{t("failedFeeLine", { amount: formatMoney(r.failed_attempt_fee_cents, r.currency) })}</p>
                <p className="text-xs text-white/40">{t("fromDate", { date: date(r.effective_from) })}</p>
              </div>
              <StateTag tone={state.tone}>{t(state.key)}</StateTag>
            </li>
          );
        })}
      </ul>

      {store.status !== "offboarded" && (
        <form onSubmit={submit} className="mt-4 space-y-3 border-t border-glass-border pt-4" noValidate>
          <h3 className="text-sm font-semibold text-white">{t("addRate")}</h3>
          {!currency && <p role="alert" className="text-sm text-amber-signal">{t("noTenantCurrency")}</p>}
          <div className="grid grid-cols-1 gap-3 sm:grid-cols-2 xl:grid-cols-3">
            <Field label={t("deliveryFee", { currency: currency ?? "—" })}>
              <input className={inputCls} inputMode="decimal" dir="ltr" value={fee} onChange={(e) => setFee(e.target.value)} />
            </Field>
            <Field label={t("failedFee", { currency: currency ?? "—" })}>
              <input className={inputCls} inputMode="decimal" dir="ltr" value={failFee} onChange={(e) => setFailFee(e.target.value)} />
            </Field>
            <Field label={t("startDate")} hint={t("startDateHint")}>
              <input className={inputCls} type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} />
            </Field>
          </div>
          {invalid && <p role="alert" className="text-sm text-red-signal">{t("feeInvalid")}</p>}
          <ErrorNote failure={failure} />
          <button type="submit" className={btn.primary} disabled={busy || !currency}>{t("addRate")}</button>
        </form>
      )}
    </Panel>
  );
}
