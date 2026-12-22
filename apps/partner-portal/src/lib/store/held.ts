/** What the store holds, put together from custody (hub-ops) and jobs (dispatch). */
import type { PaginatedApiResponse } from "../api/client";
import type { StoreJob, StoreRider } from "../api/store-delivery";
import type { StoreParcel } from "../api/store-parcels";

export const PER_PAGE = 100;

export interface Held {
  onTheWay: StoreParcel[];
  shelf: StoreParcel[];
  assigned: StoreParcel[];
  out: StoreParcel[];
  failed: StoreParcel[];
  toHub: StoreParcel[];
  cases: StoreParcel[];
}

/** A received parcel with an assigned job is off the shelf and waiting for its rider. */
export function splitHeld(parcels: StoreParcel[], assignedJobs: StoreJob[]): Held {
  const assignedAwbs = new Set(assignedJobs.map((j) => j.awb));
  const of = (...statuses: StoreParcel["status"][]) => parcels.filter((p) => statuses.includes(p.status));
  const received = of("received");
  return {
    onTheWay: of("assigned", "in_transit"),
    shelf: received.filter((p) => !assignedAwbs.has(p.awb)),
    assigned: received.filter((p) => assignedAwbs.has(p.awb)),
    out: of("with_rider"),
    failed: of("failed"),
    toHub: of("return_pending"),
    cases: of("missing", "damaged"),
  };
}

export interface HoldingRider {
  userId: string;
  name?: string;
  count: number;
}

export function ridersHolding(assignedJobs: StoreJob[]): HoldingRider[] {
  const riders = new Map<string, HoldingRider>();
  for (const job of assignedJobs) {
    if (!job.rider_user_id) continue;
    const rider = riders.get(job.rider_user_id) ?? { userId: job.rider_user_id, name: undefined, count: 0 };
    rider.name = rider.name ?? job.rider_name ?? undefined;
    rider.count += 1;
    riders.set(job.rider_user_id, rider);
  }
  return Array.from(riders.values());
}

/** `busy` holds parcels of this store; `onRoute` is what driver-ops last heard. */
export function riderState(
  rider: Pick<StoreRider, "user_id" | "active_route_id">,
  openJobs: StoreJob[],
): "busy" | "onRoute" | "free" {
  if (openJobs.some((j) => j.rider_user_id === rider.user_id)) return "busy";
  return rider.active_route_id ? "onRoute" : "free";
}

/** Follows pages up to `maxPages`; `total` stays the service's own count. */
export async function fetchAll<T>(
  get: (page: number) => Promise<Pick<PaginatedApiResponse<T>, "data" | "total" | "total_pages">>,
  maxPages = 5,
): Promise<{ data: T[]; total: number }> {
  const first = await get(1);
  const data = [...first.data];
  for (let page = 2; page <= Math.min(first.total_pages, maxPages); page++) {
    data.push(...(await get(page)).data);
  }
  return { data, total: first.total };
}
