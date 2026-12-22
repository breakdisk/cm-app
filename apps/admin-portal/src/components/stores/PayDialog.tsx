"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { ErrorNote, Field, Modal, btn, inputCls, useSubmit } from "./ui";

export function PayDialog({
  store, amount, onPay, onClose,
}: {
  store: string;
  amount: string;
  onPay: (reference: string) => Promise<void>;
  onClose: () => void;
}) {
  const t = useTranslations("stores");
  const [reference, setReference] = useState("");
  const { run, busy, failure } = useSubmit(async () => {
    await onPay(reference.trim());
    onClose();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    if (reference.trim()) void run();
  }

  return (
    <Modal title={t("recordPayment")} onClose={onClose}>
      <form onSubmit={submit} className="space-y-4">
        <p className="text-sm text-white/70">{t("confirmPay", { store, amount })}</p>
        <Field label={t("bankReference")}>
          <input className={inputCls} dir="ltr" maxLength={100} value={reference} onChange={(e) => setReference(e.target.value)} required />
        </Field>
        <ErrorNote failure={failure} />
        <button type="submit" className={`${btn.primary} w-full`} disabled={busy || !reference.trim()}>
          {t("payAmount", { amount })}
        </button>
      </form>
    </Modal>
  );
}
