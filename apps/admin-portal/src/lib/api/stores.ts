/**
 * Neighborhood stores: carrier's store routes, hub-ops' store parcels and the
 * payments partner ledger. Shapes follow the Rust response structs.
 */
import { createApiClient, type ApiResponse, type PaginatedApiResponse } from "./client";

export type StoreStatus = "applied" | "active" | "paused" | "suspended" | "offboarded";
export type MemberRole = "store_manager" | "store_clerk" | "store_rider";

export interface Rate {
  id: string;
  delivery_fee_cents: number;
  failed_attempt_fee_cents: number;
  currency: string;
  effective_from: string;
  created_at: string;
}

export interface Store {
  carrier_id: string;
  name: string;
  contact_email: string;
  contact_phone?: string | null;
  status: StoreStatus;
  status_reason?: string | null;
  lat: number;
  lng: number;
  daily_capacity: number;
  max_weight_g: number;
  version: number;
  created_at: string;
  updated_at: string;
  rate?: Rate | null;
}

export interface NewStore {
  idempotency_key: string;
  name: string;
  contact_email: string;
  contact_phone?: string;
  lat: number;
  lng: number;
  daily_capacity: number;
  max_weight_g: number;
}

export type StorePatch = Partial<Omit<NewStore, "idempotency_key">>;

export interface NewRate {
  delivery_fee_cents: number;
  failed_attempt_fee_cents: number;
  effective_from?: string;
}

/** What a driver earns for a parcel picked up and dropped at the hub. One fee for all stores. */
export interface HubDropFee {
  amount_cents: number;
  currency: string;
  effective_from: string;
}

export interface Member {
  user_id: string;
  role: MemberRole;
  linked_at: string;
}

export interface DirectoryEntry {
  carrier_id: string;
  name: string;
  status: StoreStatus;
}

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

export interface HubParcel {
  id: string;
  awb: string;
  status: ParcelStatus;
  rider_user_id?: string | null;
  assigned_at: string;
  updated_at: string;
  shipment_id: string;
  hub_id: string;
  carrier_id: string;
  store_name?: string | null;
  job_id: string;
  version: number;
}

export type SettlementStatus = "draft" | "approved" | "paid" | "cancelled";

export interface Settlement {
  id: string;
  carrier_id: string;
  currency: string;
  period_start: string;
  period_end: string;
  status: SettlementStatus;
  total_cents: number;
  entry_count: number;
  created_by?: string | null;
  created_at: string;
  approved_by?: string | null;
  approved_at?: string | null;
  paid_by?: string | null;
  paid_at?: string | null;
  bank_reference?: string | null;
}

export interface LedgerEntry {
  id: string;
  carrier_id: string;
  entry_type: "delivery_fee" | "failed_attempt_fee" | "adjustment" | "payout";
  bucket: string;
  amount_cents: number;
  currency: string;
  shipment_id?: string | null;
  awb?: string | null;
  attempt_no?: number | null;
  reason?: string | null;
  occurred_at: string;
  recorded_at: string;
  settlement_id?: string | null;
}

export interface SettlementDetail {
  data: Settlement;
  entries: PaginatedApiResponse<LedgerEntry>;
}

export interface Unsettled {
  carrier_id: string;
  currency: string;
  entry_count: number;
  total_cents: number;
  oldest_entry_at: string;
}

export interface NewSettlement {
  carrier_id: string;
  currency: string;
  period_start: string;
  period_end: string;
}

export interface NewAdjustment {
  carrier_id: string;
  amount_cents: number;
  currency: string;
  reason: string;
  idempotency_key: string;
}

export interface ScanRequest {
  awb: string;
  client_ref: string;
  device_timestamp: string;
}

export interface AssignRequest extends ScanRequest {
  hub_id: string;
  carrier_id: string;
}

