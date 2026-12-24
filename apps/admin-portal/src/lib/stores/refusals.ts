/**
 * Every refusal the server can answer, mapped to a sentence in the messages
 * files. The api client rejects with a flat `{ code, message, status }`.
 */

export type ScanAction = "induct" | "assign" | "dispatch" | "return";

export interface Failure {
  code?: string;
  message?: string;
  status?: number;
}

/**
 * Codes of `/v1/store-parcels`, including dispatch's reservation refusals. The
 * last two of the parcel codes come from `scanIntoHub`.
 */
const SCAN_CODES = [
  "parcel_assigned",
  "parcel_in_transit",
  "parcel_received",
  "parcel_with_rider",
  "parcel_delivered",
  "parcel_failed",
  "parcel_return_pending",
  "parcel_returned",
  "parcel_missing",
  "parcel_damaged",
  "not_assigned_to_rider",
  "client_ref_reused",
  "parcel_not_in_hub",
  "hold_parcel",
  "store_not_active",
  "store_at_capacity",
  "no_rate",
  "cod_not_supported",
  "shipment_busy",
  "shipment_not_eligible",
  "routed_to_carrier",
  "job_cancelled",
  "shipment_closed",
  "parcel_left_hub",
  "VALIDATION_ERROR",
  "UNAUTHORIZED",
  "FORBIDDEN",
  "PARTNER_CONTEXT_REQUIRED",
];

const REQUEST_CODES: Record<string, string> = {
  VALIDATION_ERROR: "validation",
  BUSINESS_RULE_VIOLATION: "rule",
  CONFLICT: "conflict",
  NOT_FOUND: "notFound",
  FORBIDDEN: "forbidden",
  UNAUTHORIZED: "unauthorized",
  SERVICE_UNAVAILABLE: "unavailable",
  EXTERNAL_SERVICE_ERROR: "unavailable",
  second_person_required: "secondPerson",
};

const MEMBER_KEYS = ["other_partner", "driver_busy", "no_driver", "no_user"];

export const REFUSAL_KEYS: string[] = [
  ...SCAN_CODES.map((c) => `refusal.${c}`),
  "refusal.not_found_shipment",
  "refusal.not_found_assign",
  "refusal.not_found_dispatch",
  "refusal.not_found_parcel",
  "refusal.hub_full",
  "refusal.serverError",
  "refusal.noAnswer",
  "refusal.unknown",
  ...Array.from(new Set(Object.values(REQUEST_CODES))).map((c) => `error.${c}`),
  "error.noAnswer",
  "error.unknown",
  ...MEMBER_KEYS.map((c) => `memberError.${c}`),
  "memberError.remove_busy",
];

export function asFailure(err: unknown): Failure {
  return typeof err === "object" && err !== null ? (err as Failure) : {};
}

const NOT_FOUND_KEYS: Record<ScanAction, string> = {
  induct: "refusal.not_found_shipment",
  assign: "refusal.not_found_assign",
  dispatch: "refusal.not_found_dispatch",
  return: "refusal.not_found_parcel",
};

export function scanRefusalKey(err: unknown, action: ScanAction): string {
  const { code, status } = asFailure(err);
  if (status === undefined) return "refusal.noAnswer";
  if (code === "NOT_FOUND") return NOT_FOUND_KEYS[action];
  // The only rule the hub applies when it takes a parcel in.
  if (code === "BUSINESS_RULE_VIOLATION" && action === "induct") return "refusal.hub_full";
  if (code && SCAN_CODES.includes(code)) return `refusal.${code}`;
  if (status >= 500) return "refusal.serverError";
  return "refusal.unknown";
}

/** For everything that is not a parcel scan. */
export function requestErrorKey(err: unknown): string {
  const { code, status } = asFailure(err);
  if (status === undefined) return "error.noAnswer";
  const known = code ? REQUEST_CODES[code] : undefined;
  return known ? `error.${known}` : "error.unknown";
}

export function removeRefusalKey(err: unknown): string {
  const { code, message = "" } = asFailure(err);
  return code === "CONFLICT" && message.includes("driver_busy") ? "memberError.remove_busy" : requestErrorKey(err);
}

export function memberRefusalKey(err: unknown): string {
  const { code, message = "" } = asFailure(err);
  if (code === "CONFLICT" && message.includes("other_partner")) return "memberError.other_partner";
  if (code === "CONFLICT" && message.includes("driver_busy")) return "memberError.driver_busy";
  if (code === "NOT_FOUND" && message.includes("Driver")) return "memberError.no_driver";
  if (code === "NOT_FOUND" && message.includes("User")) return "memberError.no_user";
  return requestErrorKey(err);
}
