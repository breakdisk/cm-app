import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";
import {
  beingChecked, canSend, endsSoon, fileProblem, groups, isOpenRoute, perform, withService,
  type Details, type ServiceDocument, type ServiceName, type ServiceView,
} from "@/lib/api/partner-services";

const put = jest.fn<(...args: unknown[]) => Promise<{ data: unknown }>>();
const post = jest.fn<(...args: unknown[]) => Promise<{ data: unknown }>>();
let partnerServicesApi: typeof import("../partner-services")["partnerServicesApi"];

beforeAll(async () => {
  jest.resetModules();
  jest.doMock("../client", () => ({ createApiClient: () => ({ put, post }) }));
  ({ partnerServicesApi } = await import("../partner-services"));
});

const doc = (code: string, state: ServiceDocument["state"], country: "UAE" | "PH" = "PH"): ServiceDocument => ({
  country, code, name: code, needs_end_date: true, state,
  document_id: null, expiry_date: null, rejection_reason: null,
});

const view = (service: ServiceName, documents: ServiceDocument[] = []): ServiceView => ({
  service, can_apply: true, state: "not_offered", paused: false,
  details: { country: null, cities: [], modes: [], routes: "" }, pending_details: null,
  valid_until: null, carried_over: false, reason: null, version: 0, closed_because: "not_offered", documents,
});

const details = (over: Partial<Details> = {}): Details => ({
  country: "PH", cities: ["Cebu"], modes: ["road"], routes: "Cebu to Bohol", ...over,
});

beforeEach(() => { put.mockReset(); post.mockReset(); });

describe("groups", () => {
  it("puts Balikbayan Box under sell and the rest under do", () => {
    const all = (["balikbayan_box", "pickup", "last_mile", "hub"] as const).map((s) => view(s));
    const { sell, do: work } = groups(all);
    expect(sell.map((s) => s.service)).toEqual(["balikbayan_box"]);
    expect(work.map((s) => s.service)).toEqual(["pickup", "last_mile", "hub"]);
  });
});

describe("canSend", () => {
  const pickup = view("pickup", [
    doc("PH_A", "approved"), doc("PH_B", "waiting"), doc("UAE_A", "missing", "UAE"),
  ]);

  it("passes when every document of the chosen country was received", () => {
    expect(canSend(pickup, details())).toBeNull();
  });

  it("names what is missing, in order", () => {
    expect(canSend(pickup, details({ country: null }))).toBe("country");
    expect(canSend(pickup, details({ cities: [] }))).toBe("cities");
    expect(canSend(pickup, details({ country: "UAE" }))).toBe("document:UAE_A");
    expect(canSend(view("freight"), details({ modes: [] }))).toBe("freight");
    expect(canSend(view("freight"), details({ routes: "  " }))).toBe("freight");
    expect(canSend(view("pickup", [doc("PH_A", "rejected")]), details())).toBe("document:PH_A");
    expect(canSend(view("pickup", [doc("PH_A", "expired")]), details())).toBe("document:PH_A");
  });

  it("never allows sending while a document is unknown", () => {
    expect(canSend(view("pickup", [doc("PH_A", "unknown")]), details())).toBe("documents_unknown");
    expect(canSend(view("pickup", [doc("PH_A", "approved"), doc("UAE_A", "unknown", "UAE")]), details())).toBeNull();
  });
});

describe("the limits on cities", () => {
  const many = (n: number) => Array.from({ length: n }, (_, i) => `City ${i}`);
  it("allows 50 names of 80 characters, and no more", () => {
    const pickup = view("pickup");
    expect(canSend(pickup, details({ cities: many(50) }))).toBeNull();
    expect(canSend(pickup, details({ cities: many(51) }))).toBe("cities_too_many");
    expect(canSend(pickup, details({ cities: ["x".repeat(80)] }))).toBeNull();
    expect(canSend(pickup, details({ cities: ["x".repeat(81)] }))).toBe("city_too_long");
  });
});

describe("beingChecked", () => {
  const ends = (code: string, state: ServiceDocument["state"], expiry: string | null) => ({ ...doc(code, state), expiry_date: expiry });
  const pickup = (documents: ServiceDocument[]): ServiceView => ({
    ...view("pickup", documents), state: "open", valid_until: "2027-01-20", details: details(),
  });

  it("is true once the ending document was replaced and the new one waits", () => {
    expect(beingChecked(pickup([ends("PH_A", "approved", null), ends("PH_B", "waiting", "2028-01-01")]))).toBe(true);
  });

  it("is false while the ending document stands, or one is still needed", () => {
    expect(beingChecked(pickup([ends("PH_A", "waiting", "2028-01-01"), ends("PH_B", "approved", "2027-01-20")]))).toBe(false);
    expect(beingChecked(pickup([ends("PH_A", "waiting", "2028-01-01"), ends("PH_B", "expired", "2027-01-01")]))).toBe(false);
    expect(beingChecked(pickup([ends("PH_A", "approved", "2027-01-20")]))).toBe(false);
  });
});

