/**
 * The services a partner offers (carrier service) and the proof for them
 * (compliance service), with the rules the Services page applies.
 */
import { createApiClient } from "./client";
import type { CarrierStatus } from "./carriers";

export type ServiceName =
  | "balikbayan_box" | "pickup" | "last_mile" | "freight"
  | "microhub" | "hub" | "relocation" | "fulfillment";
export type Country = "UAE" | "PH";
export type Mode = "road" | "sea" | "air";
export type ServiceState =
  | "not_offered" | "draft" | "waiting" | "open" | "sent_back" | "paused" | "stopped" | "expired";
export type DocumentState = "missing" | "waiting" | "approved" | "rejected" | "expired" | "unknown";
export type ClosedBecause =
  | "partner_not_active" | "not_offered" | "not_approved" | "stopped" | "paused"
  | "proof_expired" | "pickup_not_open" | "no_price_card";

export interface Details {
  country: Country | null;
  cities: string[];
  modes: Mode[];
  routes: string;
}

export interface ServiceDocument {
  country: Country;
  code: string;
  name: string;
  needs_end_date: boolean;
  state: DocumentState;
  document_id: string | null;
  expiry_date: string | null;
  rejection_reason: string | null;
}

export interface ServiceView {
  service: ServiceName;
  can_apply: boolean;
  state: ServiceState;
  paused: boolean;
  details: Details;
  pending_details: Details | null;
  valid_until: string | null;
  carried_over: boolean;
  reason: string | null;
  version: number;
  closed_because: ClosedBecause | null;
  documents: ServiceDocument[];
}

export interface ServiceList {
  partner_active: boolean;
  enforced: boolean;
  documents_available: boolean;
  services: ServiceView[];
}

export interface SaveBody {
  version: number;
  details: Details;
  submit: boolean;
}

export interface UploadInput {
  code: string;
  number: string;
  /** YYYY-MM-DD; null for a document without an end date. */
  expiry: string | null;
  file: File;
}

/** What went wrong with an action: `changed` is an old version. */
export type Problem = { kind: "changed" } | { kind: "failed"; detail: string };

export const MAX_UPLOAD_BYTES = 10 * 1024 * 1024;
export const ACCEPTED_TYPES = ["image/jpeg", "image/png", "image/webp", "application/pdf"];
export const EXPIRY_WARNING_DAYS = 30;

const services = (carrierId: string) => `/v1/carriers/${carrierId}/services`;

/** Read a file as bare base64, without the `data:` prefix. */
function readBase64(file: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error("Could not read the selected file."));
    reader.onload = () => resolve(String(reader.result).replace(/^data:[^,]*,/, ""));
    reader.readAsDataURL(file);
  });
}

export const partnerServicesApi = {
  async list(carrierId: string): Promise<ServiceList> {
    const { data } = await createApiClient().get<{ data: ServiceList }>(services(carrierId));
    return data.data;
  },

  async save(carrierId: string, service: ServiceName, body: SaveBody): Promise<void> {
    await createApiClient().put(`${services(carrierId)}/${service}`, body);
  },

  async pause(carrierId: string, service: ServiceName, version: number): Promise<void> {
    await createApiClient().post(`${services(carrierId)}/${service}/pause`, { version });
  },

  async resume(carrierId: string, service: ServiceName, version: number): Promise<void> {
    await createApiClient().post(`${services(carrierId)}/${service}/resume`, { version });
  },

  /** Resolves only once the server has kept the file. */
  async upload({ code, number, expiry, file }: UploadInput): Promise<void> {
    await createApiClient().post(
      "/api/v1/compliance/partner/documents/upload",
      {
        document_type_code: code,
        document_number: number.trim(),
        file_base64: await readBase64(file),
        content_type: file.type,
        ...(expiry ? { expiry_date: expiry } : {}),
      },
      // Ten megabytes on a phone line takes longer than the client's default.
      { timeout: 120_000 },
    );
  },
};

/** Balikbayan Box is something a partner sells; the rest is work it does. */
export function groups(all: ServiceView[]): { sell: ServiceView[]; do: ServiceView[] } {
  return {
    sell: all.filter((s) => s.service === "balikbayan_box"),
    do: all.filter((s) => s.service !== "balikbayan_box"),
  };
}

/**
 * The first thing still missing before the service can be sent, or null:
 * `country`, `cities`, `freight`, `documents_unknown` or `document:<code>`.
 * Only the documents of the chosen country count.
 */
export function canSend(view: ServiceView, details: Details): string | null {
  if (!details.country) return "country";
  if ((view.service === "pickup" || view.service === "last_mile") && details.cities.length === 0) return "cities";
  if (view.service === "freight" && (details.modes.length === 0 || !details.routes.trim())) return "freight";
  const asked = view.documents.filter((d) => d.country === details.country);
  if (asked.some((d) => d.state === "unknown")) return "documents_unknown";
  const missing = asked.find((d) => d.state !== "waiting" && d.state !== "approved");
  return missing ? `document:${missing.code}` : null;
}

/** Which dashboard pages a partner gets while it is not active. */
export function isOpenRoute(pathname: string, status: CarrierStatus): boolean {
  const under = (href: string) => pathname === href || pathname.startsWith(`${href}/`);
  if (status === "pending_verification") return under("/settings") || under("/services");
  if (status === "suspended") return under("/settings");
  return true;
}

/** Whether a YYYY-MM-DD end date is today or within the warning days. */
export function endsSoon(lastDay: string | null, today: Date): boolean {
  if (!lastDay) return false;
  const [y, m, d] = lastDay.split("-").map(Number);
  const days = (Date.UTC(y, m - 1, d) - Date.UTC(today.getFullYear(), today.getMonth(), today.getDate())) / 86_400_000;
  return days >= 0 && days <= EXPIRY_WARNING_DAYS;
}

/** Why the server would refuse this file, or null. */
export function fileProblem(file: { size: number; type: string }): "empty" | "too_large" | "type" | null {
  if (file.size === 0) return "empty";
  if (file.size > MAX_UPLOAD_BYTES) return "too_large";
  return ACCEPTED_TYPES.includes(file.type) ? null : "type";
}

/**
 * Runs one change and reads the list again. An old version also reads it again,
 * so that the next try names the new one.
 */
export async function perform(action: () => Promise<void>, reload: () => Promise<void>): Promise<Problem | null> {
  // The change stands even if reading the list again fails.
  const refresh = () => reload().catch(() => {});
  try {
    await action();
  } catch (e) {
    const { status, message } = e as { status?: number; message?: string };
    if (status !== 409) return { kind: "failed", detail: message ?? "" };
    await refresh();
    return { kind: "changed" };
  }
  await refresh();
  return null;
}
