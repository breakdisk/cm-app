/** What a delivery order's track answer means to the person waiting for it. */
import type { KitchenView } from "@/lib/table-tracking";

/** The part of `GET /orders/:id/track` this page reads. */
export interface Track {
  status: string;
  cod_amount_cents: number;
  eta: { low_minutes: number; high_minutes: number } | null;
  kitchen: KitchenView[];
}

export interface Step {
  label: string;
  state: "done" | "now" | "next";
}

const HEADLINES: Record<string, string> = {
  placed: "We are finding a courier",
  awaiting_courier: "We are finding a courier",
  collecting: "The courier is on the way to the store",
  delivering: "Your order is on the way",
  delivered: "Delivered",
  cancelled: "This order was cancelled",
  failed: "This order could not be delivered",
};

const PREPARED = new Set(["ready", "collected", "served"]);

export function trackView(t: Track): { headline: string; steps: Step[]; cashCents: number; finished: boolean } {
  const kitchen = t.kitchen ?? [];
  const making = kitchen.filter((k) => k.status !== "refused");
  const refused = kitchen.length - making.length;

  const delivered = t.status === "delivered";
  const stopped = t.status === "cancelled" || t.status === "failed";
  const pickedUp =
    delivered || t.status === "delivering" || (making.length > 0 && making.every((k) => k.status === "collected"));
  const prepared = pickedUp || (making.length > 0 && making.every((k) => PREPARED.has(k.status)));
  const started = making.some((k) => k.status === "preparing" || PREPARED.has(k.status));

  const step = (label: string, done: boolean, now: boolean): Step => ({
    label,
    state: done ? "done" : now ? "now" : "next",
  });
  const preparing =
    refused === 0 ? "Preparing" : making.length === 0 ? "The store couldn't take your order" : "Part of your order couldn't be made";

  return {
    headline: HEADLINES[t.status] ?? "Your order",
    // A stopped order has no step in progress, whatever the kitchen last said.
    steps: [
      step("Ordered", true, false),
      step(preparing, !stopped && prepared, !stopped && started),
      step("Picked up", !stopped && pickedUp, !stopped && prepared),
      step("Delivered", delivered, !stopped && pickedUp),
    ],
    cashCents: stopped ? 0 : t.cod_amount_cents,
    finished: delivered || stopped,
  };
}

export function etaText(t: Track): string | null {
  if (!t.eta) return null;
  const { low_minutes: low, high_minutes: high } = t.eta;
  return low === high ? `${low} min` : `${low} to ${high} min`;
}
