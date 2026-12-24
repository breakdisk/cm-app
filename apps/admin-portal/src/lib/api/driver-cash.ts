/** Payments: cash drivers hold, and merchant payouts waiting to be confirmed. */
import { authFetch } from "@/lib/auth/auth-fetch";

const BASE = process.env.NEXT_PUBLIC_API_URL ?? "http://localhost:8000";

export interface DriverCash {
  driver_id:        string;
  balance_cents:    number;
  oldest_unpaid_at: string | null;
}

export interface CodBatch {
  id:          string;
  merchant_id: string;
  cutoff_date: string;
  currency:    string;
  cod_count:   number;
  net_cents:   number;
}

export class CashRequestError extends Error {
  constructor(public status: number) {
    super(`HTTP ${status}`);
  }
}

async function send(path: string, body?: unknown) {
  const r = await authFetch(
    `${BASE}${path}`,
    body === undefined
      ? undefined
      : { method: "POST", headers: { "Content-Type": "application/json" }, body: JSON.stringify(body) },
  );
  if (!r.ok) throw new CashRequestError(r.status);
  return r.json();
}

const request = async <T>(path: string, body?: unknown): Promise<T> => (await send(path, body)).data as T;

/** `currency` is the tenant's; a server that does not say it keeps pesos. */
export async function fetchDriverCash(): Promise<{ rows: DriverCash[]; currency: string }> {
  const body = await send("/v1/driver-cash");
  return { rows: body.data, currency: body.currency ?? "PHP" };
}

export const fetchWaitingBatches = () => request<CodBatch[]>("/v1/cod/batches?status=created");

/** The same `key` on a retry records the cash once. */
export const recordHandIn = (driverId: string, amountCents: number, note: string, key: string) =>
  request<unknown>(`/v1/driver-cash/${driverId}/hand-ins`, {
    amount_cents: amountCents,
    note: note.trim() || null,
    idempotency_key: key,
  });

export const confirmBatch = (batchId: string) => request<unknown>(`/v1/cod/batches/${batchId}/confirm`, {});
