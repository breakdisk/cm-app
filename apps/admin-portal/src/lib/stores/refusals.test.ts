import { describe, expect, it } from "@jest/globals";
import ar from "../../../messages/ar.json";
import en from "../../../messages/en.json";
import { REFUSAL_KEYS, memberRefusalKey, removeRefusalKey, requestErrorKey, scanRefusalKey } from "./refusals";

const lookup = (messages: unknown, path: string) =>
  path.split(".").reduce<any>((node, part) => node?.[part], (messages as any).stores);

describe("scanRefusalKey", () => {
  it("names every code the hub routes and the reservation can answer", () => {
    for (const code of [
      "parcel_assigned", "parcel_in_transit", "parcel_received", "parcel_with_rider", "parcel_delivered",
      "parcel_failed", "parcel_return_pending", "parcel_returned", "parcel_missing", "parcel_damaged",
      "not_assigned_to_rider", "client_ref_reused", "parcel_not_in_hub", "hold_parcel",
      "store_not_active", "store_at_capacity", "no_rate", "cod_not_supported", "shipment_busy",
      "shipment_not_eligible", "routed_to_carrier", "job_cancelled",
    ]) {
      expect(scanRefusalKey({ code, status: 409 }, "assign")).toBe(`refusal.${code}`);
    }
  });
  it("says an unknown code was not recorded", () => {
    expect(scanRefusalKey({ code: "something_new", status: 409 }, "assign")).toBe("refusal.unknown");
    expect(lookup(en, "refusal.unknown")).toContain("not recorded");
  });
  it("does not claim anything when no answer came", () => {
    expect(scanRefusalKey({ code: "UNKNOWN_ERROR" }, "dispatch")).toBe("refusal.noAnswer");
    expect(scanRefusalKey(new Error("boom"), "dispatch")).toBe("refusal.noAnswer");
  });
  it("tells a missing induction from a missing store parcel", () => {
    expect(scanRefusalKey({ code: "NOT_FOUND", status: 404 }, "assign")).toBe("refusal.not_found_assign");
    expect(scanRefusalKey({ code: "NOT_FOUND", status: 404 }, "return")).toBe("refusal.not_found_parcel");
  });
  it("names the skipped step when a parcel is scanned out before it was assigned", () => {
    const key = scanRefusalKey({ code: "NOT_FOUND", status: 404 }, "dispatch");
    expect(key).toBe("refusal.not_found_dispatch");
    expect(lookup(en, key)).toContain(lookup(en, "action.assign"));
    expect(lookup(ar, key)).toContain(lookup(ar, "action.assign"));
  });
  it("asks for a retry after a server failure", () => {
    expect(scanRefusalKey({ code: "DATABASE_ERROR", status: 500 }, "return")).toBe("refusal.serverError");
  });
});

describe("memberRefusalKey", () => {
  it("reads the reason carrier passes on", () => {
    expect(memberRefusalKey({ code: "CONFLICT", status: 409, message: "Conflict: other_partner: x" })).toBe("memberError.other_partner");
    expect(memberRefusalKey({ code: "CONFLICT", status: 409, message: "Conflict: driver_busy: x" })).toBe("memberError.driver_busy");
    expect(memberRefusalKey({ code: "NOT_FOUND", status: 404, message: "Not found: Driver with id 1" })).toBe("memberError.no_driver");
    expect(memberRefusalKey({ code: "NOT_FOUND", status: 404, message: "Not found: User with id 1" })).toBe("memberError.no_user");
  });
});

describe("removeRefusalKey", () => {
  it("says a busy rider still has deliveries, not that a link failed", () => {
    const busy = { code: "CONFLICT", status: 409, message: "Conflict: driver_busy: x" };
    expect(removeRefusalKey(busy)).toBe("memberError.remove_busy");
    expect(lookup(en, "memberError.remove_busy")).toContain("open deliveries");
    expect(removeRefusalKey({ code: "NOT_FOUND", status: 404 })).toBe("error.notFound");
  });
});

describe("messages", () => {
  it.each([["en", en], ["ar", ar]])("%s has a sentence for every key", (_, messages) => {
    for (const key of REFUSAL_KEYS) expect(typeof lookup(messages, key)).toBe("string");
  });
  it("has the same keys in both languages", () => {
    const keys = (node: any, prefix = ""): string[] =>
      Object.entries(node).flatMap(([k, v]) =>
        typeof v === "string" ? [prefix + k] : keys(v, `${prefix}${k}.`),
      );
    expect(keys((ar as any).stores).sort()).toEqual(keys((en as any).stores).sort());
  });
  it("falls back to the request messages for other failures", () => {
    expect(requestErrorKey({ status: 409, code: "CONFLICT" })).toBe("error.conflict");
    expect(requestErrorKey({})).toBe("error.noAnswer");
    expect(requestErrorKey({ status: 418, code: "X" })).toBe("error.unknown");
  });
});
