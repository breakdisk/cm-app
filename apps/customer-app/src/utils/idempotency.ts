/**
 * Idempotency key for `POST /v1/shipments`, one per booking attempt.
 * No UUID source exists in this app today (no `uuid` or `expo-crypto`). A key
 * only needs to be unique per booking attempt per tenant, not cryptographically
 * random, so a timestamp + random-suffix string is sufficient here.
 */
export function makeIdempotencyKey(): string {
  return `bk_${Date.now().toString(36)}_${Math.random().toString(36).slice(2, 10)}`;
}
