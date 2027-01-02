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
/** The server's limits; it refuses more, even on a draft. */
export const MAX_CITIES = 50;
export const MAX_CITY_CHARS = 80;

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

  /** Each change answers with the service as it now is. */
  async save(carrierId: string, service: ServiceName, body: SaveBody): Promise<ServiceView> {
    const { data } = await createApiClient().put<ServiceView>(`${services(carrierId)}/${service}`, body);
    return data;
  },

  async pause(carrierId: string, service: ServiceName, version: number): Promise<ServiceView> {
    const { data } = await createApiClient().post<ServiceView>(`${services(carrierId)}/${service}/pause`, { version });
    return data;
  },

  async resume(carrierId: string, service: ServiceName, version: number): Promise<ServiceView> {
    const { data } = await createApiClient().post<ServiceView>(`${services(carrierId)}/${service}/resume`, { version });
    return data;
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

/** The list with one service replaced by the server's newer view of it. */
export function withService(list: ServiceList, view: ServiceView): ServiceList {
  return { ...list, services: list.services.map((s) => (s.service === view.service ? view : s)) };
}

export function citiesProblem(cities: string[]): "cities_too_many" | "city_too_long" | null {
  if (cities.length > MAX_CITIES) return "cities_too_many";
  return cities.some((c) => [...c].length > MAX_CITY_CHARS) ? "city_too_long" : null;
}

/**
 * Whether the ending proof was replaced and only the company's check is owed:
 * something waits, nothing is needed, and no approved document ends by the
 * service's end date.
 */
export function beingChecked(view: ServiceView): boolean {
  const asked = view.documents.filter((d) => d.country === view.details.country);
  const ending = (d: ServiceDocument) => !!d.expiry_date && !!view.valid_until && d.expiry_date <= view.valid_until;
  return asked.some((d) => d.state === "waiting")
    && asked.every((d) => d.state === "waiting" || (d.state === "approved" && !ending(d)));
}

/**
 * The first thing still missing before the service can be sent, or null:
 * `country`, `cities`, `cities_too_many`, `city_too_long`, `freight`,
 * `documents_unknown` or `document:<code>`.
 * Only the documents of the chosen country count.
 */
export function canSend(view: ServiceView, details: Details): string | null {
  if (!details.country) return "country";
  if (view.service === "pickup" || view.service === "last_mile") {
    if (details.cities.length === 0) return "cities";
    const over = citiesProblem(details.cities);
    if (over) return over;
  }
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

/** A read that fails is marked for the page, and still fails for its caller. */
export function markFailed(read: () => Promise<void>, onFail: () => void): () => Promise<void> {
  return () => read().catch((e) => {
    onFail();
    throw e;
  });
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
    // Only a refusal of what was sent is worth repeating; the rest is for programmers.
    const detail = status === 422 ? (message ?? "").replace(/^(Validation failed|Business rule violation): /, "") : "";
    if (status !== 409) return { kind: "failed", detail };
    await refresh();
    return { kind: "changed" };
  }
  await refresh();
  return null;
}

/** Whether a YYYY-MM-DD last day is before today. */
export function hasEnded(lastDay: string, today: Date): boolean {
  const pad = (n: number) => String(n).padStart(2, "0");
  return lastDay.slice(0, 10) < `${today.getFullYear()}-${pad(today.getMonth() + 1)}-${pad(today.getDate())}`;
}
