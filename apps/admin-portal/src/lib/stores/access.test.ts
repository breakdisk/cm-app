import { describe, expect, it } from "@jest/globals";
import { STORES_PERMISSION, filterNav, storeAccess } from "./access";

const can = (...perms: string[]) => (p: string) => perms.includes(p);

describe("storeAccess", () => {
  it("opens only what the permissions allow", () => {
    const hub = storeAccess(can("shipments:read", "shipments:update"));
    expect(hub).toMatchObject({ manageStores: false, hubParcels: true, settlements: false });
    const finance = storeAccess(can("payments:read", "payments:reconcile"));
    expect(finance).toMatchObject({ manageStores: false, hubParcels: false, settlements: true });
    expect(storeAccess(can("payments:read")).settlements).toBe(false);
  });
  it("shows the hub-drop fee only with payments:admin, as its endpoint asks", () => {
    expect(storeAccess(can("carriers:manage", "payments:reconcile")).hubDropFee).toBe(false);
    expect(storeAccess(can("payments:admin")).hubDropFee).toBe(true);
  });
  it("needs both permissions to invite a rider", () => {
    expect(storeAccess(can("users:invite")).inviteRider).toBe(false);
    expect(storeAccess(can("users:invite", "drivers:create")).inviteRider).toBe(true);
  });
});

describe("filterNav", () => {
  const items = [{ href: "/stores", requiredPermission: STORES_PERMISSION }, { href: "/marketplace" }];
  it("shows Stores only with carriers:manage", () => {
    expect(filterNav(items, can("carriers:read")).map((i) => i.href)).toEqual(["/marketplace"]);
    expect(filterNav(items, can("carriers:manage")).map((i) => i.href)).toEqual(["/stores", "/marketplace"]);
  });
});
