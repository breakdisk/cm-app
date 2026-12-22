/**
 * Whether a courier is working, waiting to be approved, or suspended.
 */
import type { AdminCourier } from "@/lib/api/couriers";

export type CourierState = "active" | "awaiting_approval" | "suspended";

export function courierState(c: AdminCourier): CourierState {
  if (c.is_active) return "active";
  // Strictly `null`: an older field-ops omits `approved_at`, and absent must not
  // read as "never approved".
  if (c.block_reason === "awaiting_approval" || c.approved_at === null) {
    return "awaiting_approval";
  }
  return "suspended";
}

export function sortAwaitingFirst(couriers: AdminCourier[]): AdminCourier[] {
  const rank = (c: AdminCourier) => (courierState(c) === "awaiting_approval" ? 0 : 1);
  return [...couriers].sort((a, b) => rank(a) - rank(b));
}

const TOGGLE = {
  active: {
    action: "Suspend", pending: "Suspending courier\u2026", done: "Courier suspended", activate: false,
  },
  awaiting_approval: {
    action: "Approve", pending: "Approving courier\u2026", done: "Courier approved", activate: true,
  },
  suspended: {
    action: "Reinstate", pending: "Reinstating courier\u2026", done: "Courier reinstated", activate: true,
  },
};

/** The ops button and its toasts. */
export function toggleCopy(c: AdminCourier) {
  return TOGGLE[courierState(c)];
}
