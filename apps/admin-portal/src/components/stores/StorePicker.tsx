"use client";
import { useState } from "react";
import { useTranslations } from "next-intl";
import { createStoresApi, type DirectoryEntry, type StoreStatus } from "@/lib/api/stores";
import { Field, LoadFailure, inputCls, useLoad } from "./ui";

/** The directory answers at most this many, so a longer list needs a search. */
const LIMIT = 100;

export function StorePicker({
  label, value, status, onChange,
}: {
  label: string;
  value?: DirectoryEntry;
  status?: StoreStatus;
  onChange: (store?: DirectoryEntry) => void;
}) {
  const t = useTranslations("stores");
  const [q, setQ] = useState("");
  const stores = useLoad(() => createStoresApi().directory({ q: q.trim() || undefined, status }), `${status}:${q}`);
  const options = stores.data ?? [];
  const shown = value && !options.some((s) => s.carrier_id === value.carrier_id) ? [value, ...options] : options;

  return (
    <div className="space-y-2">
      {(q || options.length >= LIMIT) && (
        <Field label={t("searchStores")}>
          <input className={inputCls} type="search" value={q} maxLength={200} onChange={(e) => setQ(e.target.value)} />
        </Field>
      )}
      <Field label={label} hint={stores.data && options.length === 0 ? t("noStoresToChoose") : undefined}>
        <select
          className={inputCls}
          value={value?.carrier_id ?? ""}
          onChange={(e) => onChange(shown.find((s) => s.carrier_id === e.target.value))}
        >
          <option value="">{stores.loading ? t("loadingStores") : t("choose")}</option>
          {shown.map((s) => <option key={s.carrier_id} value={s.carrier_id}>{s.name}</option>)}
        </select>
      </Field>
      {stores.failure ? <LoadFailure failure={stores.failure} onRetry={stores.reload} /> : null}
    </div>
  );
}
