"use client";
import { useState, type FormEvent } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type Store } from "@/lib/api/stores";
import { StoreFields, readStoreForm, storeToForm, type StoreForm } from "./StoreFields";
import { ErrorNote, Panel, btn, useSubmit } from "./ui";

export function ProfilePanel({ store, onChanged }: { store: Store; onChanged: () => void }) {
  const t = useTranslations("stores");
  const [form, setForm] = useState<StoreForm | null>(null);
  const [invalid, setInvalid] = useState(false);
  const { run, busy, failure } = useSubmit(async () => {
    const values = form && readStoreForm(form);
    setInvalid(!values);
    if (!values) return;
    await createStoresApi().update(store.carrier_id, values);
    setForm(null);
    onChanged();
  });

  function submit(e: FormEvent) {
    e.preventDefault();
    void run();
  }

  const facts: Array<[string, string]> = [
    [t("fieldEmail"), store.contact_email],
    [t("fieldPhone"), store.contact_phone || t("notGiven")],
    [t("location"), `${store.lat}, ${store.lng}`],
    [t("fieldCapacity"), String(store.daily_capacity)],
    [t("fieldMaxWeight"), String(store.max_weight_g / 1000)],
  ];

  return (
    <Panel
      title={t("profileTitle")}
      action={
        !form && store.status !== "offboarded" ? (
          <button type="button" className={btn.secondary} onClick={() => setForm(storeToForm(store))}>{t("edit")}</button>
        ) : undefined
      }
    >
      {form ? (
        <form onSubmit={submit} className="space-y-3" noValidate>
          <StoreFields value={form} onChange={setForm} />
          {invalid && <p role="alert" className="text-sm text-red-signal">{t("formInvalid")}</p>}
          <ErrorNote failure={failure} />
          <div className="flex flex-wrap gap-2">
            <button type="submit" className={btn.primary} disabled={busy}>{t("save")}</button>
            <button type="button" className={btn.secondary} onClick={() => setForm(null)}>{t("back")}</button>
          </div>
        </form>
      ) : (
        <dl className="grid grid-cols-1 gap-3 sm:grid-cols-2">
          {facts.map(([label, value]) => (
            <div key={label} className="min-w-0">
              <dt className="text-xs text-white/40">{label}</dt>
              <dd className="break-words text-sm text-white"><bdi>{value}</bdi></dd>
            </div>
          ))}
        </dl>
      )}
    </Panel>
  );
}
