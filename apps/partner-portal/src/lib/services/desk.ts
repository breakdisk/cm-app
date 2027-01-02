/**
 * Which form of the Services page is open, and which service has an upload, a
 * save or a switch running. While one runs, no form is opened or closed and
 * nothing else starts, so that its answer is always shown where it was asked.
 */
import type { ServiceName, ServiceState, ServiceView } from "@/lib/api/partner-services";

export interface Desk {
  opened: ServiceName | null;
  busy: ServiceName | null;
}

/** Only the company reopens a stopped service, so it takes nothing from the partner. */
export const hasForm = (state: ServiceState): boolean => state !== "stopped";

export const openForm = (desk: Desk, service: ServiceName): Desk => (desk.busy ? desk : { ...desk, opened: service });

export const closeForm = (desk: Desk): Desk => (desk.busy ? desk : { ...desk, opened: null });

/** Null = something else is still running. */
export const begin = (desk: Desk, service: ServiceName): Desk | null => (desk.busy ? null : { ...desk, busy: service });

export const finish = (desk: Desk): Desk => ({ ...desk, busy: null });

/** A saved service closes its own form and no other. */
export const saved = (desk: Desk, service: ServiceName): Desk =>
  (desk.opened === service ? { ...desk, opened: null } : desk);

/**
 * The documents a stopped service still takes: reopening it needs them in order.
 * None for a carried-over service, which reopens without proof.
 */
export function stoppedProof(view: ServiceView): ServiceView["documents"] {
  if (view.state !== "stopped" || view.carried_over) return [];
  const { country } = view.pending_details ?? view.details;
  return view.documents.filter((d) => d.country === country);
}
