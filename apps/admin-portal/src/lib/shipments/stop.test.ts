import { describe, expect, it } from "@jest/globals";
import ar from "../../../messages/ar.json";
import en from "../../../messages/en.json";
import {
  STOP_REASONS, STOP_REFUSAL_KEYS, canStop, stopInputProblem, stopRefusalKey,
} from "./stop";

const can = (...perms: string[]) => (p: string) => perms.includes(p);
const lookup = (messages: unknown, path: string) =>
  path.split(".").reduce<any>((node, part) => node?.[part], (messages as any).shipments?.stop);

describe("canStop", () => {
  const staff = can("dispatch:reroute");

  it("offers the stop only once a parcel has reached the network", () => {
    for (const status of ["at_hub", "in_transit", "out_for_delivery", "delivery_attempted", "piece_exception", "customs_hold"]) {
      expect(canStop({ status, service_type: "standard" }, staff)).toBe(true);
    }
    for (const status of ["pending", "confirmed", "pickup_assigned", "picked_up", "delivered", "cancelled", "returned", "failed"]) {
      expect(canStop({ status, service_type: "standard" }, staff)).toBe(false);
    }
  });
  it("needs dispatch:reroute", () => {
    expect(canStop({ status: "at_hub", service_type: "standard" }, can("shipments:update", "shipments:cancel"))).toBe(false);
  });
  it("leaves whole-home moves alone", () => {
    expect(canStop({ status: "at_hub", service_type: "home_move" }, staff)).toBe(false);
  });
});

describe("stopInputProblem", () => {
  it("requires a reason", () => {
    expect(stopInputProblem("", "a note")).toBe("reason");
  });
  it("requires a note only for other", () => {
    expect(stopInputProblem("other", "   ")).toBe("note");
    expect(stopInputProblem("other", "box torn")).toBeNull();
    expect(stopInputProblem("damaged", "")).toBeNull();
  });
  it("limits the note to 500 characters", () => {
    expect(stopInputProblem("damaged", "a".repeat(500))).toBeNull();
    expect(stopInputProblem("damaged", "a".repeat(501))).toBe("long");
  });
});

describe("stopRefusalKey", () => {
  it("names every refusal", () => {
    for (const code of [
      "not_at_hub", "with_driver", "with_rider", "with_carrier",
      "already_returning", "not_eligible", "shipment_finished",
    ]) {
      expect(stopRefusalKey({ code, status: 409 })).toBe(`refusal.${code}`);
    }
    expect(stopRefusalKey({ code: "FORBIDDEN", status: 403 })).toBe("refusal.forbidden");
    expect(stopRefusalKey({ code: "NOT_FOUND", status: 404 })).toBe("refusal.not_found");
    expect(stopRefusalKey({ code: "not_found", status: 404 })).toBe("refusal.not_found");
  });
  it("says the stop is not confirmed when nothing usable came back", () => {
    expect(stopRefusalKey({ code: "UNKNOWN_ERROR" })).toBe("refusal.unconfirmed");
    expect(stopRefusalKey({ code: "SERVICE_UNAVAILABLE", status: 503 })).toBe("refusal.unconfirmed");
    expect(stopRefusalKey({ code: "DATABASE_ERROR", status: 500 })).toBe("refusal.unconfirmed");
  });
  it("does not guess at an unknown code", () => {
    expect(stopRefusalKey({ code: "something_new", status: 409 })).toBe("refusal.unknown");
  });
});

describe("messages", () => {
  it.each([["en", en], ["ar", ar]])("%s has every sentence", (_, messages) => {
    const keys = [
      ...STOP_REFUSAL_KEYS,
      ...STOP_REASONS.map((r) => `reasons.${r}`),
      "done.hub", "done.store",
    ];
    for (const key of keys) expect(typeof lookup(messages, key)).toBe("string");
  });
  it("words success by who holds the parcel", () => {
    expect(lookup(en, "done.hub")).toBe("Stopped. The parcel is at the hub, ready to return to the sender.");
    expect(lookup(en, "done.store")).toBe("Stopped. The MicroHub must send it back; scan it in at the hub when it arrives.");
  });
});
