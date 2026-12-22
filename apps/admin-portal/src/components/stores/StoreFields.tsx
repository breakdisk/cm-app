"use client";
/** The store profile's fields, shared by "add" and "edit". */
import { useTranslations } from "next-intl";
import type { Store } from "@/lib/api/stores";
import { parseKgToGrams } from "@/lib/stores/money";
import { Field, inputCls } from "./ui";

export const emptyStoreForm = {
  name: "",
  contact_email: "",
  contact_phone: "",
  lat: "",
  lng: "",
  daily_capacity: "",
  max_weight_kg: "",
};

export type StoreForm = typeof emptyStoreForm;

export function storeToForm(s: Store): StoreForm {
  return {
    name: s.name,
    contact_email: s.contact_email,
    contact_phone: s.contact_phone ?? "",
    lat: String(s.lat),
    lng: String(s.lng),
    daily_capacity: String(s.daily_capacity),
    max_weight_kg: String(s.max_weight_g / 1000),
  };
}

/** `null` when a field is missing or out of the server's limits. */
export function readStoreForm(f: StoreForm) {
  const name = f.name.trim();
  const contact_email = f.contact_email.trim().toLowerCase();
  const contact_phone = f.contact_phone.trim();
  const lat = Number(f.lat);
  const lng = Number(f.lng);
  const daily_capacity = Number(f.daily_capacity);
  const max_weight_g = parseKgToGrams(f.max_weight_kg);
  const placed =
    f.lat.trim() !== "" && f.lng.trim() !== "" && Math.abs(lat) <= 90 && Math.abs(lng) <= 180 && !(lat === 0 && lng === 0);
  if (!name || !/^[^@\s]+@[^@\s]+$/.test(contact_email) || !placed) return null;
  if (!Number.isInteger(daily_capacity) || daily_capacity < 1 || daily_capacity > 10_000) return null;
  if (max_weight_g === null || max_weight_g < 1 || max_weight_g > 1_000_000) return null;
  return { name, contact_email, contact_phone: contact_phone || undefined, lat, lng, daily_capacity, max_weight_g };
}

export function StoreFields({ value, onChange }: { value: StoreForm; onChange: (next: StoreForm) => void }) {
  const t = useTranslations("stores");
  const set = (key: keyof StoreForm) => (e: { target: { value: string } }) => onChange({ ...value, [key]: e.target.value });
  return (
    <div className="grid grid-cols-1 gap-3 sm:grid-cols-2">
      <Field label={t("fieldName")} className="sm:col-span-2">
        <input className={inputCls} value={value.name} onChange={set("name")} maxLength={200} required />
      </Field>
      <Field label={t("fieldEmail")} hint={t("fieldEmailHint")} className="sm:col-span-2">
        <input className={inputCls} type="email" dir="ltr" value={value.contact_email} onChange={set("contact_email")} required />
      </Field>
      <Field label={t("fieldPhone")} className="sm:col-span-2">
        <input className={inputCls} type="tel" dir="ltr" value={value.contact_phone} onChange={set("contact_phone")} maxLength={32} />
      </Field>
      <Field label={t("fieldLat")}>
        <input className={inputCls} inputMode="decimal" dir="ltr" value={value.lat} onChange={set("lat")} required />
      </Field>
      <Field label={t("fieldLng")}>
        <input className={inputCls} inputMode="decimal" dir="ltr" value={value.lng} onChange={set("lng")} required />
      </Field>
      <Field label={t("fieldCapacity")}>
        <input className={inputCls} inputMode="numeric" dir="ltr" value={value.daily_capacity} onChange={set("daily_capacity")} required />
      </Field>
      <Field label={t("fieldMaxWeight")}>
        <input className={inputCls} inputMode="decimal" dir="ltr" value={value.max_weight_kg} onChange={set("max_weight_kg")} required />
      </Field>
    </div>
  );
}
