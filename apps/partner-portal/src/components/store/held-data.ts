/** Loads what the store holds. Delivered and returned parcels are never asked for. */
import { storeDeliveryApi, type StoreJob } from "@/lib/api/store-delivery";
import { storeParcelsApi, type ParcelStatus, type StoreParcel } from "@/lib/api/store-parcels";
import { fetchAll, PER_PAGE, splitHeld, type Held } from "@/lib/store/held";

const HELD: ParcelStatus[] = [
  "assigned", "in_transit", "received", "with_rider", "failed", "return_pending", "missing", "damaged",
];

export interface HeldData {
  held: Held;
  counts: Record<keyof Held, number>;
  /** True when a state has more parcels than were loaded. */
  truncated: boolean;
  assignedJobs: StoreJob[];
  outJobs: StoreJob[];
}

export async function loadHeld(): Promise<HeldData> {
  const [pages, assigned, out] = await Promise.all([
    Promise.all(HELD.map((status) => fetchAll<StoreParcel>((page) => storeParcelsApi.list(status, page, PER_PAGE)))),
    fetchAll<StoreJob>((page) => storeDeliveryApi.jobs("assigned", page, PER_PAGE)),
    fetchAll<StoreJob>((page) => storeDeliveryApi.jobs("out_for_delivery", page, PER_PAGE)),
  ]);
  const held = splitHeld(pages.flatMap((p) => p.data), assigned.data);
  const total = (status: ParcelStatus) => pages[HELD.indexOf(status)].total;
  return {
    held,
    counts: {
      onTheWay: total("assigned") + total("in_transit"),
      shelf: Math.max(total("received") - held.assigned.length, 0),
      assigned: held.assigned.length,
      out: total("with_rider"),
      failed: total("failed"),
      toHub: total("return_pending"),
      cases: total("missing") + total("damaged"),
    },
    truncated: pages.some((p) => p.total > p.data.length),
    assignedJobs: assigned.data,
    outJobs: out.data,
  };
}
