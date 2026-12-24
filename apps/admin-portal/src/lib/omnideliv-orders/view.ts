/**
 * Words and rules for the Delivery orders page. The rules mirror the services:
 * omnideliv `recovery_service::reoffer_order` and `order_resolution.rs`, and
 * field-ops `resolve_exception` and `report_job`.
 */

export interface OrderFacts {
  status:         string;
  payment_method: string;
  payment_status: string;
  delivery_lat:   number | null;
  delivery_lng:   number | null;
  grand_total_cents?: number;
  /** Cash due at the door. Absent from an older server. */
  cod_amount_cents?:  number;
}

export type Resolution = "retry" | "failed";

export interface Outcome {
  tone: "success" | "warning" | "error";
  text: string;
}

/** Raised by ops on the courier's behalf, so no attempt fee is paid. */
const UNRESPONSIVE = "courier_unresponsive";
const UNRESPONSIVE_TEXT = "Courier not responding";

const STATUS: Record<string, string> = {
  placed:           "Placed, not yet offered",
  awaiting_courier: "Waiting for a courier",
  collecting:       "Courier is collecting",
  delivering:       "Out for delivery",
  delivered:        "Delivered",
  cancelled:        "Cancelled",
  failed:           "Delivery failed",
};

const REASON: Record<string, string> = {
  customer_unreachable: "Customer could not be reached",
  address_unreachable:  "Address could not be reached",
  customer_refused:     "Customer refused the goods",
  cannot_pay:           "Customer could not pay",
  goods_damaged:        "Goods damaged",
  courier_blocked:      "Courier cannot continue (accident, breakdown or safety)",
  courier_unresponsive: UNRESPONSIVE_TEXT,
};

const PAYMENT: Record<string, string> = {
  pending:        "not paid yet",
  authorized:     "card held",
  captured:       "charged",
  voided:         "hold released",
  failed:         "payment failed",
  refund_pending: "refund requested",
  refunded:       "refunded",
};

export const statusText = (s: string) => STATUS[s] ?? "Unknown status";
export const reasonText = (r: string) => REASON[r] ?? "Other problem";

export function paymentText(o: OrderFacts): string {
  if (o.payment_method === "cod") {
    // A refused store takes its goods off what the courier collects.
    return o.cod_amount_cents != null && o.cod_amount_cents !== o.grand_total_cents
      ? `Cash on delivery, ${money(o.cod_amount_cents)} to collect`
      : "Cash on delivery";
  }
  return `Online, ${PAYMENT[o.payment_status] ?? "payment state unknown"}`;
}

export function money(cents: number): string {
  return `₱${(cents / 100).toLocaleString("en-PH", { minimumFractionDigits: 2, maximumFractionDigits: 2 })}`;
}

export function ageText(minutes: number): string {
  if (minutes < 60) return `${minutes} min`;
  const hours = Math.floor(minutes / 60);
  if (hours < 24) return `${hours} h ${minutes % 60} min`;
  return `${Math.floor(hours / 24)} d ${hours % 24} h`;
}

/** The note on an ops report is the operator's, not the courier's. */
export const noteLabel = (reason: string) => (reason === UNRESPONSIVE ? "Note" : "Courier note");

export function heldText(o: { minutes_held: number; held_since_is_placed_at: boolean }): string {
  return o.held_since_is_placed_at
    ? `Ordered ${ageText(o.minutes_held)} ago. When the courier took it is not known.`
    : `Held for ${ageText(o.minutes_held)}`;
}

export function canReoffer(o: OrderFacts): boolean {
  return (
    (o.status === "placed" || o.status === "awaiting_courier") &&
    (o.payment_method !== "online" || o.payment_status === "authorized") &&
    o.delivery_lat != null &&
    o.delivery_lng != null
  );
}

export function canCancel(o: OrderFacts): boolean {
  return !["collecting", "delivering", "delivered", "failed"].includes(o.status);
}

export function cancelMoneyText(o: OrderFacts): string {
  if (o.payment_method === "cod") {
    return "This is a cash order. No money has been taken, so there is nothing to refund.";
  }
  switch (o.payment_status) {
    case "authorized":
      return "The customer's card has a hold, not a charge. Cancelling releases the hold. If the hold cannot be released, the order is not cancelled.";
    case "captured":
      return "The customer has been charged. Cancelling asks for a full refund automatically. If that request does not go through, the order stays cancelled and the request is retried automatically.";
    case "pending":
      return "No payment has been received. If the customer completes payment after you cancel, the hold on their card is not released automatically.";
    case "voided":
    case "failed":
      return "No money is held or charged, so there is nothing to refund.";
    case "refund_pending":
      return "A refund has already been requested. Cancelling does not request another.";
    case "refunded":
      return "The customer has already been refunded.";
    default:
      return "We cannot tell what was paid. Check the payment before you cancel.";
  }
}

/** What marking the delivery failed would later do with this order's money. */
function failedMoneyText(o: OrderFacts): string {
  if (o.payment_method === "cod") {
    return "This is a cash order, so there is nothing to refund. The courier may be holding the goods.";
  }
  switch (o.payment_status) {
    case "captured":
      return "The customer has been charged. A full refund is requested automatically.";
    case "authorized":
      return "The customer's card has a hold, not a charge. The hold on their card is released.";
    case "pending":
    case "voided":
    case "failed":
      return "No money is held or charged, so there is nothing to refund.";
    case "refund_pending":
    case "refunded":
      return "A refund has already been requested, so no new refund is made.";
    default:
      return "We cannot tell what was paid. Check the payment first.";
  }
}

