import { createApiClient } from "./client";

// ── Types ──────────────────────────────────────────────────────────────────────
// Matches services/hub-ops/src/domain/entities/mod.rs::Hub (id is a
// tuple-struct newtype over Uuid; serde emits either string or {0: "<uuid>"}).

export interface Hub {
  id: string | { 0: string };
  tenant_id: string | { 0: string };
  name: string;
  address: string;
  lat: number;
  lng: number;
  capacity: number;
  current_load: number;
  serving_zones: string[];
  is_active: boolean;
  created_at: string;
  updated_at: string;
}

export interface HubCapacity {
  hub_id: string;
  hub_name: string;
  capacity: number;
  current_load: number;
  capacity_pct: number;
  is_over_capacity: boolean;
}

export interface ParcelInduction {
  id:              string;
  hub_id:          string;
  shipment_id:     string;
  tracking_number: string;
  status:          'inducted' | 'sorted' | 'dispatched' | 'returned';
  zone:            string | null;
  bay:             string | null;
  inducted_by:     string | null;
  inducted_at:     string;
  sorted_at:       string | null;
  dispatched_at:   string | null;
  // Enriched from order-intake — null when dims service is unreachable.
  // When null the 3D planner falls back to server-side DIM-factor estimation.
  weight_g:    number | null;
  length_cm:   number | null;
  width_cm:    number | null;
  height_cm:   number | null;
}

export interface HubManifest {
  hub_id: string;
  parcels: ParcelInduction[];
  count: number;
}

export interface HubThroughputBucket {
  hour:     string;  // e.g. "6AM"
  inducted: number;
  sorted:   number;
}

export interface ListHubsResponse {
  hubs: Hub[];
  count: number;
}

export interface InductBody {
  hub_id:          string;
  shipment_id:     string;
  tracking_number: string;
}

export interface CreateHubBody {
  name:          string;
  address:       string;
  lat:           number;
  lng:           number;
  capacity:      number;
  serving_zones: string[];
}

// ── Helpers ────────────────────────────────────────────────────────────────────

export function hubIdOf(h: Hub): string {
  const raw = h.id as unknown;
  if (typeof raw === "string") return raw;
  if (raw && typeof raw === "object" && "0" in raw) return String((raw as { 0: string })[0]);
  return "";
}

/** Capacity utilization as a 0-100 percentage. */
export function hubUtilization(h: Hub): number {
  if (h.capacity === 0) return 0;
  return (h.current_load / h.capacity) * 100;
}

/** Derived status tier for UI: critical >= 95%, high >= 80%, normal otherwise. */
export type HubStatusTier = "normal" | "high" | "critical";
export function hubStatusTier(h: Hub): HubStatusTier {
  const pct = hubUtilization(h);
  if (pct >= 95) return "critical";
  if (pct >= 80) return "high";
  return "normal";
}

// ── Client ─────────────────────────────────────────────────────────────────────

export function createHubsApi() {
  const http = createApiClient();

  return {
    async list(): Promise<Hub[]> {
      const { data } = await http.get<ListHubsResponse>("/v1/hubs");
      return data.hubs ?? [];
    },

    async get(hubId: string): Promise<Hub> {
      const { data } = await http.get<Hub>(`/v1/hubs/${hubId}`);
      return data;
    },

    async capacity(hubId: string): Promise<HubCapacity> {
      const { data } = await http.get<HubCapacity>(`/v1/hubs/${hubId}/capacity`);
      return data;
    },

    async manifest(hubId: string): Promise<HubManifest> {
      const { data } = await http.get<HubManifest>(`/v1/hubs/${hubId}/manifest`);
      return data;
    },

    async throughputToday(): Promise<HubThroughputBucket[]> {
      const { data } = await http.get<{ buckets: HubThroughputBucket[] }>("/v1/hubs/throughput/today");
      return data.buckets ?? [];
    },

    /** Safe to repeat: a parcel this hub already recorded comes back as it was. */
    async induct(body: InductBody): Promise<ParcelInduction> {
      const { data } = await http.post<ParcelInduction>("/v1/hubs/induct", body);
      return data;
    },

    async create(body: CreateHubBody): Promise<Hub> {
      const { data } = await http.post<Hub>("/v1/hubs", body);
      return data;
    },
  };
}
