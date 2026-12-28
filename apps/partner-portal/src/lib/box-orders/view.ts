/**
 * Words, dates, money and request bodies for Box Orders. Pure.
 * The partner and admin portals each keep a copy of this file.
 */

export interface Address {
  line1: string;
  line2?: string | null;
  barangay?: string | null;
  city: string;
  province: string;
  postal_code: string;
  country_code: string;
}

export type OrderState =
  | "packing_ordered" | "with_customer" | "shipped" | "packing_failed" | "cancelled" | "closed";

export interface PriceRow { label: string; note: string; amount_cents: number }

/** How packing or a box is paid. Absent from an older server. */
export interface Payment {
  method: "cash" | "card";
  status: "due" | "waiting" | "paid" | "not_paid" | "refunded";
  amount_cents: number;
  pay_until: string | null;
}

export interface OrderBox {
  id: string;
  size_id: string;
  size_name: string;
  credit_cents: number;
  shipment_id: string | null;
  tracking_number: string | null;
  payment?: Payment | null;
}

export interface BoxOrder {
  id: string;
  state: OrderState;
  carrier_id: string;
  carrier_name: string;
  origin_name: string;
  currency: string;
  has_packing: boolean;
  taken_off_shipping: boolean;
  customer_name: string;
  customer_phone: string;
  address: Address;
  visit_on: string | null;
  price_holds_until: string | null;
  created_at: string;
  packing: {
    total_cents: number;
    rows: PriceRow[];
    shipment_id: string | null;
    tracking_number: string | null;
    status: string;
    payment?: Payment | null;
  } | null;
  boxes: OrderBox[];
  can_ready: boolean;
  can_cancel: boolean;
  can_close: boolean;
}

export interface PackingSize {
  id: string;
  name: string;
  dimensions: string;
  max_weight_kg: number;
  box_cents: number;
  shipping_from_cents: number;
  /** Comes off at pickup. Absent from an older server. */
  refund_cents?: number;
}

export interface PackingPartner {
  carrier_id: string;
  carrier_name: string;
  rate_version: number;
  currency: string;
  origin_name: string;
  transit_days: string;
  taken_off_shipping: boolean;
  delivery_fee_cents: number;
  sizes: PackingSize[];
  extras: { id: string; name: string; description: string; unit_cents: number }[];
}

export interface Price {
  amount_cents: number;
  currency: string;
  gross_cents: number;
  rows: PriceRow[];
  tier_discount_cents?: number;
  points_discount_cents?: number;
  price_held: boolean;
  transit_days: string;
}

export const MAX_BOXES = 20;
export const MAX_DAYS_AHEAD = 60;

const STATES: Record<OrderState, string> = {
  packing_ordered: "Packing ordered",
  with_customer:   "Packing with customer",
  shipped:         "All boxes sent",
  packing_failed:  "Packing delivery failed",
  cancelled:       "Cancelled",
  closed:          "Closed",
};

export const ORDER_STATES = Object.keys(STATES) as OrderState[];
export const stateLabel = (s: string) => STATES[s as OrderState] ?? "Unknown";

export function money(cents: number, currency: string): string {
  try {
    return new Intl.NumberFormat("en", { style: "currency", currency }).format(cents / 100);
  } catch {
    return `${currency} ${(cents / 100).toFixed(2)}`;
  }
}

/** The company currency named by the login token, else PHP. Decoded only, never verified. */
export function companyCurrency(token: string | null | undefined): string {
  try {
    const b64 = (token?.split(".")[1] ?? "").replace(/-/g, "+").replace(/_/g, "/");
    const claims = JSON.parse(atob(b64.padEnd(Math.ceil(b64.length / 4) * 4, "="))) as { currency?: unknown };
    return typeof claims.currency === "string" && /^[A-Z]{3}$/.test(claims.currency) ? claims.currency : "PHP";
  } catch {
    return "PHP";
  }
}

export const backAtPickup = (cents: number, currency: string) => `${money(cents, currency)} back at pickup`;

/** What the chosen boxes give back at pickup, one line per size. */
export function refundLines(offer: PackingPartner, counts: Record<string, number>): string[] {
  if (offer.taken_off_shipping) return [];
  return offer.sizes
    .filter((s) => (s.refund_cents ?? 0) > 0 && (counts[s.id] ?? 0) > 0)
    .map((s) => `${s.name}: ${backAtPickup(s.refund_cents as number, offer.currency)} for each box.`);
}

/** True when an ordered box gives money back, as opposed to all of it being taken off. */
export const hasRefund = (order: Pick<BoxOrder, "taken_off_shipping" | "boxes">) =>
  !order.taken_off_shipping && order.boxes.some((b) => b.credit_cents > 0);

// ── Days ─────────────────────────────────────────────────────────────────────
// A day is "YYYY-MM-DD" where the parcel starts: UAE is UTC+4, elsewhere UTC+8.

const HOUR = 3_600_000;