export function createStoresApi() {
  const client = createApiClient();
  const data = <T>(r: { data: ApiResponse<T> }) => r.data.data;
  const store = (id: string) => `/v1/store-partners/${id}`;
  const settlement = (id: string) => `/v1/partner-settlements/${id}`;

  return {
    list: (params: { status?: StoreStatus; limit?: number; offset?: number }) =>
      client.get<ApiResponse<Store[]>>("/v1/store-partners", { params }).then(data),
    get: (id: string) => client.get<ApiResponse<Store>>(store(id)).then(data),
    create: (body: NewStore) => client.post<ApiResponse<Store>>("/v1/store-partners", body).then(data),
    update: (id: string, body: StorePatch) => client.patch<ApiResponse<Store>>(store(id), body).then(data),
    setStatus: (id: string, status: StoreStatus, reason: string) =>
      client.post<ApiResponse<Store>>(`${store(id)}/status`, { status, reason }).then(data),
    rates: (id: string) =>
      client.get<ApiResponse<Rate[]>>(`${store(id)}/rates`, { params: { limit: 100 } }).then(data),
    addRate: (id: string, body: NewRate) => client.post<ApiResponse<Rate>>(`${store(id)}/rates`, body).then(data),
    members: (id: string) => client.get<ApiResponse<Member[]>>(`${store(id)}/members`).then(data),
    linkMember: (id: string, user_id: string, role: MemberRole) =>
      client.post<ApiResponse<unknown>>(`${store(id)}/members`, { user_id, role }).then(data),
    removeMember: (id: string, user_id: string) =>
      client.delete<void>(`${store(id)}/members/${user_id}`).then(() => undefined),
    directory: (params: { q?: string; status?: StoreStatus }) =>
      client.get<ApiResponse<DirectoryEntry[]>>("/v1/store-partners/directory", { params }).then(data),

    hubDropFee: () => client.get<ApiResponse<HubDropFee | null>>("/v1/drivers/hub-drop-fee").then(data),
    addHubDropFee: (body: { amount_cents: number; currency: string }) =>
      client.post<ApiResponse<HubDropFee>>("/v1/drivers/hub-drop-fee", body).then(data),

    parcels: (params: { status?: ParcelStatus; page?: number; per_page?: number }) =>
      client.get<PaginatedApiResponse<HubParcel>>("/v1/store-parcels", { params }).then((r) => r.data),
    assignParcel: (body: AssignRequest) => client.post<HubParcel>("/v1/store-parcels", body).then((r) => r.data),
    dispatchParcel: (body: ScanRequest) =>
      client.post<HubParcel>("/v1/store-parcels/dispatch", body).then((r) => r.data),
    returnParcel: (body: ScanRequest) => client.post<HubParcel>("/v1/store-parcels/return", body).then((r) => r.data),

    unsettled: (page: number) =>
      client
        .get<PaginatedApiResponse<Unsettled>>("/v1/partner-ledger/unsettled", { params: { page } })
        .then((r) => r.data),
    settlements: (params: { status?: SettlementStatus; page?: number }) =>
      client.get<PaginatedApiResponse<Settlement>>("/v1/partner-settlements", { params }).then((r) => r.data),
    settlement: (id: string, page: number) =>
      client.get<SettlementDetail>(settlement(id), { params: { page } }).then((r) => r.data),
    draft: (body: NewSettlement) =>
      client.post<ApiResponse<Settlement>>("/v1/partner-settlements", body).then(data),
    approve: (id: string) => client.post<ApiResponse<Settlement>>(`${settlement(id)}/approve`).then(data),
    pay: (id: string, bank_reference: string) =>
      client.post<ApiResponse<Settlement>>(`${settlement(id)}/pay`, { bank_reference }).then(data),
    cancel: (id: string) => client.post<ApiResponse<Settlement>>(`${settlement(id)}/cancel`).then(data),
    adjust: (body: NewAdjustment) =>
      client.post<ApiResponse<LedgerEntry>>("/v1/partner-ledger/adjustments", body).then(data),
  };
}

export type StoresApi = ReturnType<typeof createStoresApi>;
