import { describe, expect, it } from "@jest/globals";
import {
  ageText, canCancel, canReoffer, cancelMoneyText, cancelOutcome, heldText, loadError, money, noteLabel,
  paymentText, reasonText, reofferOutcome, reportOutcome, reportText, resolveMoneyText, resolveOutcome,
  statusText, type OrderFacts,
} from "./view";

const cash: OrderFacts = {
  status: "awaiting_courier", payment_method: "cod", payment_status: "pending",
  delivery_lat: 14.6, delivery_lng: 121,
};
const online = (payment_status: string): OrderFacts => ({ ...cash, payment_method: "online", payment_status });

describe("labels", () => {
  it("never shows raw codes", () => {
    expect(statusText("awaiting_courier")).toBe("Waiting for a courier");
    expect(statusText("something_new")).toBe("Unknown status");
    expect(reasonText("cannot_pay")).toBe("Customer could not pay");
    expect(reasonText("something_new")).toBe("Other problem");
    expect(paymentText(cash)).toBe("Cash on delivery");
    expect(paymentText(online("authorized"))).toBe("Online, card held");
    expect(paymentText(online("captured"))).toBe("Online, charged");
  });

  it("writes money and age", () => {
    expect(money(123405)).toBe("₱1,234.05");
    expect(ageText(12)).toBe("12 min");
    expect(ageText(185)).toBe("3 h 5 min");
    expect(ageText(3000)).toBe("2 d 2 h");
  });
});

describe("allowed actions", () => {
  it("offers again only when the server would", () => {
    expect(canReoffer(cash)).toBe(true);
    expect(canReoffer(online("authorized"))).toBe(true);
    expect(canReoffer(online("pending"))).toBe(false);
    expect(canReoffer({ ...cash, status: "collecting" })).toBe(false);
    expect(canReoffer({ ...cash, delivery_lat: null })).toBe(false);
  });

  it("cancels only orders no courier holds and that have not ended", () => {
    expect(canCancel(cash)).toBe(true);
    for (const status of ["collecting", "delivering", "delivered", "failed"]) {
      expect(canCancel({ ...cash, status })).toBe(false);
    }
  });
});

describe("cancelMoneyText", () => {
  it("says what happens in each payment state", () => {
    expect(cancelMoneyText(cash)).toContain("nothing to refund");
    expect(cancelMoneyText(online("authorized"))).toContain("releases the hold");
    expect(cancelMoneyText(online("captured"))).toContain("full refund");
    expect(cancelMoneyText(online("pending"))).toContain("not released automatically");
    expect(cancelMoneyText(online("refund_pending"))).toContain("already been requested");
    expect(cancelMoneyText(online("refunded"))).toContain("already been refunded");
    expect(cancelMoneyText(online("voided"))).toContain("No money");
    expect(cancelMoneyText(online("mystery"))).toContain("Check the payment");
  });
});

describe("resolveMoneyText", () => {
  it("covers every way of paying, since a report does not say which", () => {
    const failed = resolveMoneyText("failed").join(" ");
    for (const part of ["full refund", "hold", "Cash", "attempt fee", "already delivered or cancelled"]) {
      expect(failed).toContain(part);
    }
    expect(resolveMoneyText("retry").join(" ")).toContain("No money moves");
  });
});

