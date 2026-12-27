import assert from "node:assert/strict";
import { test } from "node:test";

import { setLosCookies } from "@/lib/los-cookies";

const jwt = (claims: object) => `h.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.s`;
const inSeconds = (n: number) => Math.floor(Date.now() / 1000) + n;

function cookiesFor(refresh_token: string) {
  const set: Record<string, { maxAge?: number }> = {};
  const res = { cookies: { set: (name: string, _value: string, options: { maxAge?: number }) => void (set[name] = options) } };
  setLosCookies(res as never, { access_token: "a", refresh_token, expires_in: 900 });
  return set;
}

test("a platform sign-in is not kept longer than it lasts", () => {
  const set = cookiesFor(jwt({ platform: true, exp: inSeconds(43_200) }));
  assert.equal(set.__los_at.maxAge, 900);
  const kept = set.__los_rt.maxAge!;
  assert.ok(kept > 43_100 && kept <= 43_200, String(kept));
});

test("a company sign-in is kept as before", () => {
  for (const token of [jwt({ exp: inSeconds(3600) }), "not-a-token"]) {
    assert.equal(cookiesFor(token).__los_rt.maxAge, 60 * 60 * 24 * 30);
  }
});
