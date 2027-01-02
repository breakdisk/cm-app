/** Partners' prices for a box: `POST /v1/shipments/box-offers`. */
import { getOrderClient } from './client';
import type { PriceRequest } from './price';

/** The price request, with the cities, the province and the box sizes filled in. */
export type BoxOfferRequest = PriceRequest;

export interface BoxOffer {
  carrier_id: string;
  carrier_name: string;
  origin_name: string;
  rate_version: number;
  currency: string;
  transit_days: string;
  total_cents: number;
  rows: { label: string; note: string; amount_cents: number }[];
  /** The partner takes the customer's level discount. Absent from an older server. */
  member_discounts?: boolean;
}

export type BoxOfferReason = 'needs_size' | 'too_big' | 'route' | 'zone' | 'size' | 'currency';

export interface BoxOffers {
  /** False: the company has no partner rates, so the usual price applies. */
  has_rates: boolean;
  offers: BoxOffer[];
  reason: BoxOfferReason | null;
}

export async function getBoxOffers(request: BoxOfferRequest): Promise<BoxOffers> {
  try {
    const { data } = await getOrderClient().post<BoxOffers>('/v1/shipments/box-offers', request);
    if (typeof data?.has_rates !== 'boolean' || !Array.isArray(data.offers)) {
      throw new Error('No offers in the answer');
    }
    return data;
  } catch (error: any) {
    // A server from before partner prices.
    if (error?.status === 404 || error?.status === 405) return { has_rates: false, offers: [], reason: null };
    throw error;
  }
}
