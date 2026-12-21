import { describe, it, expect, beforeEach } from "@jest/globals";

// Global `jest` (not imported) so next/jest hoists the mock above the module import.
declare const jest: typeof import("@jest/globals")["jest"];
const mockAuthFetch = jest.fn<(url: string, init?: RequestInit) => Promise<Response>>();
jest.mock("@/lib/auth/auth-fetch", () => ({ authFetch: (...a: [string, RequestInit?]) => mockAuthFetch(...a) }));
const authFetch = mockAuthFetch;

import { resolveBookingDispute, DisputeResolveError } from "./marketplace";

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
