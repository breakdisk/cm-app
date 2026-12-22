/**
 * OmniDeliv courier payouts — the money side of field-ops.
 *
 * The Finance page showed merchant invoices from the payments service and
 * nothing else, so a courier's earnings, the cash they were holding, and the
 * payout batch itself were all invisible to ops. `POST /admin/payouts/run` had
 * existed with no caller anywhere: the only way to pay a courier was curl.
 *
 * The preview and the run share one rule server-side (`payout_disposition`), so
 * this client never re-derives who gets paid — a screen that disagrees with the
 * money rail about that is worse than a screen showing nothing.
 */
import { authFetch } from "@/lib/auth/auth-fetch";
import { handinErrorMessage } from "@/lib/finance/cash-handins";

const BASE = process.env.NEXT_PUBLIC_API_BASE ?? "";

/** Why a courier is or is not in the next batch. Decided server-side. */
export type Disposition = "pay" | "holding_cash" | "nothing_owed";

export interface PayoutPreviewRow {
  courier_id:      string;
  balance_cents:   number;
  cash_held_cents: number;
  disposition:     Disposition;
  payable_cents:   number;
}

export interface PayoutPreview {
  period:        string;
  rows:          PayoutPreviewRow[];
  payable_cents: number;
}

export interface PayoutRunResult {
  period:                string;
  batch:                 string;
  paid_cents:            number;
  paid:                  [string, number][];
  skipped_holding_cash:  [string, number][];
  skipped_nothing_owed:  string[];
  /** The ledger write failed. Unpaid, and must be retried. */
  failed:                string[];
}

async function okJson(r: Response) {
  const j = await r.json().catch(() => ({}));
  if (!r.ok) {
    if (r.status === 403) throw new Error("You need the payments:read permission.");
    throw new Error(j?.error?.message ?? j?.message ?? `HTTP ${r.status}`);
  }
  return j;
}

export async function fetchPayoutPreview(period?: string): Promise<PayoutPreview> {
  const q = period ? `?period=${encodeURIComponent(period)}` : "";
  return okJson(await authFetch(`${BASE}/v1/field-ops/admin/payouts/preview${q}`));
}

/**
 * Run the batch. Irreversible: it writes payout entries to courier ledgers.
 *
 * `period` is sent explicitly rather than letting the server default, so the
 * batch that runs is the one the operator was looking at — the preview and the
 * run must not straddle a week boundary between the two clicks.
 */
export async function runPayout(period: string): Promise<PayoutRunResult> {
  return okJson(
    await authFetch(`${BASE}/v1/field-ops/admin/payouts/run`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ period }),
    }),
  );
}

export interface CashHandin {
  id:              string;
  courier_id:      string;
  courier_name:    string;
  amount_cents:    number;
  reference:       string | null;
  declared_at:     string;
  cash_held_cents: number;
}

export interface CashHolder {
  courier_id:      string;
  courier_name:    string;
  cash_held_cents: number;
  has_pending:     boolean;
}

export interface CashHandins {
  handins: CashHandin[];
  holding: CashHolder[];
}

async function handinJson(r: Response) {
  if (!r.ok) throw new Error(handinErrorMessage(r.status));
  return r.json();
}

function postJson(path: string, body: unknown): Promise<Response> {
  return authFetch(`${BASE}${path}`, {
    method: "POST",
    headers: { "Content-Type": "application/json" },
    body: JSON.stringify(body),
  });
}

/** `null` when field-ops does not have hand-ins yet, so the section is hidden. */
export async function fetchCashHandins(): Promise<CashHandins | null> {
  const r = await authFetch(`${BASE}/v1/field-ops/admin/cash-handins?status=pending`);
  if (r.status === 404) return null;
  return handinJson(r);
}

export async function confirmHandin(id: string, receivedCents: number): Promise<void> {
  await handinJson(
    await postJson(`/v1/field-ops/admin/cash-handins/${id}/confirm`, { received_cents: receivedCents }),
  );
}

export async function rejectHandin(id: string, note: string): Promise<void> {
  await handinJson(await postJson(`/v1/field-ops/admin/cash-handins/${id}/reject`, { note }));
}

/** `idempotencyId` stays the same across retries of one form, so cash is counted once. */
export async function recordCash(
  courierId: string,
  receivedCents: number,
  reference: string,
  idempotencyId: string,
): Promise<void> {
  await handinJson(
    await postJson(`/v1/field-ops/admin/couriers/${courierId}/cash-handins`, {
      received_cents: receivedCents,
      reference: reference.trim() || null,
      idempotency_id: idempotencyId,
    }),
  );
}
