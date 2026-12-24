"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Unsettled } from "@/lib/api/stores";
import { ErrorNote, Field, Modal, btn, inputCls, useSubmit } from "./ui";

/** The value a datetime-local field takes, in the browser's zone, to the minute. */
function localMinute(at: Date): string {
  return new Date(at.getTime() - at.getTimezoneOffset() * 60_000).toISOString().slice(0, 16);
}

export function DraftDialog({
  unsettled, storeName, onClose, onDrafted,
}: {
  unsettled: Unsettled;
  storeName: string;
  onClose: () => void;
  onDrafted: () => void;
}) {
  const t = useTranslations("stores");
  const [from, setFrom] = useState(() => localMinute(new Date(unsettled.oldest_entry_at)));
  const [to, setTo] = useState(() => localMinute(new Date()));
  const [invalid, setInvalid] = useState(false);

  const { run, busy, failure } = useSubmit(async () => {
    const start = new Date(from);
    const end = new Date(to);
    const bad = !(start < end) || end.getTime() > Date.now();
    setInvalid(bad);
    if (bad) return;
    await createStoresApi().draft({
      carrier_id: unsettled.carrier_id,
      currency: unsettled.currency,
      period_start: start.toISOString(),
      period_end: end.toISOString(),
    });
    onDrafted();
    onClose();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  return (
    <Modal title={t("draftTitle", { store: storeName })} onClose={onClose}>
      <form onSubmit={submit} className="space-y-4">
        <Field label={t("periodStart")}>
          <input className={inputCls} type="datetime-local" value={from} onChange={(e) => setFrom(e.target.value)} required />
        </Field>
        <Field label={t("periodEnd")} hint={t("periodEndHint")}>
          <input className={inputCls} type="datetime-local" value={to} onChange={(e) => setTo(e.target.value)} required />
        </Field>
        {invalid && <p role="alert" className="text-sm text-red-signal">{t("periodInvalid")}</p>}
        <ErrorNote failure={failure} />
        <button type="submit" className={`${btn.primary} w-full`} disabled={busy}>{t("draft")}</button>
      </form>
    </Modal>
  );
}
