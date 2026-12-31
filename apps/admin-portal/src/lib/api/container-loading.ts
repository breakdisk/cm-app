/** Loading a container: hub-ops' container_loading routes. Shapes follow the Rust structs. */
import type { AxiosRequestConfig, AxiosResponse } from "axios";
import { createApiClient, type ApiError } from "./client";
import type { ContainerStatus } from "./hub-transfer";

export interface LoadedShipment {
  master_awb: string;
  /** Unknown for boxes loaded before the count was kept. */
  expected_pieces: number | null;
  loaded_pieces: number;
  pieces: string[];
}

export interface LoadingView {
  id: string;
  status: ContainerStatus;
  transport_mode: string;
  origin_hub_id: string;
  origin_hub_name: string | null;
  destination_hub_id: string;
  destination_hub_name: string | null;
  carrier_ref: string | null;
  estimated_arrival: string | null;
  pallet_count: number;
  shipments: LoadedShipment[];
}

/** A refusal, with the shipments it is about. */
export interface Refusal extends Omit<ApiError, "status"> {
  status?: number;
  awbs?: string[];
}

export interface Departure {
  eta?: string;
  carrier_ref?: string;
}

/** The shared client drops the list of shipments, so refusals are read here. */
const REFUSALS = [402, 409, 422];
const refusals: AxiosRequestConfig = {
  validateStatus: (status) => (status >= 200 && status < 300) || REFUSALS.includes(status),
};

async function answer(request: Promise<AxiosResponse>): Promise<void> {
  const { status, data } = await request;
  if (REFUSALS.includes(status)) throw { status, ...data?.error } as Refusal;
}

export function createContainerLoadingApi() {
  const http = createApiClient();
  const at = (id: string, step: string) => `/v1/containers/${id}/${step}`;
  return {
    view: async (id: string) => (await http.get<LoadingView>(at(id, "loading"))).data,
    load: (id: string, awb: string) => answer(http.post(at(id, "pieces"), { awb }, refusals)),
    unload: (id: string, awb: string) => answer(http.post(at(id, "unload"), { awb }, refusals)),
    close: (id: string) => answer(http.post(at(id, "finalise"), {}, refusals)),
    reopen: (id: string) => answer(http.post(at(id, "reopen"), {}, refusals)),
    depart: (id: string, body: Departure) => answer(http.put(at(id, "depart"), body, refusals)),
  };
}
