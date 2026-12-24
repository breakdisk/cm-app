/**
 * Ops actions on stuck delivery orders: omnideliv for the orders, field-ops for
 * what couriers report. The two are separate services, so each list loads and
 * fails on its own.
 */
import { authFetch } from "@/lib/auth/auth-fetch";
import {
  cancelOutcome, loadError, reofferOutcome, reportOutcome, resolveOutcome,
  type OrderFacts, type Outcome, type Resolution,
} from "@/lib/omnideliv-orders/view";

const BASE = process.env.NEXT_PUBLIC_API_BASE ?? "";

export const MAX_TEXT = 500;

export interface EscalatedOrder extends OrderFacts {
  id:                string;
  placed_at:         string;
  escalated_at:      string;
  minutes_waiting:   number;
  grand_total_cents: number;
  cod_amount_cents?: number;
  stops_total:       number;
  vendor_names:      string;
  last_reoffered_at: string | null;
}

export interface HeldOrder extends OrderFacts {
  id:                      string;
  placed_at:               string;
  held_since:              string;
  minutes_held:            number;
  /** No claim time was recorded, so the age counts from `placed_at`. */
  held_since_is_placed_at: boolean;
  grand_total_cents:       number;
  cod_amount_cents?:       number;
  stops_total:             number;
  vendor_names:            string;
  exception_open:          boolean;
}

export interface CourierReport {
  id:                string;
  assignment_id:     string;
  courier_id:        string;
  // Absent until field-ops with these fields is deployed.
  courier_name?:     string;
  external_ref?:     string;
  product?:          string;
  reason:            string;
  note:              string | null;
  goods_disposition: string | null;
  capture_lat:       number | null;
  capture_lng:       number | null;
  device_timestamp:  string | null;
  server_timestamp:  string;
}

export type ListResult<T> = { rows: T[] } | { error: ReturnType<typeof loadError> };

async function list<T>(path: string): Promise<ListResult<T>> {
  try {
    const r = await authFetch(`${BASE}${path}`);
    if (!r.ok) return { error: loadError(r.status) };
    const body: unknown = await r.json();
    return Array.isArray(body) ? { rows: body as T[] } : { error: loadError(r.status) };
  } catch {
    return { error: loadError(null) };
  }
}

export const fetchEscalatedOrders = () => list<EscalatedOrder>("/v1/omnideliv/admin/orders/escalated");
export const fetchHeldOrders = () => list<HeldOrder>("/v1/omnideliv/admin/orders/held");
export const fetchCourierReports = () => list<CourierReport>("/v1/field-ops/admin/exceptions");

/** The services answer errors as JSON, plain text or nothing, so read text. */
async function post(path: string, body?: unknown): Promise<[number | null, string]> {
  try {
    const r = await authFetch(`${BASE}${path}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: body === undefined ? undefined : JSON.stringify(body),
    });
    return [r.status, await r.text().catch(() => "")];
  } catch {
    return [null, ""];
  }
}

export async function reofferOrder(id: string): Promise<Outcome> {
  return reofferOutcome(...(await post(`/v1/omnideliv/admin/orders/${id}/reoffer`)));
}

export async function cancelOrder(id: string, reason: string): Promise<Outcome> {
  return cancelOutcome(...(await post(`/v1/omnideliv/admin/orders/${id}/cancel`, { reason })));
}

export async function reportCourier(orderId: string, note: string): Promise<Outcome> {
  const res = await post(`/v1/field-ops/admin/jobs/${orderId}/report`, { product: "omnideliv", note: note || null });
  return reportOutcome(...res);
}

export async function resolveReport(id: string, resolution: Resolution, note: string): Promise<Outcome> {
  const res = await post(`/v1/field-ops/admin/exceptions/${id}/resolve`, { resolution, note: note || null });
  return resolveOutcome(resolution, ...res);
}
