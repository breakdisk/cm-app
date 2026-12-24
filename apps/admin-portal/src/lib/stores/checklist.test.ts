import { describe, expect, it } from "@jest/globals";
import { activationBlockers, allowedStatuses } from "./checklist";

const store = { status: "applied" as const, rate: null };
const rate = { id: "r1" };
const manager = { user_id: "u1", role: "store_manager" as const };

describe("activationBlockers", () => {
  it("lists exactly what the server would refuse for", () => {
    expect(activationBlockers(store, [])).toEqual(["rate", "manager"]);
    expect(activationBlockers({ ...store, rate }, [])).toEqual(["manager"]);
    expect(activationBlockers({ status: "applied" }, [manager])).toEqual(["rate"]);
    expect(activationBlockers({ ...store, rate }, [manager])).toEqual([]);
  });
  it("does not count a clerk as a manager", () => {
    expect(activationBlockers({ ...store, rate }, [{ user_id: "u1", role: "store_clerk" }])).toEqual(["manager"]);
  });
  it("needs a manager whose account is still a manager, when accounts are known", () => {
    const users = [{ id: "u1", is_active: false, roles: ["store_manager"] }];
    expect(activationBlockers({ ...store, rate }, [manager], users)).toEqual(["managerInactive"]);
    expect(activationBlockers({ ...store, rate }, [manager], [{ id: "u1", is_active: true, roles: [] }])).toEqual(["managerInactive"]);
    expect(activationBlockers({ ...store, rate }, [manager], [{ id: "u1", is_active: true, roles: ["store_manager"] }])).toEqual([]);
  });
  it("is final for an offboarded store", () => {
    expect(activationBlockers({ status: "offboarded", rate }, [manager])).toEqual(["offboarded"]);
  });
});

describe("allowedStatuses", () => {
  it("follows the server's transitions", () => {
    expect(allowedStatuses("applied")).toEqual(["active", "offboarded"]);
    expect(allowedStatuses("active")).toEqual(["paused", "suspended", "offboarded"]);
    expect(allowedStatuses("paused")).toEqual(["active", "suspended", "offboarded"]);
    expect(allowedStatuses("suspended")).toEqual(["active", "offboarded"]);
    expect(allowedStatuses("offboarded")).toEqual([]);
  });
});
