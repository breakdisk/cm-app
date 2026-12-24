"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Store, type StoreStatus } from "@/lib/api/stores";
import { allowedStatuses } from "@/lib/stores/checklist";
import { ConfirmDialog, ErrorNote, Field, Panel, btn, inputCls, useSubmit } from "./ui";

const NEEDS_CONFIRMATION: StoreStatus[] = ["suspended", "offboarded"];

export function StatusPanel({ store, onChanged }: { store: Store; onChanged: () => void }) {
  const t = useTranslations("stores");
  const [to, setTo] = useState<StoreStatus | "">("");
  const [reason, setReason] = useState("");
  const [confirming, setConfirming] = useState(false);
  const targets = allowedStatuses(store.status);
  const target = targets.find((s) => s === to);

  async function change() {
    if (!target) return;
    await createStoresApi().setStatus(store.carrier_id, target, reason.trim());
    setTo("");
    setReason("");
    onChanged();
  }
  const { run, busy, failure } = useSubmit(change);

  function submit(e: FormEvent) {
    e.preventDefault();
    if (!target || !reason.trim()) return;
    if (NEEDS_CONFIRMATION.includes(target)) setConfirming(true);
    else void run();
  }

  return (
    <Panel title={t("statusTitle")}>
      {targets.length === 0 ? (
        <p className="text-sm text-white/50">{t("offboardedFinal")}</p>
      ) : (
        <form onSubmit={submit} className="space-y-3">
          <Field label={t("newStatus")}>
            <select className={inputCls} value={to} onChange={(e) => setTo(e.target.value as StoreStatus | "")} required>
              <option value="">{t("choose")}</option>
              {targets.map((s) => <option key={s} value={s}>{t(`statusAction.${s}`)}</option>)}
            </select>
          </Field>
          {target && <p className="text-xs text-white/50">{t(`statusEffect.${target}`)}</p>}
          <Field label={t("reason")} hint={t("reasonHint")}>
            <textarea className={`${inputCls} py-2`} rows={2} maxLength={500} value={reason} onChange={(e) => setReason(e.target.value)} required />
          </Field>
          <ErrorNote failure={failure} />
          <button type="submit" className={btn.primary} disabled={busy || !target || !reason.trim()}>{t("changeStatus")}</button>
        </form>
      )}
      {confirming && target && (
        <ConfirmDialog
          danger
          title={t(`statusAction.${target}`)}
          body={<p>{t(target === "offboarded" ? "confirmOffboard" : "confirmSuspend", { store: store.name })}</p>}
          confirmLabel={t(`statusAction.${target}`)}
          onConfirm={change}
          onClose={() => setConfirming(false)}
        />
      )}
    </Panel>
  );
}
