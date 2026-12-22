/** Turns a failed store request into the sentence shown for it. */

/** Every code a store route can answer with (hub-ops scans and dispatch batches). */
export const REFUSAL_CODES = [
  "NOT_FOUND",
  "parcel_assigned",
  "parcel_in_transit",
  "parcel_received",
  "parcel_with_rider",
  "parcel_delivered",
  "parcel_failed",
  "parcel_return_pending",
  "parcel_returned",
  "parcel_missing",
  "parcel_damaged",
  "not_assigned_to_rider",
  "client_ref_reused",
  "job_not_found",
  "job_not_assignable",
  "job_not_assigned",
  "rider_not_in_store",
  "rider_busy",
  "rider_not_cleared",
  "store_not_active",
  "VALIDATION_ERROR",
  "UNAUTHORIZED",
  "FORBIDDEN",
  "PARTNER_CONTEXT_REQUIRED",
  "PARTNER_MEMBERSHIP_INACTIVE",
] as const;

export interface Failure {
  /** `refused`: the service said no. `unconfirmed`: it may or may not have been recorded. */
  outcome: "refused" | "unconfirmed";
  /** Key under `store.refusal` in the messages files. */
  key: string;
}

export function describeFailure(failure: unknown): Failure {
  const { code, status } = (failure ?? {}) as { code?: string; status?: number };
  // No answer, or the server failed part way: the scan may have landed.
  if (status === undefined && !REFUSAL_CODES.includes(code as never)) return { outcome: "unconfirmed", key: "no_answer" };
  if (status !== undefined && status >= 500) return { outcome: "unconfirmed", key: "no_answer" };
  if (status === 429) return { outcome: "refused", key: "rate_limited" };
  return { outcome: "refused", key: REFUSAL_CODES.includes(code as never) ? (code as string) : "unknown" };
}
