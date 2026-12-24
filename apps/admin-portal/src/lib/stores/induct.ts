/** Takes a parcel into the hub. The hub needs the shipment behind the label, so it is looked up first. */
import { createHubsApi, type InductBody, type ParcelInduction } from "@/lib/api/hubs";
import { findShipmentsByAwb, type ShipmentDto } from "@/lib/api/shipments";
import type { Failure } from "./refusals";

export interface InductDeps {
  findByAwb: (awb: string) => Promise<Pick<ShipmentDto, "id" | "awb" | "status">[]>;
  induct: (body: InductBody) => Promise<Pick<ParcelInduction, "status">>;
}

const live: InductDeps = {
  findByAwb: findShipmentsByAwb,
  induct: (body) => createHubsApi().induct(body),
};

const CLOSED = ["delivered", "cancelled", "returned"];

const plain = (awb: string) => awb.replace(/-/g, "").toUpperCase();

function refuse(code: string, status: number): never {
  const failure: Failure = { code, status };
  throw failure;
}

/** Rejects with a `Failure`, like the api client. Safe to repeat. */
export async function scanIntoHub(scan: { awb: string; hub_id: string }, deps: InductDeps = live): Promise<void> {
  const found = await deps.findByAwb(scan.awb);
  const shipment = found.find((s) => plain(s.awb) === plain(scan.awb));
  if (!shipment) {
    // Other shipments mean a server that does not know the filter yet, which
    // says nothing about this number.
    return found.length > 0 ? refuse("SERVICE_UNAVAILABLE", 503) : refuse("NOT_FOUND", 404);
  }
  if (CLOSED.includes(shipment.status)) refuse("shipment_closed", 409);

  const { status } = await deps.induct({
    hub_id: scan.hub_id,
    shipment_id: shipment.id,
    tracking_number: shipment.awb,
  });
  // The hub keeps one record per parcel and returns it unchanged.
  if (status === "dispatched" || status === "returned") refuse("parcel_left_hub", 409);
}
