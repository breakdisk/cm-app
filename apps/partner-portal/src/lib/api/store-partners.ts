/** The signed-in store's own record. Stores must not call /v1/carriers/me. */
import { createApiClient, type ApiResponse } from "./client";

export interface StoreProfile {
  carrier_id: string;
  name: string;
  contact_email: string;
  contact_phone: string | null;
  status: "applied" | "active" | "paused" | "suspended" | "offboarded";
  status_reason: string | null;
}

export const storePartnersApi = {
  me: async (): Promise<StoreProfile> => {
    const res = await createApiClient().get<ApiResponse<StoreProfile>>("/v1/store-partners/me");
    return res.data.data;
  },
};
