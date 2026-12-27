/** What each store screen needs, so nobody sees a panel that answers 403. */

export const STORES_PERMISSION = "carriers:manage";

export function storeAccess(has: (permission: string) => boolean) {
  return {
    manageStores: has(STORES_PERMISSION),
    hubParcels: has("shipments:update"),
    settlements: has("payments:reconcile"),
    // One fee for the whole tenant, kept by driver-ops.
    hubDropFee: has("payments:admin"),
    listUsers: has("users:manage"),
    inviteUser: has("users:invite"),
    // A rider also needs a driver record.
    inviteRider: has("users:invite") && has("drivers:create"),
  };
}

/** An entry with a list of permissions opens with any one of them. */
export function filterNav<T extends { requiredPermission?: string | string[] }>(
  items: T[],
  has: (permission: string) => boolean,
): T[] {
  return items.filter((item) => !item.requiredPermission || [item.requiredPermission].flat().some(has));
}