describe("withService", () => {
  it("puts the server's view in place of the old one", () => {
    const list = { partner_active: true, enforced: false, documents_available: true, services: [view("pickup"), view("freight")] };
    const next = withService(list, { ...view("pickup"), version: 4, state: "waiting" });
    expect(next.services.map((s) => [s.service, s.version])).toEqual([["pickup", 4], ["freight", 0]]);
  });
});

describe("the gate", () => {
  it("lets a partner waiting for activation open /services", () => {
    expect(isOpenRoute("/services", "pending_verification")).toBe(true);
    expect(isOpenRoute("/settings", "pending_verification")).toBe(true);
    expect(isOpenRoute("/rates", "pending_verification")).toBe(false);
    expect(isOpenRoute("/services", "suspended")).toBe(false);
    expect(isOpenRoute("/settings", "suspended")).toBe(true);
    expect(isOpenRoute("/rates", "active")).toBe(true);
  });
});

describe("endsSoon", () => {
  const today = new Date(2027, 0, 2);
  it("warns from 30 days before the end date, not earlier", () => {
    expect(endsSoon("2027-02-01", today)).toBe(true);
    expect(endsSoon("2027-02-02", today)).toBe(false);
    expect(endsSoon("2027-01-02", today)).toBe(true);
    expect(endsSoon("2027-01-01", today)).toBe(false);
    expect(endsSoon(null, today)).toBe(false);
  });
});

describe("fileProblem", () => {
  it("refuses what the server refuses", () => {
    expect(fileProblem({ size: 100, type: "application/pdf" })).toBeNull();
    expect(fileProblem({ size: 0, type: "application/pdf" })).toBe("empty");
    expect(fileProblem({ size: 10 * 1024 * 1024 + 1, type: "image/png" })).toBe("too_large");
    expect(fileProblem({ size: 100, type: "image/gif" })).toBe("type");
  });
});

describe("perform", () => {
  const reload = jest.fn(async () => {});
  beforeEach(() => reload.mockClear());

  it("reloads and says so when the version is old", async () => {
    const problem = await perform(() => Promise.reject({ status: 409, message: "Conflict: changed" }), reload);
    expect(problem).toEqual({ kind: "changed" });
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("keeps the server's words for a refusal only, without its prefix", async () => {
    const said = (status: number | undefined, message: string) =>
      perform(() => Promise.reject({ status, message }), reload);
    expect(await said(422, "Business rule violation: Add at least one city.")).toEqual({ kind: "failed", detail: "Add at least one city." });
    expect(await said(422, "Validation failed: Add at most 50 cities.")).toEqual({ kind: "failed", detail: "Add at most 50 cities." });
    for (const [status, message] of [[500, "Internal error"], [503, "Service unavailable: x"], [undefined, "Network Error"], [undefined, "timeout of 120000ms exceeded"]] as const) {
      expect(await said(status, message)).toEqual({ kind: "failed", detail: "" });
    }
    expect(reload).not.toHaveBeenCalled();
  });

  it("reloads after success", async () => {
    expect(await perform(async () => {}, reload)).toBeNull();
    expect(reload).toHaveBeenCalledTimes(1);
  });

  it("still counts a change as made when the reload fails", async () => {
    expect(await perform(async () => {}, () => Promise.reject(new Error("offline")))).toBeNull();
  });
});

describe("partnerServicesApi", () => {
  it("sends the version that was loaded", async () => {
    put.mockResolvedValue({ data: { version: 4 } });
    post.mockResolvedValue({ data: {} });
    await expect(partnerServicesApi.save("c1", "pickup", { version: 3, details: details(), submit: true }))
      .resolves.toEqual({ version: 4 });
    await partnerServicesApi.pause("c1", "pickup", 4);
    await partnerServicesApi.resume("c1", "pickup", 5);
    expect(put).toHaveBeenCalledWith("/v1/carriers/c1/services/pickup", { version: 3, details: details(), submit: true });
    expect(post).toHaveBeenNthCalledWith(1, "/v1/carriers/c1/services/pickup/pause", { version: 4 });
    expect(post).toHaveBeenNthCalledWith(2, "/v1/carriers/c1/services/pickup/resume", { version: 5 });
  });

  it("uploads the file as base64 with its end date", async () => {
    post.mockResolvedValue({ data: {} });
    const g = globalThis as { FileReader?: unknown };
    g.FileReader = class {
      result = "data:application/pdf;base64,QUJD";
      onload: () => void = () => {};
      readAsDataURL() { this.onload(); }
    };
    await partnerServicesApi.upload({
      code: "PH_A", number: " 12 ", expiry: "2027-05-01", file: { type: "application/pdf" } as File,
    });
    delete g.FileReader;
    expect(post).toHaveBeenCalledWith(
      "/api/v1/compliance/partner/documents/upload",
      { document_type_code: "PH_A", document_number: "12", file_base64: "QUJD", content_type: "application/pdf", expiry_date: "2027-05-01" },
      { timeout: 120_000 },
    );
  });
});
