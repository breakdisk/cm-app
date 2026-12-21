import { describe, it, expect, beforeEach } from "@jest/globals";

// `jest` is hoisted-global at runtime (needed for jest.mock hoisting); only the type is declared.
declare const jest: typeof import("@jest/globals").jest;

const authFetch = jest.fn<(url: string, init?: RequestInit) => Promise<Response>>();
jest.mock("@/lib/auth/auth-fetch", () => ({ authFetch: (...a: [string, RequestInit?]) => authFetch(...a) }));
jest.mock("@/lib/api/endpoints", () => ({ API_BASE: "http://api" }));

import {
  canDispute, disputeBooking, bookingRefusalMessage, MarketplaceApiError,
  type MarketplaceBooking,
} from "./marketplace";

const NOW = new Date("2026-12-21T12:00:00Z");
const hoursAgo = (h: number) => new Date(NOW.getTime() - h * 3600_000).toISOString();

function booking(over: Partial<MarketplaceBooking>): MarketplaceBooking {
  return { status: "in_transit", delivered_at: null, disputed_at: null, dispute_reason: null, ...over } as MarketplaceBooking;
}

describe("canDispute", () => {
  it("in transit -> true", () => expect(canDispute(booking({}), NOW)).toBe(true));
  it("delivered 47h ago -> true", () =>
    expect(canDispute(booking({ status: "delivered", delivered_at: hoursAgo(47) }), NOW)).toBe(true));
  it("delivered exactly 48h ago -> true", () =>
    expect(canDispute(booking({ status: "delivered", delivered_at: hoursAgo(48) }), NOW)).toBe(true));
  it("delivered 49h ago -> false", () =>
    expect(canDispute(booking({ status: "delivered", delivered_at: hoursAgo(49) }), NOW)).toBe(false));
  it("already disputed -> false", () =>
    expect(canDispute(booking({ disputed_at: hoursAgo(1), dispute_reason: "x" }), NOW)).toBe(false));
  it("resolved booking (delivered, disputed_at set) -> false", () =>
    expect(canDispute(booking({ status: "delivered", delivered_at: hoursAgo(1), disputed_at: hoursAgo(2) }), NOW)).toBe(false));
  it("other statuses -> false", () => {
    expect(canDispute(booking({ status: "accepted" }), NOW)).toBe(false);
    expect(canDispute(booking({ status: "delivered", delivered_at: null }), NOW)).toBe(false);
  });
  it("honours a custom window", () =>
    expect(canDispute(booking({ status: "delivered", delivered_at: hoursAgo(10) }), NOW, 6)).toBe(false));
});

describe("disputeBooking", () => {
  beforeEach(() => authFetch.mockReset());

  it("POSTs the reason and unwraps the booking", async () => {
    authFetch.mockResolvedValue(new Response(JSON.stringify({ booking: { id: "b1", status: "disputed" } }), { status: 200 }));
    const out = await disputeBooking("b 1", "damaged");
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toBe("http://api/v1/marketplace/bookings/b%201/dispute");
    expect(init?.method).toBe("POST");
    expect(JSON.parse(init?.body as string)).toEqual({ reason: "damaged" });
    expect(out.id).toBe("b1");
  });

  it("throws MarketplaceApiError carrying the status on 409", async () => {
    authFetch.mockResolvedValue(new Response(JSON.stringify({ error: { code: "CONFLICT", message: "window closed" } }), { status: 409 }));
    await expect(disputeBooking("b1", "x")).rejects.toMatchObject({ status: 409 });
  });
});

describe("bookingRefusalMessage", () => {
  const err = (status: number, message: string, code?: string) => new MarketplaceApiError(message, status, code);
  it.each([
    ["Conflict: ALREADY_DISPATCHED", "This shipment already has a driver."],
    ["Conflict: ALREADY_BOOKED", "This shipment is already booked on a truck."],
    ["Conflict: SHIPMENT_CANCELLED", "This shipment was cancelled."],
    ["Conflict: NOT_IN_DISPATCH", "This shipment isn't ready to book yet. Try again in a minute."],
  ])("409 %s", (msg, want) => expect(bookingRefusalMessage(err(409, msg, "CONFLICT"))).toBe(want));
  it("matches a code in error.code too", () =>
    expect(bookingRefusalMessage(err(409, "x", "ALREADY_BOOKED"))).toBe("This shipment is already booked on a truck."));
  it("503 -> unavailable", () =>
    expect(bookingRefusalMessage(err(503, "x"))).toBe("Booking is unavailable right now. Try again in a minute."));
  it("unknown -> null", () => expect(bookingRefusalMessage(err(409, "other"))).toBeNull());
  it("non-api error -> null", () => expect(bookingRefusalMessage(new Error("boom"))).toBeNull());
});
