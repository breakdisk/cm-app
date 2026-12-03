/**
 * What the customer is told about each restaurant's kitchen. Pure, so the
 * wording and the show/hide rules are testable without rendering.
 */
import type { KitchenView, TrackResponse } from "@/api/tracking";

type OrderStatus = TrackResponse["status"];

/** One line per restaurant. `fmtTime` turns an RFC 3339 instant into local h:mm. */
export function kitchenLine(k: KitchenView, fmtTime: (iso: string) => string): string {
  const name = k.vendor_name || "Restaurant";
  switch (k.status) {
    case "waiting":
      return `Waiting for ${name} to accept`;
    case "preparing": {
      const at = k.expected_ready_at ? fmtTime(k.expected_ready_at) : "";
      return at ? `${name} is preparing it · ready about ${at}` : `${name} is preparing it`;
    }
    case "ready":
      return `Ready at ${name}`;
    case "collected":
      return `Collected from ${name}`;
    case "served":
      return `Served by ${name}`;
    case "refused":
      return `${name} couldn't take this part of your order`;
    case "problem":
      return `There was a problem with ${name}'s part of your order. We'll be in touch.`;
  }
}

/**
 * Every restaurant refused or had a problem, so nothing is coming. False with
 * no kitchen at all: an older server says nothing, and nothing is not a refusal.
 */
export function kitchenRefused(kitchen: KitchenView[]): boolean {
  return kitchen.length > 0 && kitchen.every((k) => k.status === "refused" || k.status === "problem");
}

/** The kitchen matters while food is being made, and afterwards only to explain a failure. */
export function showKitchen(status: OrderStatus, kitchen: KitchenView[]): boolean {
  if (kitchen.length === 0) return false;
  if (status === "placed" || status === "awaiting_courier" || status === "collecting") return true;
  if (status === "cancelled" || status === "failed") {
    return kitchen.some((k) => k.status === "refused" || k.status === "problem");
  }
  return false;
}

/**
 * A better sub-line than "Finding you a courier" when one restaurant is the
 * thing being waited on. Null leaves the screen's own line in place.
 */
export function headlineSub(status: OrderStatus, kitchen: KitchenView[]): string | null {
  // The server cancels a delivery order every restaurant refused.
  if (status === "cancelled") {
    return kitchenRefused(kitchen) ? "The restaurant couldn't take your order." : null;
  }
  if (status !== "placed" && status !== "awaiting_courier") return null;
  if (kitchenRefused(kitchen)) {
    return "The restaurant couldn't take your order. We'll be in touch.";
  }
  if (kitchen.length !== 1) return null;
  switch (kitchen[0].status) {
    case "waiting":
      return "Waiting for the restaurant to accept";
    case "preparing":
      return "The restaurant is preparing your order";
    case "ready":
      return "Your order is ready. Finding you a courier";
    default:
      return null;
  }
}
