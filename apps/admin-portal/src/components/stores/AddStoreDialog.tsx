"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Store } from "@/lib/api/stores";
import { StoreFields, emptyStoreForm, readStoreForm } from "./StoreFields";
import { ErrorNote, Modal, btn, useSubmit } from "./ui";

export function AddStoreDialog({ onClose, onAdded }: { onClose: () => void; onAdded: (store: Store) => void }) {
  const t = useTranslations("stores");
  const [form, setForm] = useState(emptyStoreForm);
  const [invalid, setInvalid] = useState(false);
  // One key for this dialog: asking again returns the store already made.
  const [key] = useState(() => `admin-${Date.now().toString(36)}-${Math.random().toString(36).slice(2, 10)}`);
  const { run, busy, failure } = useSubmit(async () => {
    const values = readStoreForm(form);
    setInvalid(!values);
    if (!values) return;
    onAdded(await createStoresApi().create({ ...values, idempotency_key: key }));
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  return (
    <Modal title={t("addStore")} onClose={onClose}>
      <form onSubmit={submit} className="space-y-3" noValidate>
        <StoreFields value={form} onChange={setForm} />
        {invalid && <p role="alert" className="text-sm text-red-signal">{t("formInvalid")}</p>}
        <ErrorNote failure={failure} />
        <button type="submit" className={`${btn.primary} w-full`} disabled={busy}>{t("addStore")}</button>
      </form>
    </Modal>
  );
}
