/**
 * The services a partner applied for (carrier service), with the rules the
 * company's screens apply before they offer a decision.
 */
import { createApiClient } from "./client";

export type ServiceName =
  | "balikbayan_box" | "pickup" | "last_mile" | "freight"
  | "microhub" | "hub" | "relocation" | "fulfillment";
export type Country = "UAE" | "PH";
export type Mode = "road" | "sea" | "air";
export type ServiceState =
  | "not_offered" | "draft" | "waiting" | "open" | "sent_back" | "paused" | "stopped" | "expired";
export type DocumentState = "missing" | "waiting" | "approved" | "rejected" | "expired" | "unknown";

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
  closed_because: string | null;
  documents: ServiceDocument[];
}

export interface ServiceList {
  partner_active: boolean;
  enforced: boolean;
  documents_available: boolean;
  services: ServiceView[];
}

export interface ServiceEvent {
  version: number;
  action: string;
  reason: string | null;
  actor: "partner" | "company" | "system";
  created_at: string;
}

export interface Application {
  carrier_id: string;
  carrier_name: string;
  service: ServiceName;
  submitted_at: string | null;
  is_change: boolean;
}

export interface OpenPartner {
  carrier_id: string;
  name: string;
}

/** What a partner still has to finish. A part that could not be loaded is null. */
export interface OpenWork {
  carrier: {
    parcels: number;
    truck_bookings: { id: string; awb: string; status: string }[];
    truck_bookings_total: number;
  } | null;
  /** Box orders in a customer's hands. */
  boxes: { data: { id: string; customer_name: string; boxes: number }[]; total: number } | null;
  /** Box orders whose packing is on its way, or failed; null = not counted. */
  packing: number | null;
  packingFailed: number | null;
}

export type Decision = "approve" | "sendBack" | "stop";
/** What asks in a dialog; a document is rejected with a reason too. */
export type DialogKind = Decision | "rejectDocument";

/** What went wrong: `changed` is a 409. `detail` is the server's sentence, or "". */
export interface Problem {
  kind: "changed" | "failed";
  detail: string;
}

export type BlockerReason = Exclude<DocumentState, "approved"> | "no_end_date";

export const MAX_REASON_CHARS = 500;
export const EXPIRY_WARNING_DAYS = 30;

const carrier = (id: string) => `/v1/carriers/${id}`;
const PATHS: Record<Decision, string> = { approve: "approve", sendBack: "send-back", stop: "stop" };

export const partnerServicesApi = {
  async list(carrierId: string): Promise<ServiceList> {
    const { data } = await createApiClient().get<{ data: ServiceList }>(`${carrier(carrierId)}/services`);
    return data.data;
  },

  /** `version` is the one the person was looking at. */
  async decide(carrierId: string, service: ServiceName, decision: Decision, version: number, reason: string): Promise<void> {
    await createApiClient().post(
      `${carrier(carrierId)}/services/${service}/${PATHS[decision]}`,
      decision === "approve" ? { version } : { version, reason: reason.trim() },
    );
  },

  async events(carrierId: string, service: ServiceName): Promise<ServiceEvent[]> {
    const { data } = await createApiClient().get<{ data: ServiceEvent[] }>(`${carrier(carrierId)}/services/${service}/events`);
    return data.data;
  },

  async openWork(carrierId: string): Promise<OpenWork> {
    const client = createApiClient();
    const orders = (state: string, limit: number) =>
      client.get<{ data: { id: string; customer_name: string; boxes: unknown[] }[]; total: number }>("/v1/box-orders", {
        params: { carrier_id: carrierId, state, limit, offset: 0 },
      });
    // Only the count is shown of the orders without their packing.
    const [work, boxes, packing, packingFailed] = await Promise.allSettled([
      client.get<{ data: NonNullable<OpenWork["carrier"]> }>(`${carrier(carrierId)}/open-work`),
      orders("with_customer", 100),
      orders("packing_ordered", 1),
      orders("packing_failed", 1),
    ]);
    const total = (read: typeof packing) => (read.status === "fulfilled" ? read.value.data.total : null);
    return {
      carrier: work.status === "fulfilled" ? work.value.data.data : null,
      boxes: boxes.status === "fulfilled"
        ? {
            data: boxes.value.data.data.map((o) => ({ id: o.id, customer_name: o.customer_name, boxes: o.boxes.length })),
            total: boxes.value.data.total,
          }
        : null,
      packing: total(packing),
      packingFailed: total(packingFailed),
    };
  },

  async applications(): Promise<{ data: Application[]; total: number }> {
    const { data } = await createApiClient().get<{ data: Application[]; total: number }>("/v1/carriers/service-applications");
    return data;
  },

  async openFor(service: ServiceName): Promise<OpenPartner[]> {
    const { data } = await createApiClient().get<{ data: OpenPartner[] }>(`/v1/carriers/open-for/${service}`);
    return data.data;
  },

  async activeDrivers(carrierId: string): Promise<number> {
    const { data } = await createApiClient().get<{ data: { carrier_id: string | null; is_active: boolean }[] }>("/v1/drivers");
    return data.data.filter((d) => d.carrier_id === carrierId && d.is_active).length;
  },
};