function dayAt(country: string, now: Date, daysAhead: number): string {
  const offset = country.trim().toUpperCase() === "AE" ? 4 : 8;
  return new Date(now.getTime() + offset * HOUR + daysAhead * 24 * HOUR).toISOString().slice(0, 10);
}

export const localDay = (country: string, now = new Date()) => dayAt(country, now, 0);
export const latestDay = (country: string, now = new Date()) => dayAt(country, now, MAX_DAYS_AHEAD);

export function dayProblem(day: string, country: string, now = new Date()): string | null {
  if (!/^\d{4}-\d{2}-\d{2}$/.test(day)) return "Choose a day.";
  if (day < localDay(country, now) || day > latestDay(country, now)) {
    return `Choose a day from today to ${MAX_DAYS_AHEAD} days ahead.`;
  }
  return null;
}

const MONTHS = ["Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec"];

/** A date-only value is shown as written; a time is shown in the reader's day. */
export function formatDay(value: string | null | undefined): string {
  if (!value) return "—";
  const m = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value);
  if (m) return `${Number(m[3])} ${MONTHS[Number(m[2]) - 1]} ${m[1]}`;
  const d = new Date(value);
  return Number.isNaN(d.getTime()) ? value : `${d.getDate()} ${MONTHS[d.getMonth()]} ${d.getFullYear()}`;
}

export function boxesText(boxes: { size_name: string }[]): string {
  const counts = new Map<string, number>();
  for (const b of boxes) counts.set(b.size_name, (counts.get(b.size_name) ?? 0) + 1);
  return Array.from(counts, ([name, n]) => `${n} x ${name}`).join(", ") || "—";
}

// ── Addresses ────────────────────────────────────────────────────────────────

export const emptyAddress = (country: string): Address => ({
  line1: "", barangay: "", city: "", province: "", postal_code: "", country_code: country,
});

export function cleanAddress(a: Address): Address {
  const out: Address = {
    line1: a.line1.trim(),
    city: a.city.trim(),
    province: a.province.trim(),
    postal_code: a.postal_code.trim(),
    country_code: a.country_code.trim().toUpperCase(),
  };
  if (a.line2?.trim()) out.line2 = a.line2.trim();
  if (a.barangay?.trim()) out.barangay = a.barangay.trim();
  return out;
}

export function addressProblem(a: Address, needProvince: boolean): string | null {
  const c = cleanAddress(a);
  if (c.line1.length < 5) return "Enter the street address (at least 5 characters).";
  if (c.city.length < 2) return "Enter the city.";
  if (needProvince && !c.province) return "Enter the province.";
  if (!/^[A-Z]{2}$/.test(c.country_code)) return "Enter the two-letter country code.";
  return null;
}

export const addressText = (a: Address) =>
  [a.line1, a.line2, a.barangay, a.city, a.province, a.country_code].filter(Boolean).join(", ");

// ── New order ────────────────────────────────────────────────────────────────

export const boxLines = (counts: Record<string, number>) =>
  Object.entries(counts).filter(([, n]) => n > 0).map(([size_id, count]) => ({ size_id, count }));

export const extraLines = (qty: Record<string, number>) =>
  Object.entries(qty).filter(([, n]) => n > 0).map(([id, n]) => ({ id, qty: n }));

export const boxTotal = (counts: Record<string, number>) =>
  boxLines(counts).reduce((sum, l) => sum + l.count, 0);

/** Boxes, extras and delivery: what is paid for the packing. */
export function packingTotalCents(
  offer: PackingPartner, counts: Record<string, number>, qty: Record<string, number>,
): number {
  const boxes = offer.sizes.reduce((sum, s) => sum + s.box_cents * (counts[s.id] ?? 0), 0);
  const extras = offer.extras.reduce((sum, e) => sum + e.unit_cents * (qty[e.id] ?? 0), 0);
  return boxes + extras + offer.delivery_fee_cents;
}

/** The parts of an offer, or of a saved rate card, that an order names. */
export type OrderSource = Pick<PackingPartner, "carrier_id" | "origin_name" | "currency" | "rate_version">
  & Partial<PackingPartner>;

export interface CreateForm {
  offer: OrderSource;
  hasPacking: boolean;
  counts: Record<string, number>;
  qty: Record<string, number>;
  visitOn: string;
  name: string;
  phone: string;
  email: string;
  address: Address;
}

export function buildCreate(f: CreateForm) {
  const { offer } = f;
  return {
    carrier_id: offer.carrier_id,
    origin_name: offer.origin_name,
    currency: offer.currency,
    rate_version: offer.rate_version,
    has_packing: f.hasPacking,
    boxes: boxLines(f.counts),
    extras: f.hasPacking ? extraLines(f.qty) : [],
    visit_on: f.hasPacking ? f.visitOn : null,
    address: cleanAddress(f.address),
    customer_name: f.name.trim(),
    customer_phone: f.phone.trim(),
    ...(f.email.trim() ? { customer_email: f.email.trim() } : {}),
    expected_total_cents: f.hasPacking ? packingTotalCents(offer as PackingPartner, f.counts, f.qty) : 0,
  };
}

