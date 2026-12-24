import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import { addToCart, loadCart, saveCart } from "@/lib/cart";
import {
  SignedOut, customerFetch, isSignedIn, normalisePhone, sendCode, verifyCode,
} from "@/lib/customer-session";
import { fakeServer, freshTab, json, text, type Call } from "./fake-web";

beforeEach(() => { freshTab(); });

test("a phone number is understood however it is typed", () => {
  for (const typed of ["+971 50 123 4567", "00971501234567", "0501234567", "+9710501234567", "050-123-4567", "501234567"]) {
    assert.equal(normalisePhone(typed, "AED"), "+971501234567", typed);
  }
  assert.equal(normalisePhone("09171234567", "PHP"), "+639171234567");
  assert.equal(normalisePhone("+63 917 123 4567", "AED"), "+639171234567");
});

test("something that is not a phone number is refused", () => {
  for (const typed of ["123", "", "call me", "+971", "05012345678901234"]) {
    assert.equal(normalisePhone(typed, "AED"), null, typed);
  }
});

const tokens = (n: number) => json({ data: { access_token: `a${n}`, refresh_token: `r${n}` } });

async function signIn() {
  fakeServer(() => tokens(1));
  await verifyCode("+971501234567", "123456", "acme");
}

/** `a1` has run out; renewing gives `a2`. */
const expired = (renew: () => Response | Error) => (c: Call) =>
  c.path === "/v1/auth/refresh" ? renew() : c.token === "Bearer a1" ? text("", 401) : json({ ok: true });

test("the code is asked for and checked for this company, as a customer", async () => {
  const calls = fakeServer((c) => (c.path.endsWith("/send") ? json({ data: {} }) : tokens(1)));
  await sendCode("+971501234567", "acme");
  assert.equal(isSignedIn("acme"), false);
  await verifyCode("+971501234567", "654321", "acme");

  assert.deepEqual(calls.map((c) => [c.path, c.body]), [
    ["/v1/auth/otp/send", { phone_number: "+971501234567", tenant_slug: "acme", role: "customer" }],
    ["/v1/auth/otp/verify", { phone_number: "+971501234567", otp_code: "654321", tenant_slug: "acme", role: "customer" }],
  ]);
  assert.equal(isSignedIn("acme"), true);
  assert.equal(isSignedIn("another"), false);
});

test("a wrong code is said plainly", async () => {
  fakeServer(() => json({ error: { code: "UNAUTHORIZED", message: "Unauthorized: Invalid or expired OTP" } }, 401));
  await assert.rejects(verifyCode("+971501234567", "000000", "acme"), /code is not right or has expired/);
});

test("too many codes keeps the server's own words", async () => {
  fakeServer(() => json({ error: { message: "Business rule violation: Too many codes requested. Please try again in a few minutes." } }, 422));
  await assert.rejects(sendCode("+971501234567", "acme"), { message: "Too many codes requested. Please try again in a few minutes." });
});

test("a run-out sign-in is renewed once and the call repeated", async () => {
  await signIn();
  const calls = fakeServer(expired(() => tokens(2)));
  const res = await customerFetch("acme", "/v1/omnideliv/orders");

  assert.equal(res.status, 200);
  assert.deepEqual(calls.map((c) => [c.path, c.token]), [
    ["/v1/omnideliv/orders", "Bearer a1"],
    ["/v1/auth/refresh", null],
    ["/v1/omnideliv/orders", "Bearer a2"],
  ]);
  assert.deepEqual(calls[1].body, { refresh_token: "r1" });
});

test("two calls at once renew once", async () => {
  await signIn();
  const calls = fakeServer(expired(() => tokens(2)));
  await Promise.all([customerFetch("acme", "/a"), customerFetch("acme", "/b")]);
  assert.equal(calls.filter((c) => c.path === "/v1/auth/refresh").length, 1);
});

test("a failed renewal signs out and leaves the basket", async () => {
  await signIn();
  saveCart("kanto", addToCart([], { item_id: "rice", name: "Rice", price_cents: 100, category: null }, 1, []));
  fakeServer(expired(() => text("", 401)));

  await assert.rejects(customerFetch("acme", "/v1/omnideliv/orders"), SignedOut);
  assert.equal(isSignedIn("acme"), false);
  assert.equal(loadCart("kanto").length, 1);
});

test("a renewal that gets no answer does not sign out", async () => {
  await signIn();
  fakeServer(expired(() => new TypeError("offline")));
  await assert.rejects(customerFetch("acme", "/a"), TypeError);
  assert.equal(isSignedIn("acme"), true);
});

test("without a sign-in nothing is sent", async () => {
  const calls = fakeServer(() => json({}));
  await assert.rejects(customerFetch("acme", "/a"), SignedOut);
  assert.equal(calls.length, 0);
});
