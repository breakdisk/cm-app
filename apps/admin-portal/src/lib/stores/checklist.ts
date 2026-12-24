/** Mirrors `set_status` in services/carrier/src/store_partners/service.rs. */
import type { Member, StoreStatus } from "@/lib/api/stores";

export type Blocker = "rate" | "manager" | "managerInactive" | "offboarded";

interface Account {
  id: string;
  is_active: boolean;
  roles: string[];
}

/**
 * Location and capacity are required when a store is added, so only the rate in
 * force and the manager can be missing. `accounts` is omitted when the signed-in
 * user may not list users; the server still checks the manager's account.
 */
export function activationBlockers(
  store: { status: StoreStatus; rate?: unknown },
  members: Array<Pick<Member, "user_id" | "role">>,
  accounts?: Account[],
): Blocker[] {
  if (store.status === "offboarded") return ["offboarded"];
  const blockers: Blocker[] = [];
  if (!store.rate) blockers.push("rate");
  const managers = members.filter((m) => m.role === "store_manager");
  if (managers.length === 0) {
    blockers.push("manager");
  } else if (
    accounts &&
    !managers.some((m) => accounts.some((a) => a.id === m.user_id && a.is_active && a.roles.includes("store_manager")))
  ) {
    blockers.push("managerInactive");
  }
  return blockers;
}

const ENTERED_FROM: Record<Exclude<StoreStatus, "applied">, StoreStatus[]> = {
  active: ["applied", "paused", "suspended"],
  paused: ["active"],
  suspended: ["active", "paused"],
  offboarded: ["applied", "active", "paused", "suspended"],
};

export function allowedStatuses(from: StoreStatus): Array<keyof typeof ENTERED_FROM> {
  return (Object.keys(ENTERED_FROM) as Array<keyof typeof ENTERED_FROM>).filter((to) => ENTERED_FROM[to].includes(from));
}
