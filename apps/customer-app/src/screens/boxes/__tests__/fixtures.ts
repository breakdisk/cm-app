import type { BoxOrder, PackingPartner } from '../../../services/api/boxOrders';

export const PARTNER: PackingPartner = {
  carrier_id: 'c1', carrier_name: 'Atlas', rate_version: 3, currency: 'AED', origin_name: 'UAE',
  transit_days: '30–45', taken_off_shipping: true, delivery_fee_cents: 1_000,
  sizes: [{ id: 'jumbo', name: 'Jumbo', dimensions: '60×60×60', max_weight_kg: 80, box_cents: 2_500, shipping_from_cents: 30_000 }],
  extras: [{ id: 'tape', name: 'Tape', description: '', unit_cents: 500 }],
};

export const ORDER: BoxOrder = {
  id: 'o1', state: 'with_customer', carrier_id: 'c1', carrier_name: 'Atlas', origin_name: 'UAE', currency: 'AED',
  has_packing: true, taken_off_shipping: true, customer_name: 'Ana', customer_phone: '+971501234567',
  address: { line1: '12 Marina Walk', city: 'Dubai', province: 'Dubai', postal_code: '00000', country_code: 'AE' },
  visit_on: null, price_holds_until: '2027-01-24T00:00:00Z', created_at: '2026-12-25T08:00:00Z',
  packing: { total_cents: 6_500, rows: [{ label: '2 × Jumbo box', note: '', amount_cents: 6_500 }], shipment_id: 'p1', tracking_number: 'PK-1', status: 'delivered' },
  boxes: [
    { id: 'b1', size_id: 'jumbo', size_name: 'Jumbo', credit_cents: 2_750, shipment_id: null, tracking_number: null },
    { id: 'b2', size_id: 'jumbo', size_name: 'Jumbo', credit_cents: 2_750, shipment_id: null, tracking_number: null },
  ],
  can_ready: true, can_cancel: false, can_close: true,
};

export const refusal = (code: string, extra: object = {}) =>
  Object.assign(new Error(code), { status: 409, data: { error: { code }, ...extra } });
