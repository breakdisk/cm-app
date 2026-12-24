/** The store's delivery jobs and batches (dispatch), and its riders (driver-ops). */
import { createApiClient, type ApiResponse, type PaginatedApiResponse } from "./client";

export type JobStatus =
  | "reserved"
  | "at_store"
  | "assigned"
  | "out_for_delivery"
  | "delivered"
  | "failed"
  | "return_pending"
  | "returned"
  | "cancelled";

/** `JobListRow` in services/dispatch/src/infrastructure/db/partner_job_repo.rs. */
export interface StoreJob {
  job_id: string;
  shipment_id: string;
  awb: string;
  status: JobStatus;
  attempt_no: number;
  max_attempts: number;
  rider_user_id?: string | null;
  /** First name and last initial. */
  rider_name?: string | null;
  version: number;
  created_at: string;
  /** Only with `store_batches:assign`, and only while the store holds the parcel. */
  recipient_name?: string | null;
  recipient_address?: string | null;
}

export interface BatchResult {
  route_id: string;
  assignment_id: string;
  job_ids: string[];
}

/** The fields of `DriverDto` (services/driver-ops/src/api/http/drivers.rs) used here. */
export interface StoreRider {
  user_id: string;
  first_name: string;
  last_name: string;
  phone?: string | null;
  is_active: boolean;
  active_route_id?: string | null;
}

export const storeDeliveryApi = {
  jobs: async (status: JobStatus, page: number, perPage: number): Promise<PaginatedApiResponse<StoreJob>> => {
    const res = await createApiClient().get<PaginatedApiResponse<StoreJob>>("/v1/partner-delivery/jobs", {
      params: { status, page, per_page: perPage },
    });
    return res.data;
  },
  createBatch: async (riderUserId: string, jobIds: string[]): Promise<BatchResult> => {
    const res = await createApiClient().post<ApiResponse<BatchResult>>("/v1/partner-delivery/batches", {
      rider_user_id: riderUserId,
      job_ids: jobIds,
    });
    return res.data.data;
  },
  unassign: async (jobId: string): Promise<void> => {
    await createApiClient().post(`/v1/partner-delivery/jobs/${encodeURIComponent(jobId)}/unassign`);
  },
  riders: async (): Promise<StoreRider[]> => {
    const res = await createApiClient().get<ApiResponse<StoreRider[]>>("/v1/drivers");
    return res.data.data;
  },
};
