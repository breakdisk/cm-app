/**
 * Box orders: packing brought first, the box shipped when it is ready.
 * `/v1/box-orders` in order-intake. A server from before them answers 404 or
 * 405, and the app then shows nothing of the feature.
 */
import { getOrderClient } from './client';
import type { Price } from './price';
import type { AddressInput } from './shipments';

export interface PackingSize {
  id: string;
  name: string;
  dimensions: string;
  max_weight_kg: number;
  box_cents: number;
  /** Part of the packing money taken off the cash at pickup; absent is none. */
  refund_cents?: number;
  shipping_from_cents: number;
}

export interface PackingExtra { id: string; name: string; description: string; unit_cents: number }

export interface PackingPartner {
  carrier_id: string;
  carrier_name: string;
  rate_version: number;
  currency: string;
  origin_name: string;
  transit_days: string;
  taken_off_shipping: boolean;
  /** Absent from an older server: cash only. */
  card_available?: boolean;
  delivery_fee_cents: number;
  sizes: PackingSize[];
  extras: PackingExtra[];
}

export type BoxOrderState =
  'packing_ordered' | 'with_customer' | 'shipped' | 'packing_failed' | 'cancelled' | 'closed';

export type PaymentMethod = 'cash' | 'card';

export interface BoxPayment {
  method: PaymentMethod;
  status: 'due' | 'waiting' | 'paid' | 'not_paid' | 'refunded';
  amount_cents: number;
  checkout_url: string | null;
  pay_until: string | null;
}

export interface BoxOrderBox {
  id: string;
  size_id: string;
  size_name: string;
  credit_cents: number;
  shipment_id: string | null;
  tracking_number: string | null;
  payment?: BoxPayment | null;
}

export interface BoxOrder {
  id: string;
  state: BoxOrderState;
  carrier_id: string;
  carrier_name: string;
  origin_name: string;
  currency: string;
  has_packing: boolean;
  taken_off_shipping: boolean;
  customer_name: string;
  customer_phone: string;
  address: AddressInput;
  visit_on: string | null;
  price_holds_until: string;
  created_at: string;
  packing: {
    total_cents: number;
    rows: { label: string; note: string; amount_cents: number }[];
    shipment_id: string | null;
    tracking_number: string | null;
    status: string;
    payment?: BoxPayment | null;
  } | null;
  boxes: BoxOrderBox[];
  can_ready: boolean;
  can_cancel: boolean;
  can_close: boolean;
}

export interface CreateBoxOrderRequest {
  carrier_id: string;
  origin_name: string;
  currency: string;
  rate_version: number;
  has_packing: boolean;
  boxes: { size_id: string; count: number }[];
  extras: { id: string; qty: number }[];
  visit_on: string | null;
  address: AddressInput;
  customer_name?: string;
  customer_phone?: string;
  customer_email?: string;
  expected_total_cents: number;
  payment_method?: PaymentMethod;
  idempotency_key: string;
}

export interface ReadyPriceRequest {
  box_ids: string[];
  freight_mode: 'sea' | 'air';
  visit_on: string;
  pickup_address?: AddressInput;
  destination: AddressInput;
  /** One per box, in the order of `box_ids`. */
  weights_grams: number[];
  declared_value_cents?: number;
  redeem_points?: boolean;
  idempotency_key: string;
}

export interface ReadyRequest extends ReadyPriceRequest {
  recipient_name: string;
  recipient_phone: string;
  description: string;
  expected_fee_cents: number;
  payment_method?: PaymentMethod;
}

export type ReadyPrice = Price & { price_held: boolean; transit_days: string; card_available?: boolean };

const olderServer = (error: any) => error?.status === 404 || error?.status === 405;

/** The code of a refusal (`PRICE_CHANGED`, `NOT_READY`, …), else undefined. */
export const refusalCode = (error: any): string | undefined => error?.data?.error?.code;

/** Null: the server has no box orders. */
export async function getPackingOffers(
  address: { country_code: string; city?: string },
): Promise<PackingPartner[] | null> {
  try {
    const { data } = await getOrderClient().post<{ partners: PackingPartner[] }>(
      '/v1/box-orders/packing-offers', { address },
    );
    if (!Array.isArray(data?.partners)) throw new Error('No partners in the answer');
    return data.partners;
  } catch (error) {
    if (olderServer(error)) return null;
    throw error;
  }
}

/** Null: the server has no box orders. */
export async function listBoxOrders(
  params: { limit?: number; offset?: number } = {},
): Promise<{ data: BoxOrder[]; total: number } | null> {
  try {
    const { data } = await getOrderClient().get<{ data: BoxOrder[]; total: number }>('/v1/box-orders', { params });
    if (!Array.isArray(data?.data)) throw new Error('No orders in the answer');
    return data;
  } catch (error) {
    if (olderServer(error)) return null;
    throw error;
  }
}

export async function getBoxOrder(id: string): Promise<BoxOrder> {
  const { data } = await getOrderClient().get<BoxOrder>(`/v1/box-orders/${id}`);
  if (!Array.isArray(data?.boxes)) throw new Error('No order in the answer');
  return data;
}

export async function createBoxOrder(request: CreateBoxOrderRequest): Promise<BoxOrder> {
  const { data } = await getOrderClient().post<BoxOrder>('/v1/box-orders', request);
  return data;
}

export async function priceReady(id: string, request: ReadyPriceRequest): Promise<ReadyPrice> {
  const { data } = await getOrderClient().post<ReadyPrice>(`/v1/box-orders/${id}/ready/price`, request);
  if (typeof data?.amount_cents !== 'number') throw new Error('No price in the answer');
  return data;
}

/** The answer's shape is not relied on: the order is read again for tracking numbers. */
export async function sendReady(id: string, request: ReadyRequest): Promise<void> {
  await getOrderClient().post(`/v1/box-orders/${id}/ready`, request);
}

/** Turns a card payment still waiting into cash. Refused with `ALREADY_PAID` if it arrived. */
export async function payWithCash(id: string, shipmentId: string): Promise<BoxOrder> {
  const { data } = await getOrderClient().post<BoxOrder>(`/v1/box-orders/${id}/pay-cash`, { shipment_id: shipmentId });
  if (!Array.isArray(data?.boxes)) throw new Error('No order in the answer');
  return data;
}

export async function cancelBoxOrder(id: string): Promise<void> {
  await getOrderClient().post(`/v1/box-orders/${id}/cancel`, {});
}

export async function closeBoxOrder(id: string): Promise<void> {
  await getOrderClient().post(`/v1/box-orders/${id}/close`, {});
}
