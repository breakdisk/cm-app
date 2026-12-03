/**
 * Pure logic for the table page's kitchen tracking view.
 *
 * Kept free of React and `fetch` on purpose: landing has no test runner, so
 * everything that can be wrong about money or wording lives here where it can be
 * checked by hand in isolation.
 *
 * Cases the browser check exercises:
 *
 *   isFinished([])                        -> false   (nothing to be finished yet)
 *   isFinished([served, served])          -> true
 *   isFinished([served, refused])         -> true
 *   isFinished([served, preparing])       -> false
 *
 *   billCents, total 1000, no refusal            -> 1000
 *   billCents, total 1000, one refused of 300    -> 700
 *   billCents, total 1000, refused of 1200       -> 0     (floored, never negative)
 *   billCents, total 1000, a `problem` stall     -> 1000  (problem is not deducted)
 *
 * A table order's order-level `status` stays "placed" its whole life, so it must
 * never decide "finished" — only the stall statuses do.
 */

export type KitchenStatus =
  | "waiting"
  | "preparing"
  | "ready"
  | "collected"
  | "served"
  | "refused"
  | "problem";

export interface KitchenView {
  /** Empty string when the vendor lookup failed server-side. */
  vendor_name: string;
  status: KitchenStatus;
  accepted_at: string | null;
  ready_in_minutes: number | null;
  expected_ready_at: string | null;
  ready_at: string | null;
  goods_subtotal_cents: number;
}

export interface TableTrack {
  order_id: string;
  grand_total_cents: number;
  payment_method: "cod" | "online";
  kitchen: KitchenView[];
}

/** One row of `GET /v1/omnideliv/orders` — only what this page reads. */
export interface OrderListItem {
  order_id: string;
  status: string;
  placed_at: string;
}

export const SESSION_ENDED_COPY = "Updates stopped. Ask a member of staff.";

const FINISHED: ReadonlySet<KitchenStatus> = new Set(["served", "refused", "problem"]);

function nameOf(k: KitchenView): string {
  return k.vendor_name.trim() === "" ? "Restaurant" : k.vendor_name;
}

/** True iff there is at least one stall and every stall is served, refused or problem. */
export function isFinished(kitchen: KitchenView[]): boolean {
  return kitchen.length > 0 && kitchen.every((k) => FINISHED.has(k.status));
}

/** What the diner pays staff: the total minus refused stalls only, never below 0. */
export function billCents(t: TableTrack): number {
  const refused = (t.kitchen ?? [])
    .filter((k) => k.status === "refused")
    .reduce((sum, k) => sum + k.goods_subtotal_cents, 0);
  return Math.max(0, t.grand_total_cents - refused);
}

export function kitchenLine(k: KitchenView, fmtTime: (iso: string) => string): string {
  const name = nameOf(k);
  switch (k.status) {
    case "waiting":
      return `Waiting for ${name} to accept`;
    case "preparing": {
      const at = k.expected_ready_at ? fmtTime(k.expected_ready_at) : "";
      return at ? `${name} is preparing it · ready about ${at}` : `${name} is preparing it`;
    }
    case "ready":
      return `Ready at ${name}`;
    case "collected":
      return `Collected from ${name}`;
    case "served":
      return `Served by ${name}`;
    case "refused":
      return `${name} couldn't take this part of your order`;
    case "problem":
      return `There was a problem with ${name}'s part of your order. We'll be in touch.`;
  }
}

/** Bill explanations for refused / problem stalls, in leg order. */
export function billNotes(t: TableTrack): string[] {
  const notes: string[] = [];
  for (const k of t.kitchen ?? []) {
    if (k.status === "refused") {
      notes.push(`${nameOf(k)} couldn't take its part, so it's not on your bill.`);
    } else if (k.status === "problem") {
      notes.push(`Staff will sort out ${nameOf(k)}'s part of your bill.`);
    }
  }
  return notes;
}
