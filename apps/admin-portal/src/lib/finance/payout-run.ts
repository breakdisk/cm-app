/** Reading and wording the result of a courier payout run. */

/** `PayoutRunResponse` in field-ops: every list is sent as a count. */
export interface PayoutRunResult {
  period:               string;
  batch:                string;
  paid_count:           number;
  paid_cents:           number;
  skipped_holding_cash: number;
  skipped_nothing_owed: number;
  /** The ledger write failed. Unpaid, and must be retried. */
  failed_count:         number;
}

export type PayoutRunOutcome =
  | { kind: "done"; result: PayoutRunResult }
  | { kind: "refused"; message: string }
  | { kind: "unknown" };

/** `status` is null when no response arrived. */
export function readPayoutRun(status: number | null, body: unknown): PayoutRunOutcome {
  // A timeout or server error can follow ledger writes that already happened.
  if (status === null || status === 408 || status >= 500) return { kind: "unknown" };
  if (status === 403) {
    return { kind: "refused", message: "You need the payments:reconcile permission. Nothing was paid." };
  }
  if (status >= 400) {
    return { kind: "refused", message: "The server refused the payout run. Nothing was paid." };
  }
  return isResult(body) ? { kind: "done", result: body } : { kind: "unknown" };
}

function isResult(body: unknown): body is PayoutRunResult {
  if (typeof body !== "object" || body === null) return false;
  const b = body as Record<string, unknown>;
  return ["paid_count", "paid_cents", "failed_count"].every((k) => typeof b[k] === "number");
}

export function describePayoutRun(o: PayoutRunOutcome): { tone: "success" | "warning" | "error"; text: string } {
  if (o.kind === "refused") return { tone: "error", text: o.message };
  if (o.kind === "unknown") {
    return {
      tone: "error",
      text: "We could not tell whether the payout ran. It may have gone through. Refresh and check before running it again.",
    };
  }
  const r = o.result;
  const parts = [`Paid ₱${(r.paid_cents / 100).toFixed(2)} to ${r.paid_count} courier(s).`];
  if (r.skipped_holding_cash) parts.push(`${r.skipped_holding_cash} skipped while holding cash.`);
  if (r.skipped_nothing_owed) parts.push(`${r.skipped_nothing_owed} had nothing owed.`);
  if (r.failed_count) parts.push(`${r.failed_count} could not be paid. Refresh, then run it again for them.`);
  return { tone: r.failed_count ? "warning" : "success", text: parts.join(" ") };
}
