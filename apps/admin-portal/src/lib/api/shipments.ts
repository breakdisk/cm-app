/**
 * Shipment API client — wraps all shipment management endpoints.
 *
 * All paths route through the API gateway:
 *   /v1/shipments  → order-intake service
 *
 * Uses the shared Axios client which auto-attaches the freshest JWT from the
 * __los_at cookie via the request interceptor.
 */
import { createApiClient } from "./client";

export interface AddressDto {
  line1: string;
  line2?: string | null;
  barangay?: string | null;
  city: string;
  province: string;
  postal_code: string;
  country_code: string;
  coordinates?: { lat: number; lng: number } | null;
}

export interface ShipmentDto {
  id: string;
  tenant_id: string;
  merchant_id: string;
  customer_id: string;
  customer_name: string;
  customer_phone: string;
  customer_email?: string | null;
  awb: string;
  piece_count: number;
  status: string;
  service_type: string;
  origin: AddressDto;
  destination: AddressDto;
  cod_amount?: { amount: number; currency: string } | null;
  declared_value?: { amount: number; currency: string } | null;
  special_instructions?: string | null;
  created_at: string;
  updated_at: string;
  booked_by_customer: boolean;
  auto_dispatch: boolean;
}

export interface RescheduleRequest {
  preferred_date: string;             // "YYYY-MM-DD"
  preferred_time_slot?: string | null; // "morning" | "afternoon" | "anytime"
  reason: string;
}

export interface OverrideStatusRequest {
  status: string;
  reason?: string;
}

export interface ListShipmentsResult {
  shipments: ShipmentDto[];
  total: number;
}

/** List shipments with optional filters. */
export const listShipments = (params?: {
  status?: string;
  q?: string;
  limit?: number;
  offset?: number;
}) =>
  createApiClient()
    .get<ListShipmentsResult>("/v1/shipments", { params })
    .then((r) => r.data);

/** The shipment with this tracking number, if the caller may see one. */
export const findShipmentsByAwb = (awb: string) =>
  createApiClient()
    .get<ListShipmentsResult>("/v1/shipments", { params: { awb } })
    .then((r) => r.data.shipments);

/** Get a single shipment by ID. */
export const getShipment = (id: string) =>
  createApiClient()
    .get<ShipmentDto>(`/v1/shipments/${id}`)
    .then((r) => r.data);

/** Cancel a shipment (Pending/Confirmed only). */
export const cancelShipment = (id: string, reason: string) =>
  createApiClient()
    .post<void>(`/v1/shipments/${id}/cancel`, { reason })
    .then(() => undefined);

export type HeldBy = "hub" | "store";

/** Staff stop of a parcel at a hub or store. Anything but a 200 that names the holder is unconfirmed. */
export const stopAndReturnShipment = (id: string, req: { reason_code: string; note?: string }) =>
  createApiClient()
    .post<{ data?: { held_by?: HeldBy; status?: string } }>(`/v1/shipments/${id}/stop-and-return`, req)
    .then((r) => {
      const heldBy = r.data?.data?.held_by;
      if (r.status !== 200 || (heldBy !== "hub" && heldBy !== "store")) {
        return Promise.reject({ code: "UNCONFIRMED" });
      }
      return heldBy;
    });

/** The server's refusal in its own words; the api client rejects with a plain object, not an Error. */
export const failureMessage = (err: unknown, fallback: string): string =>
  (err as { message?: string } | null | undefined)?.message || fallback;

/** Reschedule a failed/attempted delivery. */
export const rescheduleShipment = (id: string, req: RescheduleRequest) =>
  createApiClient()
    .post<void>(`/v1/shipments/${id}/reschedule`, req)
    .then(() => undefined);

/** Admin: override shipment status directly (requires SHIPMENT_UPDATE). */
export const overrideShipmentStatus = (id: string, req: OverrideStatusRequest) =>
  createApiClient()
    .put<void>(`/v1/shipments/${id}/status`, req)
    .then(() => undefined);