describe("a courier who is not responding", () => {
  it("names the reason and the note", () => {
    expect(reasonText("courier_unresponsive")).toBe("Courier not responding");
    expect(noteLabel("courier_unresponsive")).toBe("Note");
    expect(noteLabel("cannot_pay")).toBe("Courier note");
  });

  it("does not promise an attempt fee for that reason only", () => {
    const unresponsive = resolveMoneyText("failed", "courier_unresponsive").join(" ");
    expect(unresponsive).toContain("The courier is not paid an attempt fee.");
    expect(unresponsive).not.toContain("is paid the attempt fee");
    expect(unresponsive).toContain("full refund");
    expect(resolveMoneyText("failed", "cannot_pay")).toContain("The courier is paid the attempt fee, if the job has one.");
  });

  it("says how long, or when it was ordered if the claim time is unknown", () => {
    expect(heldText({ minutes_held: 95, held_since_is_placed_at: false })).toBe("Held for 1 h 35 min");
    expect(heldText({ minutes_held: 95, held_since_is_placed_at: true }))
      .toBe("Ordered 1 h 35 min ago. When the courier took it is not known.");
  });

  it("says before confirming what reporting does and what failing would do", () => {
    const captured = reportText(online("captured")).join(" ");
    expect(captured).toContain("Try calling the courier first.");
    expect(captured).toContain("does not end the delivery");
    expect(captured).toContain("Courier reports");
    expect(captured).toContain("mark it as failed");
    expect(captured).toContain("full refund is requested automatically");
    expect(reportText(online("authorized")).join(" ")).toContain("hold on their card is released");
    const cod = reportText(cash).join(" ");
    expect(cod).toContain("nothing to refund");
    expect(cod).toContain("may be holding the goods");
    expect(reportText(online("mystery")).join(" ")).toContain("Check the payment");
    expect(reportText(online("refunded")).join(" ")).toContain("no new refund");
  });

  it("words the outcome of a report", () => {
    const body = (created: boolean) => JSON.stringify({ exception_id: "x", reason: "courier_unresponsive", created });
    expect(reportOutcome(200, body(true)).tone).toBe("success");
    expect(reportOutcome(200, body(true)).text).toContain("Courier reports");
    expect(reportOutcome(200, body(false)).text).toContain("already reported");
    expect(reportOutcome(404, "").text).toContain("Refresh the list");
    expect(reportOutcome(403, "").text).toContain("permission");
    for (const o of [reportOutcome(null, ""), reportOutcome(502, ""), reportOutcome(200, "<html>")]) {
      expect(o.text).toContain("Refresh and check");
    }
  });
});

describe("action outcomes", () => {
  it("reports a re-offer, including nobody available", () => {
    expect(reofferOutcome(200, '{"offered_to":2,"radius_km":12}').text).toBe("Offered to 2 courier(s) within 12 km.");
    expect(reofferOutcome(200, '{"offered_to":0,"radius_km":12}').tone).toBe("warning");
    expect(reofferOutcome(409, '{"error":"order is not awaiting a courier"}').text)
      .toBe("This order is no longer waiting for a courier.");
    expect(reofferOutcome(409, '{"error":"order has no delivery point to offer to"}').text)
      .toContain("no delivery location");
  });

  it("reports what a cancel did with the money", () => {
    const body = (payment_status: string, refund_requested = false) =>
      JSON.stringify({ status: "cancelled", payment_status, refund_requested });
    expect(cancelOutcome(200, body("pending")).text).toBe("Order cancelled. No payment had been taken.");
    expect(cancelOutcome(200, body("voided")).text).toContain("hold on their card was released");
    expect(cancelOutcome(200, body("refund_pending", true)).text).toContain("refund has been requested");
    expect(cancelOutcome(200, body("captured")).tone).toBe("warning");
  });

  it("words the server's refusals", () => {
    expect(cancelOutcome(409, "a courier holds this order; resolve it through POST /v1/x").text)
      .toContain("A courier now holds this order");
    expect(cancelOutcome(409, "illegal transition").text).toContain("already ended");
    expect(cancelOutcome(502, "payments did not release the hold — nothing was changed, retry").text)
      .toContain("Nothing was changed");
    expect(cancelOutcome(403, "forbidden").text).toContain("permission");
    expect(resolveOutcome("failed", 409, "").text).toContain("already resolved");
    expect(resolveOutcome("retry", 200, "").tone).toBe("success");
  });

  it("asks ops to check after an unknown outcome", () => {
    const unknown = [
      reofferOutcome(null, ""), reofferOutcome(502, '{"error":"dispatch unavailable"}'), reofferOutcome(200, "<html>"),
      cancelOutcome(null, ""), cancelOutcome(502, "Bad Gateway"), cancelOutcome(500, "internal error"),
      cancelOutcome(200, ""), resolveOutcome("failed", null, ""), resolveOutcome("failed", 504, ""),
    ];
    for (const o of unknown) {
      expect(o.text).toContain("Refresh and check");
      expect(o.tone).toBe("error");
    }
  });

  it("words a list that could not load", () => {
    expect(loadError(403)).toEqual({ forbidden: true, text: "You do not have permission to see this." });
    expect(loadError(null).forbidden).toBe(false);
    expect(loadError(500).text).toContain("could not load");
  });
});

describe("a cash order with a refused store", () => {
  it("says what the courier actually collects", () => {
    expect(paymentText({ ...cash, grand_total_cents: 1000, cod_amount_cents: 600 }))
      .toBe("Cash on delivery, ₱6.00 to collect");
    expect(paymentText({ ...cash, grand_total_cents: 1000, cod_amount_cents: 1000 }))
      .toBe("Cash on delivery");
  });
});
