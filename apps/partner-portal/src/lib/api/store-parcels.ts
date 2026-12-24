/** Custody scans (hub-ops). The store is the token's partner id, never a field. */
import { createApiClient, type PaginatedApiResponse } from "./client";

export type ParcelStatus =
  | "assigned"
  | "in_transit"
  | "received"
  | "with_rider"
  | "delivered"
  | "failed"
  | "return_pending"
  | "returned"
  | "missing"
  | "damaged";

/** `StoreView` in services/hub-ops/src/store_parcels/mod.rs. */
export interface StoreParcel {
  id: string;
  awb: string;
  status: ParcelStatus;
  rider_user_id?: string | null;
  assigned_at: string;
  updated_at: string;
}

export interface ScanStamp {
  client_ref: string;
  device_timestamp: string;
}

export const storeParcelsApi = {
  list: async (statuses: ParcelStatus[], page: number, perPage: number): Promise<PaginatedApiResponse<StoreParcel>> => {
    const res = await createApiClient().get<PaginatedApiResponse<StoreParcel>>("/v1/store-parcels", {
      params: { status: statuses.join(","), page, per_page: perPage },
    });
    return res.data;
  },
  // The scan routes answer with the parcel itself, not a `data` envelope.
  receive: async (body: ScanStamp & { awb: string }): Promise<StoreParcel> => {
    const res = await createApiClient().post<StoreParcel>("/v1/store-parcels/receive", body);
    return res.data;
  },
  release: async (body: ScanStamp & { awb: string; rider_user_id: string }): Promise<StoreParcel> => {
    const res = await createApiClient().post<StoreParcel>("/v1/store-parcels/release", body);
    return res.data;
  },
  report: async (id: string, body: ScanStamp & { kind: "missing" | "damaged"; note?: string }): Promise<StoreParcel> => {
    const res = await createApiClient().post<StoreParcel>(`/v1/store-parcels/${encodeURIComponent(id)}/report`, body);
    return res.data;
  },
};
