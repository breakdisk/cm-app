/** The signed-in store's own record. Stores must not call /v1/carriers/me. */
import { createApiClient, type ApiResponse } from "./client";

/** `Rate` in services/carrier/src/store_partners/service.rs. */
export interface StoreRate {
  id: string;
  delivery_fee_cents: number;
  failed_attempt_fee_cents: number;
  currency: string;
  effective_from: string;
  created_at: string;
}

/** `Store` in the same file. */
export interface StoreProfile {
  carrier_id: string;
  name: string;
  contact_email: string;
  contact_phone?: string | null;
  status: "applied" | "active" | "paused" | "suspended" | "offboarded";
  status_reason?: string | null;
  lat?: number;
  lng?: number;
  daily_capacity?: number;
  max_weight_g?: number;
  /** The rate in force now. */
  rate?: StoreRate | null;
}

export const storePartnersApi = {
  me: async (): Promise<StoreProfile> => {
    const res = await createApiClient().get<ApiResponse<StoreProfile>>("/v1/store-partners/me");
    return res.data.data;
  },
};
