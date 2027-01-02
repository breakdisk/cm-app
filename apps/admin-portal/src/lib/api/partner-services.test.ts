import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";
import type { ServiceDocument, ServiceView } from "./partner-services";

const client = { get: jest.fn<(...a: unknown[]) => Promise<unknown>>(), post: jest.fn<(...a: unknown[]) => Promise<unknown>>() };
let api: typeof import("./partner-services");

beforeAll(async () => {
  jest.doMock("./client", () => ({ createApiClient: () => client }));
  api = await import("./partner-services");
});

const NOW = new Date("2027-01-02T10:00:00Z");

const doc = (state: ServiceDocument["state"], over: Partial<ServiceDocument> = {}): ServiceDocument => ({
  country: "PH", code: `C_${state}`, name: state, needs_end_date: true, state,
  document_id: "d1", expiry_date: "2027-12-31", rejection_reason: null, ...over,
});

const view = (over: Partial<ServiceView> = {}): ServiceView => ({
  service: "pickup", can_apply: true, state: "waiting", paused: false,
  details: { country: "PH", cities: ["Cebu"], modes: [], routes: "" }, pending_details: null,
  valid_until: null, carried_over: false, reason: null, version: 2, closed_because: "not_approved",
  documents: [doc("approved")], ...over,
});

beforeEach(() => {
  client.get.mockReset();
  client.post.mockReset();
});

describe("approving", () => {
  it("enables Approve only when every document is approved", () => {
    expect(api.canApprove(view(), NOW)).toBe(true);
    for (const state of ["missing", "waiting", "rejected", "expired", "unknown"] as const) {
      expect(api.canApprove(view({ documents: [doc("approved"), doc(state)] }), NOW)).toBe(false);
    }
    expect(api.canApprove(view({ documents: [] }), NOW)).toBe(false);
  });

  it("refuses an approved document without the end date it needs, or past it", () => {
    const noDate = view({ documents: [doc("approved", { expiry_date: null })] });
    expect(api.blockers(noDate, NOW).map((b) => b.why)).toEqual(["no_end_date"]);
    expect(api.canApprove(view({ documents: [doc("approved", { expiry_date: "2027-01-01" })] }), NOW)).toBe(false);
    expect(api.canApprove(view({ documents: [doc("approved", { needs_end_date: false, expiry_date: null })] }), NOW)).toBe(true);
  });

  it("looks only at the country in the details, the change first", () => {
    const documents = [doc("approved"), doc("missing", { country: "UAE" })];
    expect(api.canApprove(view({ documents }), NOW)).toBe(true);
    const moved = view({ state: "open", documents, pending_details: { country: "UAE", cities: ["Dubai"], modes: [], routes: "" } });
    expect(api.canApprove(moved, NOW)).toBe(false);
  });

  it("reopens a carried over service without documents, and no other", () => {
    expect(api.canApprove(view({ state: "stopped", carried_over: true, documents: [doc("missing")] }), NOW)).toBe(true);
    expect(api.canApprove(view({ state: "stopped", documents: [doc("missing")] }), NOW)).toBe(false);
  });

  it("offers the decisions that fit the state", () => {
    expect(api.decisions(view())).toEqual(["approve", "sendBack"]);
    expect(api.decisions(view({ state: "open" }))).toEqual(["stop"]);
    expect(api.decisions(view({ state: "paused", pending_details: view().details }))).toEqual(["approve", "sendBack", "stop"]);
    expect(api.decisions(view({ state: "stopped" }))).toEqual(["approve"]);
    for (const state of ["draft", "sent_back", "not_offered"] as const) expect(api.decisions(view({ state }))).toEqual([]);
  });

  it("warns, but does not stop, when Pickup or Last mile has no active driver", () => {
    expect(api.driverWarning("pickup", 0)).toBe(true);
    expect(api.driverWarning("last_mile", 0)).toBe(true);
    expect(api.driverWarning("freight", 0)).toBe(false);
    expect(api.driverWarning("pickup", 2)).toBe(false);
    expect(api.driverWarning("pickup", null)).toBe(false);
    expect(api.canApprove(view(), NOW)).toBe(true);
  });

  it("counts only this partner's active drivers", async () => {
    client.get.mockResolvedValue({ data: { data: [
      { carrier_id: "c1", is_active: true }, { carrier_id: "c1", is_active: false }, { carrier_id: "c2", is_active: true },
    ] } });
    await expect(api.partnerServicesApi.activeDrivers("c1")).resolves.toBe(1);
  });
});

