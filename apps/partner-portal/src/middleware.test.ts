/** A typed address, as the server sees it. */
import { describe, expect, it } from "@jest/globals";
import { NextRequest } from "next/server";
import { middleware } from "./middleware";

const jwt = (permissions: string[]) => `h.${Buffer.from(JSON.stringify({ permissions })).toString("base64url")}.s`;
const STORE = jwt(["totes:read", "store_riders:manage", "store_ledger:read"]);
const PARTNER = jwt(["carriers:read", "carriers:manage-own"]);

function visit(path: string, token?: string) {
  const req = new NextRequest(`http://portal.test/partner${path}`, {
    headers: token ? { cookie: `__los_at=${token}` } : {},
    nextConfig: { basePath: "/partner" },
  });
  const res = middleware(req);
  const to = res.headers.get("location");
  return to ? new URL(to).pathname + new URL(to).search : null;
}

describe("middleware", () => {
  it("sends a store user from partner pages to the store page", () => {
    for (const path of ["", "/orders", "/payouts", "/settings"]) {
      expect(visit(path, STORE)).toBe("/partner/store");
    }
    expect(visit("/store/riders", STORE)).toBeNull();
  });

  it("sends a partner user from store pages home", () => {
    expect(visit("/store", PARTNER)).toMatch(/^\/partner\/?$/);
    expect(visit("/store/earnings", PARTNER)).toMatch(/^\/partner\/?$/);
    for (const path of ["", "/orders", "/payouts", "/settings"]) {
      expect(visit(path, PARTNER)).toBeNull();
    }
  });

  it("still sends a signed-out visitor to sign in", () => {
    expect(visit("/store")).toBe("/login?role=partner&returnTo=%2Fstore");
    expect(visit("/orders")).toBe("/login?role=partner&returnTo=%2Forders");
  });

  it("leaves the root as it was for a signed-out visitor, and api routes for all", () => {
    expect(visit("")).toBeNull();
    expect(visit("/api/token", STORE)).toBeNull();
  });
});
