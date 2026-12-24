import { describe, expect, it } from "@jest/globals";
import { isStoreSession, permissionsFromToken, redirectFor, storeSections } from "./session";

const jwt = (claims: object) => `h.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.s`;

const MANAGER = ["totes:read", "totes:receive", "store_riders:manage", "store_batches:assign", "store_ledger:read"];
const CLERK = ["totes:read", "totes:receive", "totes:release"];
const PARTNER = ["carriers:read", "carriers:manage-own", "shipments:read"];

describe("permissionsFromToken", () => {
  it("reads the permissions claim", () => {
    expect(permissionsFromToken(jwt({ permissions: CLERK }))).toEqual(CLERK);
  });

  it("gives nothing for a token it cannot read", () => {
    for (const t of [undefined, "", "abc", "a.%%%.c", jwt({}), jwt({ permissions: "x" })]) {
      expect(permissionsFromToken(t)).toEqual([]);
    }
  });
});

describe("isStoreSession", () => {
  it("is true for store roles only", () => {
    expect(isStoreSession(MANAGER)).toBe(true);
    expect(isStoreSession(CLERK)).toBe(true);
    for (const p of [PARTNER, [], ["*"], ["totes:read", "carriers:read"]]) {
      expect(isStoreSession(p)).toBe(false);
    }
  });
});

describe("storeSections", () => {
  const hrefs = (p: string[]) => storeSections(p).map((s) => s.href);

  it("shows a manager all four and a clerk no money or riders", () => {
    expect(hrefs([...MANAGER, ...CLERK])).toEqual(["/store", "/store/riders", "/store/earnings", "/store/settings"]);
    expect(hrefs(CLERK)).toEqual(["/store", "/store/settings"]);
  });
});

describe("redirectFor", () => {
  it("keeps a store user on store pages", () => {
    for (const path of ["/", "/orders", "/marketplace", "/sla", "/payouts", "/rates/balikbayan", "/settings", "/drivers", "/storefront"]) {
      expect([path, redirectFor(MANAGER, path)]).toEqual([path, "/store"]);
    }
    for (const path of ["/store", "/store/riders", "/store/earnings", "/store/settings"]) {
      expect(redirectFor(MANAGER, path)).toBeNull();
    }
  });

  it("keeps a clerk off the manager pages", () => {
    for (const path of ["/store/riders", "/store/earnings", "/store/earnings/2026"]) {
      expect(redirectFor(CLERK, path)).toBe("/store");
    }
    expect(redirectFor(CLERK, "/store/settings")).toBeNull();
  });

  it("keeps everyone else off store pages and otherwise leaves them alone", () => {
    for (const path of ["/store", "/store/riders", "/store/settings"]) {
      expect(redirectFor(PARTNER, path)).toBe("/");
    }
    for (const path of ["/", "/orders", "/settings", "/drivers", "/storefront"]) {
      expect(redirectFor(PARTNER, path)).toBeNull();
    }
  });
});
