/** Loads what the store holds. Delivered and returned parcels are never asked for. */
import { storeDeliveryApi, type StoreJob } from "@/lib/api/store-delivery";
import { storeParcelsApi, type ParcelStatus, type StoreParcel } from "@/lib/api/store-parcels";
import { fetchAll, PER_PAGE, splitHeld, type Held } from "@/lib/store/held";

const HELD: ParcelStatus[] = [
  "assigned", "in_transit", "received", "with_rider", "failed", "return_pending", "missing", "damaged",
];

export interface HeldData {
  held: Held;
  /** True when there are more parcels than were loaded, so counts fall short. */
  truncated: boolean;
  assignedJobs: StoreJob[];
  outJobs: StoreJob[];
}

export async function loadHeld(): Promise<HeldData> {
  const [parcels, assigned, out] = await Promise.all([
    fetchAll<StoreParcel>((page) => storeParcelsApi.list(HELD, page, PER_PAGE)),
    fetchAll<StoreJob>((page) => storeDeliveryApi.jobs("assigned", page, PER_PAGE)),
    fetchAll<StoreJob>((page) => storeDeliveryApi.jobs("out_for_delivery", page, PER_PAGE)),
  ]);
  const held = splitHeld(parcels.data, assigned.data);
  return {
    held,
    truncated: parcels.total > parcels.data.length,
    assignedJobs: assigned.data,
    outJobs: out.data,
  };
}