/** The server's advice for an old version: the screen has already read the list again. */
const RELOAD_ADVICE = /Reload the page and try again/;

/** The server's sentence reaches the page only for a 409 or 422. */
export function problemFrom(error: unknown): Problem {
  const { status, message } = (error ?? {}) as { status?: number; message?: string };
  const detail = status === 409 || status === 422
    ? (message ?? "").replace(/^(Conflict|Validation failed|Business rule violation): /, "")
    : "";
  return { kind: status === 409 ? "changed" : "failed", detail: RELOAD_ADVICE.test(detail) ? "" : detail };
}

/**
 * The approved services that rest on this kind of document: refusing an approved
 * one sends them back. A carried-over service rests on none.
 */
export function restingOn(services: ServiceView[], doc: Pick<ServiceDocument, "country" | "code">): ServiceName[] {
  return services
    .filter((s) => (s.state === "open" || s.state === "paused" || s.state === "expired")
      && !s.carried_over
      && s.details.country === doc.country
      && s.documents.some((d) => d.country === doc.country && d.code === doc.code))
    .map((s) => s.service);
}

/**
 * Whether Balikbayan Box, open now, stops taking orders with this: it needs
 * Pickup, which is being stopped or sent back for a refused document.
 */
export function closesBoxes(
  services: ServiceView[], kind: DialogKind, service: ServiceName, doc?: ServiceDocument,
): boolean {
  const losesPickup = kind === "stop" ? service === "pickup"
    : kind === "rejectDocument" && doc?.state === "approved" && restingOn(services, doc).includes("pickup");
  return losesPickup && services.some((s) => s.service === "balikbayan_box" && s.state === "open");
}

/** A carried-over service was approved on no documents, and reopens the same way. */
const reopensWithoutProof = (view: ServiceView) => view.state === "stopped" && view.carried_over;

/** The country an approval looks at: the change's first. */
export const countryOf = (view: ServiceView): Country | null => (view.pending_details ?? view.details).country;

export function decisions(view: ServiceView): Decision[] {
  const change = view.pending_details !== null;
  const approved = view.state === "open" || view.state === "paused" || view.state === "expired";
  const all: Decision[] = [];
  if (view.state === "waiting" || view.state === "stopped" || change) all.push("approve");
  if (view.state === "waiting" || change) all.push("sendBack");
  if (approved) all.push("stop");
  return all;
}

/** The day it is where the documents are, as the server counts it. */
function dayIn(country: Country, now: Date): string {
  const hours = country === "UAE" ? 4 : 8;
  return new Date(now.getTime() + hours * 3_600_000).toISOString().slice(0, 10);
}

/** Each document that keeps the service from being approved, and why. */
export function blockers(view: ServiceView, now = new Date()): { code: string; name: string; why: BlockerReason }[] {
  const country = countryOf(view);
  if (!country || reopensWithoutProof(view)) return [];
  const today = dayIn(country, now);
  return view.documents
    .filter((d) => d.country === country)
    .flatMap((d) => {
      const why: BlockerReason | null = d.state !== "approved" ? d.state
        : d.expiry_date && d.expiry_date < today ? "expired"
        : d.needs_end_date && !d.expiry_date ? "no_end_date"
        : null;
      return why ? [{ code: d.code, name: d.name, why }] : [];
    });
}

export function canApprove(view: ServiceView, now = new Date()): boolean {
  if (!decisions(view).includes("approve")) return false;
  if (reopensWithoutProof(view)) return true;
  // The server refuses an approval that rests on no document.
  const country = countryOf(view);
  return view.documents.some((d) => d.country === country) && blockers(view, now).length === 0;
}

/** A warning, never a refusal: these two need the partner's own drivers. */
export function driverWarning(service: ServiceName, activeDrivers: number | null): boolean {
  return (service === "pickup" || service === "last_mile") && activeDrivers === 0;
}

export function reasonProblem(kind: DialogKind, reason: string): "required" | "too_long" | null {
  if (kind === "approve") return null;
  const given = reason.trim();
  if (!given) return "required";
  return [...given].length > MAX_REASON_CHARS ? "too_long" : null;
}

/** Whether a YYYY-MM-DD end date is today or within the warning days. */
export function endsSoon(lastDay: string | null, today: Date): boolean {
  if (!lastDay) return false;
  const [y, m, d] = lastDay.split("-").map(Number);
  const days = (Date.UTC(y, m - 1, d) - Date.UTC(today.getFullYear(), today.getMonth(), today.getDate())) / 86_400_000;
  return days >= 0 && days <= EXPIRY_WARNING_DAYS;
}

const DECIDED = "partner-services:decided";

/** Tells the menu count and the waiting list that a decision was made. */
export const announceDecision = () => window.dispatchEvent(new Event(DECIDED));

export function onDecision(listener: () => void): () => void {
  window.addEventListener(DECIDED, listener);
  return () => window.removeEventListener(DECIDED, listener);
}

/** Whether a YYYY-MM-DD last day is before today. */
export function hasEnded(lastDay: string, today: Date): boolean {
  const pad = (n: number) => String(n).padStart(2, "0");
  return lastDay.slice(0, 10) < `${today.getFullYear()}-${pad(today.getMonth() + 1)}-${pad(today.getDate())}`;
}
