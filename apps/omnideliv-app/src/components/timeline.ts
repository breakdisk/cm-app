/**
 * Timeline event types are the server's machine names (`services/omnideliv`
 * `telemetry::event_type`). A customer only ever sees the wording here.
 *
 * Anything not listed is hidden rather than shown raw: a new internal event
 * must never turn up on a customer's phone as `vendor_leg.something`.
 */
const EVENT_LABEL: Record<string, string> = {
  "order.placed":             "Order placed",
  "payment.authorized":       "Payment held on your card",
  "payment.captured":         "Payment taken",
  "payment.voided":           "Payment hold released",
  "payment.refund_requested": "Refund requested",
  "payment.refunded":         "Refunded",
  // Ops has been alerted that a restaurant hasn't answered. Said without
  // blame and without any reason the restaurant gave.
  "vendor_leg.unanswered":    "We're chasing the restaurant for an answer",
  "courier.claimed":          "Courier accepted",
  "courier.reoffered":        "Looking again for a courier",
  "courier.arrived":          "Courier arrived at a stop",
  "vendor_leg.picked_up":     "Picked up",
  "vendor_leg.settled":       "Served",
  "vendor_leg.failed":        "A shop couldn't fulfil their part",
  "order.delivered":          "Delivered",
  "order.cancelled":          "Cancelled",
  "order.failed":             "Order failed",
  "order.escalated":          "We're looking into a delay",
};

/** The customer's wording for an event, or `null` to leave it off the timeline. */
export function eventLabel(eventType: string): string | null {
  return EVENT_LABEL[eventType] ?? null;
}
