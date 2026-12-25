/** The server's price of a parcel or box: `POST /v1/shipments/price`. */
import { getOrderClient } from './client';

/** The partner offer a box is priced and booked with. */
export interface PartnerChoice {
  carrier_id: string;
  origin_name: string;
  currency: string;
}

export interface PriceRequest {
  service_type: 'standard' | 'express' | 'balikbayan';
  weight_grams: number;
  /** Sides are sent only where a partner's price depends on them. */
  pieces?: { weight_grams: number; length_cm?: number; width_cm?: number; height_cm?: number }[];
  partner?: PartnerChoice;
  origin: { country_code: string; city?: string };
  destination: { country_code: string; city?: string; province?: string };
  freight_mode?: 'sea' | 'air';
  fragile: boolean;
  redeem_points: boolean;
}

export interface Price {
  /** Net: what is charged. */
  amount_cents: number;
  currency: string;
  gross_cents: number;
  rows: { label: string; note: string; amount_cents: number }[];
  tier_discount_cents: number;
  points_discount_cents: number;
  points_spent: number;
  discounts_unavailable?: boolean;
}

export async function getPrice(request: PriceRequest): Promise<Price> {
  const response = await getOrderClient().post<Price>('/v1/shipments/price', request);
  if (typeof response.data?.amount_cents !== 'number') throw new Error('No price in the answer');
  return response.data;
}

/** The new price inside a 409 PRICE_CHANGED refusal of a booking, else null. */
export function changedPrice(error: any): Price | null {
  if (error?.status !== 409 || error.data?.error?.code !== 'PRICE_CHANGED') return null;
  return error.data.price ?? null;
}

export function money(cents: number, currency: string): string {
  const sign = cents < 0 ? '−' : '';
  return `${sign}${currency === 'PHP' ? '₱' : `${currency} `}${(Math.abs(cents) / 100).toFixed(2)}`;
}

/**
 * OFFLINE FALLBACK, the only price the app ever works out itself: the full
 * price without any discount, sent as `expected_fee_cents` with a booking that
 * is queued. The server books lower, or refuses with PRICE_CHANGED if higher.
 * The tariff is known for PHP only; otherwise 0, so it always asks first.
 */
export function offlineFullPriceCents(request: PriceRequest, tenantCurrency: string | null | undefined): number {
  if (tenantCurrency !== null && tenantCurrency !== 'PHP') return 0;
  const over = (grams: number, free: number) => Math.ceil(Math.max(0, grams - free) / 500) * 1_000;
  if (!request.pieces) return 8_500 + over(request.weight_grams, 1_000) + (request.fragile ? 3_000 : 0);
  return request.pieces.reduce((sum, p) => sum + 50_000 + over(p.weight_grams, 25_000), 0)
    + (request.freight_mode === 'air' ? 80_000 : 0);
}