describe("a reason", () => {
  it("needs a reason to send back or stop", () => {
    expect(api.reasonProblem("sendBack", "   ")).toBe("required");
    expect(api.reasonProblem("stop", "")).toBe("required");
    expect(api.reasonProblem("rejectDocument", "")).toBe("required");
    expect(api.reasonProblem("approve", "")).toBeNull();
    expect(api.reasonProblem("stop", "x".repeat(501))).toBe("too_long");
    expect(api.reasonProblem("stop", "No insurance")).toBeNull();
  });

  it("is sent with the version that was looked at", async () => {
    client.post.mockResolvedValue({ data: view() });
    await api.partnerServicesApi.decide("c1", "pickup", "sendBack", 2, " Wrong name ");
    expect(client.post).toHaveBeenCalledWith("/v1/carriers/c1/services/pickup/send-back", { version: 2, reason: "Wrong name" });
    await api.partnerServicesApi.decide("c1", "pickup", "approve", 3, "");
    expect(client.post).toHaveBeenCalledWith("/v1/carriers/c1/services/pickup/approve", { version: 3 });
  });
});

describe("what went wrong", () => {
  it("repeats the server's words only for a 409 or 422, without the prefix", () => {
    expect(api.problemFrom({ status: 409, message: "Conflict: Changed." })).toEqual({ kind: "changed", detail: "Changed." });
    expect(api.problemFrom({ status: 422, message: "Business rule violation: No." })).toEqual({ kind: "failed", detail: "No." });
    expect(api.problemFrom({ status: 500, message: "boom" })).toEqual({ kind: "failed", detail: "" });
    expect(api.problemFrom(new Error("HTTP 409"))).toEqual({ kind: "failed", detail: "" });
  });
});

describe("the end date", () => {
  it("warns from 30 days before the end date", () => {
    const today = new Date(2027, 0, 2);
    expect(api.endsSoon("2027-02-01", today)).toBe(true);
    expect(api.endsSoon("2027-02-02", today)).toBe(false);
    expect(api.endsSoon("2027-01-01", today)).toBe(false);
    expect(api.endsSoon(null, today)).toBe(false);
  });
});

describe("open work", () => {
  it("shows the open work before Stop can be confirmed", async () => {
    client.get.mockImplementation(async (url) =>
      url === "/v1/box-orders"
        ? { data: { data: [{ id: "b1", customer_name: "Sample Customer", boxes: [{}, {}] }], total: 140 } }
        : { data: { data: { parcels: 3, truck_bookings: [], truck_bookings_total: 0 } } });
    const work = await api.partnerServicesApi.openWork("c1");
    expect(work.carrier).toEqual({ parcels: 3, truck_bookings: [], truck_bookings_total: 0 });
    expect(work.boxes?.total).toBe(140);
    expect(client.get).toHaveBeenCalledWith("/v1/box-orders", { params: { carrier_id: "c1", state: "with_customer", limit: 100, offset: 0 } });
  });

  it("keeps the part that loaded", async () => {
    client.get.mockImplementation(async (url) => {
      if (url === "/v1/box-orders") throw { status: 500 };
      return { data: { data: { parcels: 0, truck_bookings: [], truck_bookings_total: 0 } } };
    });
    const work = await api.partnerServicesApi.openWork("c1");
    expect(work.carrier).not.toBeNull();
    expect(work.boxes).toBeNull();
  });
});

describe("box orders that still wait for their packing", () => {
  const answer = (failing?: string) =>
    client.get.mockImplementation(async (url, options) => {
      if (url !== "/v1/box-orders") return { data: { data: { parcels: 0, truck_bookings: [], truck_bookings_total: 0 } } };
      const { state } = (options as { params: { state: string } }).params;
      if (state === failing) throw { status: 500 };
      return { data: { data: [], total: state === "packing_ordered" ? 4 : state === "packing_failed" ? 2 : 0 } };
    });

  it("counts the packing on its way and the packing that failed", async () => {
    answer();
    const work = await api.partnerServicesApi.openWork("c1");
    expect(work.packing).toBe(4);
    expect(work.packingFailed).toBe(2);
    expect(client.get).toHaveBeenCalledWith("/v1/box-orders", { params: { carrier_id: "c1", state: "packing_ordered", limit: 1, offset: 0 } });
  });

  it("does not read a failed request as none", async () => {
    answer("packing_ordered");
    const work = await api.partnerServicesApi.openWork("c1");
    expect(work.packing).toBeNull();
    expect(work.packingFailed).toBe(2);
  });
});

describe("a last day that has passed", () => {
  it("is before today, not today itself", () => {
    const today = new Date(2027, 0, 2);
    expect(api.hasEnded("2027-01-01", today)).toBe(true);
    expect(api.hasEnded("2027-01-02", today)).toBe(false);
  });
});
