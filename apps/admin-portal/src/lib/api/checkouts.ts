/**
 * Where customers finish or leave a checkout, and what the company owes
 * partners for points (order-intake).
 */
import { authFetch } from "@/lib/auth/auth-fetch";

const BASE = process.env.NEXT_PUBLIC_API_BASE ?? "";

async function get(path: string) {
  const r = await authFetch(`${BASE}${path}`);
  const j = await r.json().catch(() => ({}));
  if (!r.ok) throw new Error(j?.error?.message ?? j?.message ?? `HTTP ${r.status}`);
  return j;
}

export interface CheckoutScreen {
  screen: string;
  opened: number;
  ordered: number;
  averages: { currency: string; orders: number; average_cents: number }[];
}

export interface PointsEntry {
  carrier_id: string;
  currency: string;
  total_cents: number;
  bookings: { shipment_id: string; tracking_number: string; picked_up_at: string; points_cents: number }[];
}

export const getCheckoutSummary = (): Promise<{ days: number; screens: CheckoutScreen[] }> =>
  get("/v1/shipments/checkout-summary");

export const getPointsOwed = (month: string): Promise<PointsEntry[]> =>
  get(`/v1/box-orders/points-owed?${new URLSearchParams({ month })}`).then((j) => j.partners ?? []);

/** Carrier names by id, whatever their status. */
export const getCarrierNames = (): Promise<Map<string, string>> =>
  get(`/v1/carriers?${new URLSearchParams({ limit: "500" })}`).then(
    (j) => new Map(((j.carriers ?? j.data ?? []) as { id: string; name: string }[]).map((c) => [c.id, c.name])),
  );

/** Fewer opened checkouts than this say nothing about a screen. */
const ENOUGH_OPENED = 200;

export function finishedText(opened: number, ordered: number): string {
  return opened < ENOUGH_OPENED ? "Too few to judge" : `${Math.round((ordered / opened) * 100)}%`;
}

export function byPartner(entries: PointsEntry[], names: Map<string, string>) {
  const rows = new Map<string, PointsEntry[]>();
  for (const e of entries) rows.set(e.carrier_id, [...(rows.get(e.carrier_id) ?? []), e]);
  return [...rows]
    .map(([carrierId, list]) => ({
      carrierId,
      name: names.get(carrierId) ?? carrierId,
      entries: list.sort((a, b) => a.currency.localeCompare(b.currency)),
    }))
    .sort((a, b) => a.name.localeCompare(b.name));
}

/** The pickup date in the zone the server counts that currency's month in. */
export function pickupDate(iso: string, currency: string): string {
  const timeZone = currency === "AED" ? "Asia/Dubai" : currency === "PHP" ? "Asia/Manila" : "UTC";
  return new Intl.DateTimeFormat("en", { dateStyle: "medium", timeZone }).format(new Date(iso));
}