export function reportText(o: OrderFacts): string[] {
  return [
    "Try calling the courier first.",
    "This reports the job. It does not end the delivery yet.",
    "The next step is under Courier reports. There you can mark it as failed.",
    `If you then mark it as failed: ${failedMoneyText(o)}`,
  ];
}

export function resolveMoneyText(resolution: Resolution, reason?: string): string[] {
  if (resolution === "retry") {
    return ["The courier keeps the job and tries again. No money moves."];
  }
  return [
    "This ends the delivery. It cannot be undone.",
    "This report does not say how the customer paid. If they were charged online, a full refund is requested automatically. If their card only has a hold, the hold is released. Cash orders: nothing was taken, so nothing is refunded.",
    reason === UNRESPONSIVE
      ? "The courier is not paid an attempt fee."
      : "The courier is paid the attempt fee, if the job has one.",
    "If the order was already delivered or cancelled, no refund is made from here.",
  ];
}

const UNKNOWN: Outcome = {
  tone: "error",
  text: "We could not tell whether that went through. Refresh and check before trying again.",
};

const refused = (text: string): Outcome => ({ tone: "error", text });

function parse(body: string): Record<string, unknown> | null {
  try {
    const v: unknown = JSON.parse(body);
    return typeof v === "object" && v !== null ? (v as Record<string, unknown>) : null;
  } catch {
    return null;
  }
}

/** Refusals every action shares; `null` when the outcome cannot be known. */
function commonRefusal(status: number | null): Outcome | null {
  if (status === null || status === 408 || status >= 500) return null;
  if (status === 401) return refused("Your session ended. Sign in again.");
  if (status === 403) return refused("You do not have permission to do this.");
  if (status === 404) return refused("It was not found. Refresh the list.");
  if (status === 429) return refused("Too many requests. Wait a moment and try again.");
  return refused("The server refused this. Nothing was changed.");
}

/** `status` is null when no response arrived; the same for the two below. */
export function reofferOutcome(status: number | null, body: string): Outcome {
  if (status === 200) {
    const b = parse(body);
    if (typeof b?.offered_to !== "number") return UNKNOWN;
    return b.offered_to === 0
      ? { tone: "warning", text: `No courier was available within ${b.radius_km} km. Try again later.` }
      : { tone: "success", text: `Offered to ${b.offered_to} courier(s) within ${b.radius_km} km.` };
  }
  if (status === 409) {
    return refused(
      body.includes("delivery point")
        ? "This order has no delivery location, so it cannot be offered."
        : "This order is no longer waiting for a courier.",
    );
  }
  return commonRefusal(status) ?? UNKNOWN;
}

export function cancelOutcome(status: number | null, body: string): Outcome {
  if (status === 200) {
    const payment = parse(body)?.payment_status;
    switch (payment) {
      case "pending":
        return { tone: "success", text: "Order cancelled. No payment had been taken." };
      case "voided":
        return { tone: "success", text: "Order cancelled. The hold on their card was released." };
      case "refund_pending":
        return { tone: "success", text: "Order cancelled. A refund has been requested." };
      case "refunded":
        return { tone: "success", text: "Order cancelled. The customer has been refunded." };
      case "failed":
        return { tone: "success", text: "Order cancelled. The payment had failed, so nothing is owed." };
      case "captured":
        return {
          tone: "warning",
          text: "Order cancelled, but the refund request has not gone through yet. It is retried automatically.",
        };
      default:
        return UNKNOWN;
    }
  }
  // The service says so only when a hold could not be released and it saved nothing.
  if (status === 502 && body.includes("nothing was changed")) {
    return refused("The hold on their card could not be released. Nothing was changed, so you can try again.");
  }
  if (status === 409) {
    return refused(
      body.includes("courier holds")
        ? "A courier now holds this order, so it cannot be cancelled here. Use their report under Courier reports."
        : "This order has already ended and cannot be cancelled.",
    );
  }
  return commonRefusal(status) ?? UNKNOWN;
}

export function reportOutcome(status: number | null, body: string): Outcome {
  if (status === 200) {
    const created = parse(body)?.created;
    if (typeof created !== "boolean") return UNKNOWN;
    return created
      ? { tone: "success", text: "Reported. The delivery has not ended. Go to Courier reports for the next step." }
      : { tone: "warning", text: "This job was already reported. See Courier reports." };
  }
  if (status === 404) {
    return refused("No courier job was found for this order. It may have just ended. Refresh the list.");
  }
  return commonRefusal(status) ?? UNKNOWN;
}

export function resolveOutcome(resolution: Resolution, status: number | null, _body: string): Outcome {
  if (status === 200) {
    return {
      tone: "success",
      text: resolution === "retry"
        ? "Saved. The courier keeps the job and tries again."
        : "Saved. The delivery is marked as failed.",
    };
  }
  if (status === 409) {
    return refused("This report was already resolved another way, or the courier no longer holds the job. Refresh the list.");
  }
  return commonRefusal(status) ?? UNKNOWN;
}

export function loadError(status: number | null): { forbidden: boolean; text: string } {
  return status === 403
    ? { forbidden: true, text: "You do not have permission to see this." }
    : { forbidden: false, text: "This list could not load. Try Refresh." };
}
