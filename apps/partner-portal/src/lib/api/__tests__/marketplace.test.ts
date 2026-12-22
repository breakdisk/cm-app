import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";

type Api = typeof import("../marketplace");

const authFetch = jest.fn<(url: string, init?: RequestInit) => Promise<Response>>();
let acceptBooking: Api["acceptBooking"];
let changeBookingDriver: Api["changeBookingDriver"];
let deliverBooking: Api["deliverBooking"];
let fetchCarrierDrivers: Api["fetchCarrierDrivers"];
let describeDispatchError: Api["describeDispatchError"];
let canChangeDriver: Api["canChangeDriver"];

// doMock + a late import: the import must see the mock, and a hoisted jest.mock
// is not applied under next/jest's SWC transform with @jest/globals.
beforeAll(async () => {
  jest.doMock("@/lib/auth/auth-fetch", () => ({
    authFetch: (url: string, init?: RequestInit) => authFetch(url, init),
  }));
  ({ acceptBooking, changeBookingDriver, deliverBooking, fetchCarrierDrivers, describeDispatchError, canChangeDriver } =
    await import("../marketplace"));
});

function ok(body: unknown): Response {
  return new Response(JSON.stringify(body), { status: 200 });
}

beforeEach(() => authFetch.mockReset());

describe("marketplace api", () => {
  it("acceptBooking posts the chosen driver id", async () => {
    authFetch.mockResolvedValue(ok({ id: "b1", dispatch_pending: false }));
    await acceptBooking("b1", "d-9");
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toMatch(/\/v1\/marketplace\/bookings\/b1\/accept$/);
    expect(init?.method).toBe("POST");
    expect(JSON.parse(String(init?.body))).toEqual({ driver_id: "d-9" });
  });

  it("acceptBooking posts a null driver for an outside driver", async () => {
    authFetch.mockResolvedValue(ok({ id: "b1" }));
    await acceptBooking("b1", null);
    expect(JSON.parse(String(authFetch.mock.calls[0][1]?.body))).toEqual({ driver_id: null });
  });

  it("changeBookingDriver posts to /driver", async () => {
    authFetch.mockResolvedValue(ok({ id: "b1" }));
    await changeBookingDriver("b1", "d-2");
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toMatch(/\/bookings\/b1\/driver$/);
    expect(JSON.parse(String(init?.body))).toEqual({ driver_id: "d-2" });
  });

  it("deliverBooking posts to /deliver with a JSON body", async () => {
    authFetch.mockImplementation(async () => ok({ id: "b1" }));
    await deliverBooking("b1", { received_by: "Ana" });
    const [url, init] = authFetch.mock.calls[0];
    expect(url).toMatch(/\/bookings\/b1\/deliver$/);
    expect(JSON.parse(String(init?.body))).toEqual({ received_by: "Ana" });
    await deliverBooking("b1", {});
    expect(JSON.parse(String(authFetch.mock.calls[1][1]?.body))).toEqual({});
  });

  it("maps a driver refusal to plain English", async () => {
    authFetch.mockResolvedValue(
      new Response(JSON.stringify({ error: { code: "UNPROCESSABLE", message: "DRIVER_NOT_COMPLIANT: x" } }), { status: 422 }),
    );
    await expect(acceptBooking("b1", "d")).rejects.toThrow(/not compliant yet/);
  });

  it("maps 503 to the unavailable message", async () => {
    authFetch.mockResolvedValue(new Response("{}", { status: 503 }));
    await expect(acceptBooking("b1", "d")).rejects.toThrow(/Dispatch is unavailable right now/);
  });

  it("describeDispatchError knows codes and falls back", () => {
    expect(describeDispatchError("DRIVER_BUSY")).toMatch(/busy/i);
    expect(describeDispatchError("WEIRD")).toBe("WEIRD");
  });

  it("fetchCarrierDrivers keeps active drivers only", async () => {
    authFetch.mockResolvedValue(ok({ data: [
      { id: "1", first_name: "A", last_name: "B", is_active: true },
      { id: "2", first_name: "C", last_name: "D", is_active: false },
    ] }));
    const ds = await fetchCarrierDrivers();
    expect(ds.map((d) => d.id)).toEqual(["1"]);
    expect(ds[0].name).toBe("A B");
  });

  it("canChangeDriver only for a stored refusal on an undispatched accepted booking", () => {
    const base = { status: "accepted" as const, driver_id: "d", dispatched_at: null, dispatch_error: null as string | null };
    expect(canChangeDriver(base)).toBe(false);
    expect(canChangeDriver({ ...base, dispatch_error: "DISPATCH_UNAVAILABLE" })).toBe(false);
    expect(canChangeDriver({ ...base, dispatch_error: "DRIVER_BUSY" })).toBe(true);
    expect(canChangeDriver({ ...base, dispatch_error: "DRIVER_BUSY", driver_id: null })).toBe(false);
    expect(canChangeDriver({ ...base, dispatch_error: "DRIVER_BUSY", dispatched_at: "x" })).toBe(false);
    expect(canChangeDriver({ ...base, dispatch_error: "DRIVER_BUSY", status: "in_transit" })).toBe(false);
  });
});
