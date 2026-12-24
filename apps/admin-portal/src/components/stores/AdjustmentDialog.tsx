"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type DirectoryEntry } from "@/lib/api/stores";
import { usePermissions } from "@/hooks/usePermissions";
import { parseAmountToCents } from "@/lib/stores/money";
import { StorePicker } from "./StorePicker";
import { ErrorNote, Field, Modal, btn, inputCls, useSubmit } from "./ui";

export function AdjustmentDialog({ onClose, onAdded }: { onClose: () => void; onAdded: () => void }) {
  const t = useTranslations("stores");
  const tenantCurrency = usePermissions().user?.currency;
  const [store, setStore] = useState<DirectoryEntry>();
  const [amount, setAmount] = useState("");
  const [currency, setCurrency] = useState(tenantCurrency ?? "");
  const [reason, setReason] = useState("");
  const [invalid, setInvalid] = useState(false);
  // One key for this dialog, so sending again cannot add the amount twice.
  const [key] = useState(() => `adj-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`);

  const { run, busy, failure } = useSubmit(async () => {
    const cents = parseAmountToCents(amount, { signed: true });
    const bad = !store || !cents || !/^[A-Z]{3}$/.test(currency) || !reason.trim();
    setInvalid(bad);
    if (bad) return;
    await createStoresApi().adjust({
      carrier_id: store.carrier_id,
      amount_cents: cents,
      currency,
      reason: reason.trim(),
      idempotency_key: key,
    });
    onAdded();
    onClose();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  return (
    <Modal title={t("addAdjustment")} onClose={onClose}>
      <form onSubmit={submit} className="space-y-3" noValidate>
        <StorePicker label={t("store")} value={store} onChange={setStore} />
        <div className="grid grid-cols-[1fr_6rem] gap-3">
          <Field label={t("amount")} hint={t("amountHint")}>
            <input className={inputCls} inputMode="text" dir="ltr" value={amount} onChange={(e) => setAmount(e.target.value)} required />
          </Field>
          <Field label={t("currency")}>
            <input className={inputCls} dir="ltr" maxLength={3} value={currency} onChange={(e) => setCurrency(e.target.value.toUpperCase())} required />
          </Field>
        </div>
        <Field label={t("reason")}>
          <textarea className={`${inputCls} py-2`} rows={2} maxLength={500} value={reason} onChange={(e) => setReason(e.target.value)} required />
        </Field>
        {invalid && <p role="alert" className="text-sm text-red-signal">{t("adjustmentInvalid")}</p>}
        <ErrorNote failure={failure} />
        <button type="submit" className={`${btn.primary} w-full`} disabled={busy}>{t("addAdjustment")}</button>
      </form>
    </Modal>
  );
}
