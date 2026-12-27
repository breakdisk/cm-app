"use client";
import { createApiClient } from "./client";

// ── Box size config ────────────────────────────────────────────────────────────

export interface BoxSize {
  id: string;           // stable slug, unique per carrier — e.g. "jumbo", "bulilit"
  name: string;         // display label — e.g. "Jumbo", "Bulilit"
  dimensions: string;   // e.g. '61×61×61 cm'
  max_weight_kg: number;
  sort_order: number;
}

// ── Bundle config ──────────────────────────────────────────────────────────────

export interface BoxBundleItem {
  size_id: string;
  quantity: number;
}

export type BundleScope = "sea" | "air" | "both";

export interface BoxBundle {
  id: string;
  name: string;
  description: string;
  items: BoxBundleItem[];
  currency: string;     // ISO 4217 — currency the bundle price is quoted in
  price_usd: number;    // amount in `currency` (field name kept for compat)
  valid_for: BundleScope;
  notes: string;
}

// ── Rate table types ───────────────────────────────────────────────────────────

// prices is keyed by BoxSize.id — columns are fully dynamic, driven by box_sizes
export interface SeaCargoRate {
  origin: string;
  transit_days: string;
  currency: string;     // ISO 4217 — native currency for this origin
  prices: Record<string, number>;
}

export interface AirCargoZone {
  zone_name: string;
  origins: string;
  currency: string;     // ISO 4217 — currency rate_per_kg and dist. surcharge are quoted in
  rate_per_kg_usd: number;   // amount in `currency` (field name kept for compat)
  distance_surcharge_per_km: number;
  transit_days: string;
}

export interface AirCargoFixed {
  currency: string;     // ISO 4217 — currency for awb_fee, thc, customs_clearance
  awb_fee_usd: number;          // amount in `currency`
  fuel_surcharge_pct: number;   // percentage — currency-agnostic
  thc_usd: number;              // amount in `currency`
  customs_clearance_usd: number;// amount in `currency`
  min_weight_kg: number;
  volumetric_divisor: number;
}

// prices keyed by BoxSize.id — currency set at rate-card level via ph_delivery_currency
export interface PhDeliveryZone {
  zone_code: string;
  zone_name: string;
  coverage: string;
  prices: Record<string, number>;
  transit_days: string;
}

// Maps a recipient province or city name → PH delivery zone code
// Used by the quote calculator and the public /balikbayan-quote API
export interface PhProvinceZoneEntry {
  province: string;   // province or city name — matched case-insensitively
  zone_code: string;  // must match a PhDeliveryZone.zone_code
}

export type VolumetricGroupName = "Manila" | "Luzon" | "Visayas" | "Mindanao" | "Islands";

export interface VolumetricGroup {
  group: VolumetricGroupName;
  currency: string;     // ISO 4217 — currency for base_rate, rate_per_cbm, min_charge
  divisor: number;
  base_rate_usd: number;       // amount in `currency`
  rate_per_cbm_usd: number;    // amount in `currency`
  min_charge_usd: number;      // amount in `currency`
  surcharge_pct: number;
}

export type AddOnCategory = "insurance" | "crate" | "packing" | "surcharge";
export type AddOnRateType = "fixed" | "percent" | "per_kg" | "per_day";

export interface AddOnService {
  id: string;
  name: string;
  category: AddOnCategory;
  currency: string;     // ISO 4217 — currency for rate and min_charge (ignored for percent type)
  rate: number;
  rate_type: AddOnRateType;
  min_charge: number;
  description: string;
}

// ── Packing (empty boxes delivered first) ─────────────────────────────────────

/** Amounts in major units of `currency`, like the other prices on the card. */
export interface PackingSettings {
  currency: string;
  box_prices: Record<string, number>;   // by BoxSize.id; absent = not sold
  delivery_fee: number;
  taken_off_shipping: boolean;
  /** Per box size: comes off what the customer pays at pickup. Absent = none. */
  refunds?: Record<string, number>;
  /** Editor only, never sent: false keeps typed refunds without applying them. */
  refund_chosen?: boolean;
}

// ── Root document ──────────────────────────────────────────────────────────────

export interface BalikbayanRates {
  carrier_id: string;
  box_sizes: BoxSize[];
  sea_cargo: SeaCargoRate[];
  air_cargo_zones: AirCargoZone[];
  air_cargo_fixed: AirCargoFixed;
  ph_delivery_zones: PhDeliveryZone[];
  ph_delivery_currency: string;          // ISO 4217 — currency for all ph_delivery_zones prices (default: "PHP")
  province_zone_map: PhProvinceZoneEntry[];  // province / city → zone_code lookup table
  volumetric_groups: VolumetricGroup[];
  bundles: BoxBundle[];
  addons: AddOnService[];
  /** Null or absent = this partner sells no packing. */
  packing?: PackingSettings | null;
  /** The partner accepts level discounts and pays for them. Absent = off. */
  member_discounts?: boolean;
  updated_at: string;
  /** Version of the saved card; absent when nothing is saved. Sent back on save. */
  version?: number;
}

// ── API ────────────────────────────────────────────────────────────────────────

export const balikbayanRatesApi = {
  /** Null means nothing is saved yet (404). Every other failure is thrown. */
  async get(carrierId: string): Promise<BalikbayanRates | null> {
    try {
      const { data } = await createApiClient().get<BalikbayanRates>(
        `/v1/carriers/${carrierId}/balikbayan-rates`,
      );
      return data;
    } catch (e) {
      if ((e as { status?: number }).status === 404) return null;
      throw e;
    }
  },

  /** `version` is the one that was loaded, 0 when none. 409 = saved by someone else since. */
  async save(
    carrierId: string,
    rates: Omit<BalikbayanRates, "carrier_id" | "updated_at" | "version">,
    version: number,
  ): Promise<BalikbayanRates> {
    const { data } = await createApiClient().put<BalikbayanRates>(
      `/v1/carriers/${carrierId}/balikbayan-rates`,
      { ...rates, version },
    );
    return data;
  },
};
