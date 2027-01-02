/** Points customers used on this partner's boxes (order-intake), owed to the partner. */
import { createApiClient } from "./client";

export interface PointsBooking {
  shipment_id: string;
  tracking_number: string;
  picked_up_at: string;
  points_cents: number;
}

export interface PointsEntry {
  carrier_id: string;
  currency: string;
  total_cents: number;
  bookings: PointsBooking[];
}

/** One group per currency, bookings by pickup time. */
export function byCurrency(entries: PointsEntry[]) {
  const groups = new Map<string, { currency: string; total_cents: number; bookings: PointsBooking[] }>();
  for (const e of entries) {
    const g = groups.get(e.currency) ?? { currency: e.currency, total_cents: 0, bookings: [] };
    g.total_cents += e.total_cents;
    g.bookings.push(...e.bookings);
    groups.set(e.currency, g);
  }
  return [...groups.values()]
    .sort((a, b) => a.currency.localeCompare(b.currency))
    .map((g) => ({ ...g, bookings: g.bookings.sort((a, b) => Date.parse(a.picked_up_at) - Date.parse(b.picked_up_at)) }));
}

/** The pickup date in the zone the server counts that currency's month in. */
export function pickupDate(iso: string, currency: string, locale: string): string {
  const timeZone = currency === "AED" ? "Asia/Dubai" : currency === "PHP" ? "Asia/Manila" : "UTC";
  return new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeZone }).format(new Date(iso));
}

export async function getPointsOwed(month: string): Promise<PointsEntry[]> {
  const params = new URLSearchParams({ month });
  const { data } = await createApiClient().get<{ partners?: PointsEntry[] }>(`/v1/box-orders/points-owed?${params}`);
  return data.partners ?? [];
}
