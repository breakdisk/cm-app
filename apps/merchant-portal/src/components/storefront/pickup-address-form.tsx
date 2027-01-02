"use client";
import { useState } from "react";

import { connectorsApi, type ShopPickupAddress } from "@/lib/api/storefront";

const EMPTY: ShopPickupAddress = { line1: "", city: "", province: "", postal_code: "", country_code: "" };

const FIELDS: { key: keyof ShopPickupAddress; label: string; placeholder: string; wide?: boolean }[] = [
  { key: "line1",        label: "Street address",      placeholder: "Unit, building, street", wide: true },
  { key: "city",         label: "City",                placeholder: "Makati" },
  { key: "province",     label: "Province or emirate", placeholder: "Metro Manila" },
  { key: "postal_code",  label: "Postal code",         placeholder: "1200" },
  { key: "country_code", label: "Country code",        placeholder: "PH" },
];

const FIELD =
  "w-full rounded-lg border border-white/10 bg-white/5 px-3 py-2 text-sm text-white " +
  "placeholder:text-white/25 focus:border-cyan-400/50 focus:outline-none";

export function PickupAddressForm({
  platform,
  current,
  onSaved,
}: {
  platform: string;
  current:  ShopPickupAddress | null;
  onSaved:  () => void;
}) {
  const [address, setAddress] = useState<ShopPickupAddress>({ ...EMPTY, ...current });
  const [saving, setSaving] = useState(false);
  const [err, setErr] = useState<string | null>(null);

  async function save(e: React.FormEvent) {
    e.preventDefault();
    setSaving(true);
    setErr(null);
    try {
      await connectorsApi.setPickupAddress(platform, {
        // Keeps what this form does not show, such as a second address line.
        ...address,
        line1:        address.line1.trim(),
        city:         address.city.trim(),
        province:     address.province.trim(),
        postal_code:  address.postal_code.trim(),
        country_code: address.country_code.trim().toUpperCase(),
      });
      onSaved();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "The address could not be saved.");
      setSaving(false);
    }
  }

  return (
    <form onSubmit={(e) => void save(e)} className="mt-3 grid gap-3 sm:grid-cols-2">
      {FIELDS.map((f) => (
        <div key={f.key} className={f.wide ? "sm:col-span-2" : ""}>
          <label htmlFor={`pickup-${platform}-${f.key}`} className="mb-1 block text-xs text-white/60">
            {f.label}
          </label>
          <input
            id={`pickup-${platform}-${f.key}`}
            className={FIELD}
            placeholder={f.placeholder}
            maxLength={f.key === "country_code" ? 2 : 200}
            value={address[f.key]}
            onChange={(e) => setAddress((a) => ({ ...a, [f.key]: e.target.value }))}
            required
          />
        </div>
      ))}
      {err && (
        <p role="alert" className="text-xs text-rose-300 sm:col-span-2">
          {err}
        </p>
      )}
      <button
        type="submit"
        disabled={saving}
        className="rounded-lg bg-cyan-500/90 px-4 py-2 text-sm font-medium text-[#04121a] hover:bg-cyan-400 disabled:opacity-40 sm:col-span-2 sm:justify-self-start"
      >
        {saving ? "Saving…" : "Save pickup address"}
      </button>
    </form>
  );
}
