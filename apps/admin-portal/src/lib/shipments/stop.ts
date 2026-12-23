/** Rules of "stop and return". The server decides; this keeps the screen from offering what it would refuse. */
import { asFailure } from "@/lib/stores/refusals";

export const STOP_PERMISSION = "dispatch:reroute";

export const STOP_REASONS = [
  "customer_request", "merchant_request", "wrong_address", "unreachable", "damaged", "other",
] as const;
export type StopReason = (typeof STOP_REASONS)[number];

export const STOP_NOTE_MAX = 500;

const STOPPABLE = ["at_hub", "in_transit", "out_for_delivery", "delivery_attempted", "piece_exception", "customs_hold"];

export function canStop(
  shipment: { status: string; service_type: string },
  has: (permission: string) => boolean,
): boolean {
  return has(STOP_PERMISSION) && shipment.service_type !== "home_move" && STOPPABLE.includes(shipment.status);
}

export function stopInputProblem(reason: StopReason | "", note: string): "reason" | "note" | "long" | null {
  if (!reason) return "reason";
  if (note.trim().length > STOP_NOTE_MAX) return "long";
  if (reason === "other" && !note.trim()) return "note";
  return null;
}

const CODES: Record<string, string> = {
  not_at_hub: "not_at_hub",
  with_driver: "with_driver",
  with_rider: "with_rider",
  with_carrier: "with_carrier",
  already_returning: "already_returning",
  not_eligible: "not_eligible",
  shipment_finished: "shipment_finished",
  not_found: "not_found",
  FORBIDDEN: "forbidden",
  NOT_FOUND: "not_found",
};

export const STOP_REFUSAL_KEYS = [...Array.from(new Set(Object.values(CODES))), "unconfirmed", "unknown"].map((c) => `refusal.${c}`);

/** No answer or a server fault can follow a stop that dispatch already made, so neither may claim it failed. */
export function stopRefusalKey(err: unknown): string {
  const { code, status } = asFailure(err);
  if (status === undefined || status >= 500) return "refusal.unconfirmed";
  return `refusal.${(code && CODES[code]) || "unknown"}`;
}
