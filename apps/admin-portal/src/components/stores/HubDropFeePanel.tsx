"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type HubDropFee } from "@/lib/api/stores";
import { usePermissions } from "@/hooks/usePermissions";
import { formatMoney, parseAmountToCents } from "@/lib/stores/money";
import { ErrorNote, Field, LoadFailure, Loading, Panel, btn, inputCls, useDates, useSubmit, type useLoad } from "./ui";

const MAX_FEE_CENTS = 10_000_000;

export function HubDropFeePanel({
  fee, onAdded,
}: {
  fee: ReturnType<typeof useLoad<HubDropFee | null | undefined>>;
  onAdded: () => void;
}) {
  const t = useTranslations("stores");
  const date = useDates();
  const currency = usePermissions().user?.currency;
  const [amount, setAmount] = useState("");
  const [invalid, setInvalid] = useState(false);

  const { run, busy, failure } = useSubmit(async () => {
    const cents = parseAmountToCents(amount);
    const bad = cents === null || cents > MAX_FEE_CENTS;
    setInvalid(bad);
    if (cents === null || bad || !currency) return;
    await createStoresApi().addHubDropFee({ amount_cents: cents, currency });
    setAmount("");
    onAdded();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  return (
    <Panel title={t("hubDropTitle")}>
      <p className="mb-3 text-xs text-white/50">{t("hubDropHint")}</p>
      {fee.failure ? <LoadFailure failure={fee.failure} onRetry={fee.reload} /> : null}
      {fee.loading && fee.data === undefined && <Loading />}
      {fee.data === null && <p className="text-sm text-amber-signal">{t("hubDropNone")}</p>}
      {fee.data && (
        <p className="text-sm text-white">
          {t("hubDropCurrent", { amount: formatMoney(fee.data.amount_cents, fee.data.currency), date: date(fee.data.effective_from) })}
        </p>
      )}

      <form onSubmit={submit} className="mt-4 space-y-3 border-t border-glass-border pt-4" noValidate>
        {!currency && <p role="alert" className="text-sm text-amber-signal">{t("noTenantCurrency")}</p>}
        <Field label={t("hubDropAmount", { currency: currency ?? "—" })} className="sm:max-w-xs">
          <input className={inputCls} inputMode="decimal" dir="ltr" value={amount} onChange={(e) => setAmount(e.target.value)} />
        </Field>
        {invalid && <p role="alert" className="text-sm text-red-signal">{t("hubDropInvalid")}</p>}
        <ErrorNote failure={failure} />
        <button type="submit" className={btn.primary} disabled={busy || !currency || !amount.trim()}>{t("hubDropSave")}</button>
      </form>
    </Panel>
  );
}
