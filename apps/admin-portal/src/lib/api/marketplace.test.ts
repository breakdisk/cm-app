import { describe, it, expect, beforeEach } from "@jest/globals";

// Global `jest` (not imported) so next/jest hoists the mock above the module import.
declare const jest: typeof import("@jest/globals")["jest"];
const mockAuthFetch = jest.fn<(url: string, init?: RequestInit) => Promise<Response>>();
jest.mock("@/lib/auth/auth-fetch", () => ({ authFetch: (...a: [string, RequestInit?]) => mockAuthFetch(...a) }));
const authFetch = mockAuthFetch;

import { resolveBookingDispute, releaseBookingHold, canReleaseHold, DisputeResolveError, DriverActiveError, type MarketplaceBooking } from "./marketplace";

function json(status: number, body: unknown): Response {
  return { ok: status >= 200 && status < 300, status, json: async () => body } as Response;
}

describe("resolveBookingDispute", () => {
  beforeEach(() => authFetch.mockReset());

  it("POSTs exactly { outcome, resolution_notes } to the booking's resolve-dispute route", async () => {
    authFetch.mockResolvedValue(json(200, { booking: { id: "b1", status: "delivered" } }));
    await resolveBookingDispute("b1", "delivered", "  Proof shows delivery  ");
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toMatch(/\/v1\/marketplace\/bookings\/b1\/resolve-dispute$/);
    expect(init?.method).toBe("POST");
    expect(JSON.parse(init?.body as string)).toEqual({
      outcome: "delivered",
      resolution_notes: "Proof shows delivery",
    });
  });

  it("unwraps the { booking } envelope the carrier service returns", async () => {
    authFetch.mockResolvedValue(json(200, { booking: { id: "b1", status: "cancelled" } }));
    const b = await resolveBookingDispute("b1", "cancelled", "x");
    expect(b.id).toBe("b1");
    expect(b.status).toBe("cancelled");
  });

  it("maps 409 to the already-resolved message and keeps the status", async () => {
    authFetch.mockResolvedValue(json(409, { error: { code: "CONFLICT", message: "nope" } }));
    const err = await resolveBookingDispute("b1", "delivered", "x").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(DisputeResolveError);
    expect((err as DisputeResolveError).status).toBe(409);
    expect((err as Error).message).toBe("This dispute was already resolved or changed. Refreshing.");
  });

  it("maps 403 to the permission message", async () => {
    authFetch.mockResolvedValue(json(403, {}));
    const err = await resolveBookingDispute("b1", "delivered", "x").catch((e: unknown) => e);
    expect((err as Error).message).toBe("You need carrier-management permission to resolve disputes.");
  });

  it("surfaces the server message for other failures", async () => {
    authFetch.mockResolvedValue(json(422, { error: { code: "VALIDATION", message: "notes too long" } }));
    const err = await resolveBookingDispute("b1", "delivered", "x").catch((e: unknown) => e);
    expect((err as Error).message).toBe("notes too long");
  });
});

describe("releaseBookingHold", () => {
  beforeEach(() => authFetch.mockReset());

  it("POSTs to the booking's release-hold route and unwraps { booking }", async () => {
    authFetch.mockResolvedValue(json(200, { booking: { id: "b 1", hold_released_at: "2026-12-21T00:00:00Z" } }));
    const b = await releaseBookingHold("b 1");
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toMatch(/\/v1\/marketplace\/bookings\/b%201\/release-hold$/);
    expect(init?.method).toBe("POST");
    expect(b.id).toBe("b 1");
  });

  it("maps 409 to an already-released message", async () => {
    authFetch.mockResolvedValue(json(409, { error: { code: "CONFLICT", message: "nope" } }));
    const err = await releaseBookingHold("b1").catch((e: unknown) => e);
    expect((err as DisputeResolveError).status).toBe(409);
    expect((err as Error).message).toBe("This shipment was already released or the booking changed. Refreshing.");
  });

  it("explains a DRIVER_ACTIVE refusal instead of saying it was already released", async () => {
    authFetch.mockResolvedValue(json(409, { error: { code: "CONFLICT", message: "Conflict: DRIVER_ACTIVE" } }));
    const err = await releaseBookingHold("b1").catch((e: unknown) => e);
    expect(err).toBeInstanceOf(DriverActiveError);
    expect((err as DisputeResolveError).status).toBe(409);
    expect((err as Error).message).toBe(
      "The driver still has this job open. Ask them to drop it, or use Cancel Active Tasks for that driver in the Dispatch console, wait two minutes, then release again.",
    );
  });

  it("maps 403 and surfaces other server messages", async () => {
    authFetch.mockResolvedValue(json(403, {}));
    expect(((await releaseBookingHold("b1").catch((e: unknown) => e)) as Error).message)
      .toBe("You need carrier-management permission to release a shipment.");
    authFetch.mockResolvedValue(json(503, { error: { message: "dispatch is unavailable; try again shortly" } }));
    expect(((await releaseBookingHold("b1").catch((e: unknown) => e)) as Error).message)
      .toBe("dispatch is unavailable; try again shortly");
  });
});

describe("canReleaseHold", () => {
  const held = {
    status: "cancelled", dispute_outcome: "cancelled",
    hold_placed_at: "2026-12-21T00:00:00Z", hold_released_at: null,
  } as MarketplaceBooking;

  it("is true only for a dispute-cancelled booking still held", () => {
    expect(canReleaseHold(held)).toBe(true);
    expect(canReleaseHold({ ...held, status: "disputed" })).toBe(false);
    expect(canReleaseHold({ ...held, dispute_outcome: null })).toBe(false);
    expect(canReleaseHold({ ...held, hold_placed_at: null })).toBe(false);
    expect(canReleaseHold({ ...held, hold_released_at: "2026-12-22T00:00:00Z" })).toBe(false);
  });
});
