import { describe, expect, it } from "@jest/globals";
import { NextResponse } from "next/server";
import { setLosCookies } from "./los-cookies";

const token = (claims: object) => `x.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.y`;
const kept = (refresh_token: string) => {
  const res = NextResponse.json({});
  setLosCookies(res, { access_token: "at", refresh_token, expires_in: 900 });
  return res.cookies.get("__los_rt")!.maxAge!;
};

describe("how long the refresh cookie lasts", () => {
  it("ends with a platform sign-in", () => {
    const age = kept(token({ platform: true, exp: Math.floor(Date.now() / 1000) + 3600 }));
    expect(age).toBeGreaterThan(3590);
    expect(age).toBeLessThanOrEqual(3600);
  });

  it("is 30 days for a company", () => {
    expect(kept(token({ exp: Math.floor(Date.now() / 1000) + 3600 }))).toBe(60 * 60 * 24 * 30);
    expect(kept("unreadable")).toBe(60 * 60 * 24 * 30);
  });
});