export type CreateBody = ReturnType<typeof buildCreate> & { idempotency_key: string };

export interface RateCardLike {
  version?: number;
  box_sizes: { id: string; name: string }[];
  sea_cargo: { origin: string; currency: string; prices: Record<string, number> }[];
}

/** Where a saved rate card ships from in this currency, and which sizes it prices there. */
export function originsIn(card: RateCardLike, currency: string) {
  return card.sea_cargo
    .filter((row) => row.currency === currency)
    .map((row) => ({
      origin_name: row.origin,
      sizes: card.box_sizes.filter((s) => (row.prices[s.id] ?? 0) > 0),
    }))
    .filter((o) => o.sizes.length > 0);
}

// ── Ready ────────────────────────────────────────────────────────────────────

export function kgToGrams(input: string): number | null {
  if (!/^\d+(\.\d+)?$/.test(input.trim())) return null;
  const grams = Math.round(Number(input) * 1000);
  return grams > 0 && grams <= 1_000_000 ? grams : null;
}

/** Pesos as typed, in cents. Undefined = left empty; null = not an amount. */
export function declaredCents(input: string): number | null | undefined {
  const text = input.trim();
  if (!text) return undefined;
  const m = /^(\d{1,9})(?:\.(\d{1,2}))?$/.exec(text);
  return m ? Number(m[1]) * 100 + Number((m[2] ?? "").padEnd(2, "0")) : null;
}

export interface ReadyForm {
  boxIds: string[];
  mode: "sea" | "air";
  visitOn: string;
  weights: Record<string, string>;
  otherPickup: boolean;
  pickup: Address;
  recipientName: string;
  recipientPhone: string;
  destination: Address;
  description: string;
  /** For customs, in pesos. Optional. */
  declaredValue: string;
}

/** Null while something needed for a price is missing. `originCountry` is the order's. */
export function buildPriceBody(f: ReadyForm, originCountry: string, now = new Date()) {
  const weights = f.boxIds.map((id) => kgToGrams(f.weights[id] ?? ""));
  if (!f.boxIds.length || weights.some((w) => w === null)) return null;
  const declared = declaredCents(f.declaredValue);
  if (declared === null) return null;
  if (f.otherPickup && addressProblem(f.pickup, false)) return null;
  const from = f.otherPickup ? f.pickup.country_code : originCountry;
  if (dayProblem(f.visitOn, from, now) || addressProblem(f.destination, true)) return null;
  return {
    box_ids: f.boxIds,
    freight_mode: f.mode,
    visit_on: f.visitOn,
    ...(f.otherPickup ? { pickup_address: cleanAddress(f.pickup) } : {}),
    weights_grams: weights as number[],
    destination: cleanAddress(f.destination),
    ...(declared === undefined ? {} : { declared_value_cents: declared }),
  };
}

export type PriceBody = NonNullable<ReturnType<typeof buildPriceBody>>;

export function buildReadyBody(price: PriceBody, f: ReadyForm, expectedFeeCents: number) {
  return {
    ...price,
    recipient_name: f.recipientName.trim(),
    recipient_phone: f.recipientPhone.trim(),
    description: f.description.trim(),
    expected_fee_cents: expectedFeeCents,
  };
}

export type ReadyBody = ReturnType<typeof buildReadyBody> & { idempotency_key: string };

// ── Retries and refusals ─────────────────────────────────────────────────────

/** One key per distinct request, so that trying again cannot book twice. */
export function keyFor(
  store: { current: { print: string; key: string } | null },
  request: object,
  make: () => string = () => crypto.randomUUID(),
): string {
  const print = JSON.stringify(request);
  if (store.current?.print !== print) store.current = { print, key: make() };
  return store.current.key;
}

export interface Failure { code?: string; status?: number; message?: string }

const CODES = ["PRICE_CHANGED", "PARTNER_UNAVAILABLE", "BOX_ALREADY_SENT", "NOT_READY"] as const;
export type RefusalCode = (typeof CODES)[number];

export function errorCode(e: unknown): RefusalCode | null {
  const { code, message } = (e ?? {}) as Failure;
  return CODES.find((c) => code === c || message?.includes(c)) ?? null;
}

export function errorText(e: unknown): string {
  switch (errorCode(e)) {
    case "PRICE_CHANGED":       return "The price has changed. Check the new price and confirm again.";
    case "PARTNER_UNAVAILABLE": return "This partner cannot take the booking right now.";
    case "BOX_ALREADY_SENT":    return "One of these boxes has already been sent. The order has been reloaded.";
    case "NOT_READY":           return "The packing has not been delivered yet.";
    default:                    return (e as Failure)?.message || "Something went wrong. Try again.";
  }
}
