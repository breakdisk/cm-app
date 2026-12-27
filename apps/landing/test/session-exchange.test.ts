import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import { signIn, type VerifiedUser } from "@/lib/session-exchange";
import { fakeServer, json, type Call } from "./fake-web";

process.env.LOGISTICOS_INTERNAL_SECRET = "test-secret";
console.error = () => {};

const user: VerifiedUser = { uid: "fb-1", email: "ann@example.com", emailVerified: true };
const preview = (over: object = {}) => ({
  id: "inv-1", company: "Acme", role: "dispatcher", email_hint: "a***@example.com", store_name: null, state: "open", ...over,
});
const session = (roles: string[]) => ({
  access_token: "a", refresh_token: "r", expires_in: 900, token_type: "Bearer",
  user: { id: "u", tenant_id: "t", tenant_slug: "acme", email: user.email, roles, onboarding_required: false },
});
const ok = (data: unknown) => json({ data });
const forbidden = (word: string) => json({ error: { code: "FORBIDDEN", message: `Forbidden: ${word}` } }, 403);

const google: VerifiedUser = { ...user, provider: "google.com" };
const platformTokens = { access_token: "pa", refresh_token: "pr", expires_in: 900, token_type: "Bearer" };

let previews: unknown[] = [];
let lookup: () => Response;
let platform: () => Response;
let exchange: () => Response;
let calls: Call[];

beforeEach(() => {
  previews = [];
  exchange = () => ok(session(["dispatcher"]));
  lookup = () => ok({ staff: true });
  platform = () => ok(platformTokens);
  calls = fakeServer((call) => {
    if (call.path.endsWith("/preview")) {
      const next = previews.shift();
      return next ? ok(next) : json({ error: {} }, 404);
    }
    if (call.path.endsWith("/for-email")) return ok([{ id: "inv-1", company: "Acme", role: "vendor" }]);
    if (call.path.endsWith("/platform/lookup")) return lookup();
    if (call.path.endsWith("/exchange-platform")) return platform();
    return exchange();
  });
});

const sent = () => calls.find((c) => c.path.endsWith("/exchange-firebase"))?.body as Record<string, unknown>;

test("a token becomes its id and portal on the server, whatever the request says", async () => {
  previews = [preview(), preview({ state: "accepted" })];
  const out = await signIn(user, { role: "merchant", invitationToken: "tok", acceptInvitationId: "other", vendorCompany: undefined });
  assert.equal(out.status, 200);
  assert.equal(out.body.next, "/admin");
  assert.ok(out.tokens);
  assert.equal(sent().role, "admin");
  assert.equal(sent().accept_invitation_id, "inv-1");
});

test("a new vendor lands on the storefront with the store's name", async () => {
  previews = [preview({ role: "vendor", store_name: "Ann's Kitchen" }), preview({ state: "accepted" })];
  exchange = () => ok(session(["vendor"]));
  const out = await signIn(user, { role: "", invitationToken: "tok" });
  assert.equal(sent().role, "merchant");
  assert.equal(out.body.next, "/merchant/storefront?name=Ann%27s+Kitchen");
});

test("applying sends the company and the merchant portal", async () => {
  exchange = () => ok(session(["vendor"]));
  const out = await signIn(user, { role: "admin", vendorCompany: "acme" });
  assert.equal(sent().role, "merchant");
  assert.equal(sent().vendor_company, "acme");
  assert.equal(out.body.next, "/merchant/storefront");
});

test("an ordinary sign-in answers as before", async () => {
  const out = await signIn({ ...user, emailVerified: false }, { role: "admin" });
  assert.equal(out.status, 200);
  assert.equal(out.body.next, undefined);
});

test("a pending invitation is answered 409 with the choices", async () => {
  exchange = () => forbidden("invitation_pending");
  const out = await signIn(user, { role: "merchant" });
  assert.equal(out.status, 409);
  assert.equal(out.body.code, "INVITATION_PENDING");
  assert.deepEqual(out.body.invitations, [{ id: "inv-1", company: "Acme", role: "vendor" }]);
  assert.equal(out.tokens, undefined);
});

test("an unproven address is shown no invitations and joins nothing", async () => {
  exchange = () => forbidden("invitation_pending");
  const unproven = { ...user, emailVerified: false };
  assert.equal((await signIn(unproven, { role: "merchant" })).body.code, "EMAIL_NOT_VERIFIED");
  assert.ok(!calls.some((c) => c.path.endsWith("/for-email")));
  calls.length = 0;
  assert.equal((await signIn(unproven, { role: "admin", acceptInvitationId: "inv-1" })).body.code, "EMAIL_NOT_VERIFIED");
  assert.equal(calls.length, 0);
});

test("gone while still open means another address was used", async () => {
  previews = [preview(), preview()];
  exchange = () => forbidden("invitation_gone");
  assert.equal((await signIn(user, { role: "", invitationToken: "tok" })).body.code, "WRONG_ADDRESS");
  previews = [preview(), preview({ state: "cancelled" })];
  const out = await signIn(user, { role: "", invitationToken: "tok" });
  assert.equal(out.body.code, "INVITATION_GONE");
  assert.equal(out.body.state, "cancelled");
});

test("an account that already existed does not count as joining", async () => {
  previews = [preview(), preview()];
  const out = await signIn(user, { role: "", invitationToken: "tok" });
  assert.equal(out.body.code, "NOT_JOINED");
  assert.equal(out.tokens, undefined);
});

test("an unknown token never reaches the exchange", async () => {
  const out = await signIn(user, { role: "", invitationToken: "nope" });
  assert.equal(out.body.code, "INVITATION_GONE");
  assert.equal(out.body.state, "unknown");
  assert.equal(sent(), undefined);
});

test("each refusal keeps its own code, and server faults stay private", async () => {
  for (const word of ["email_in_use", "signup_closed", "signup_busy", "role_mismatch"]) {
    exchange = () => forbidden(word);
    assert.equal((await signIn(user, { role: "merchant", vendorCompany: "acme" })).body.code, word.toUpperCase());
  }
  exchange = () => json({ error: { code: "INTERNAL", message: "db password wrong" } }, 500);
  const out = await signIn(user, { role: "admin" });
  assert.equal(out.status, 502);
  assert.doesNotMatch(String(out.body.error), /password/);
});

test("a role claim for another portal is still refused", async () => {
  const out = await signIn({ ...user, claimRole: "customer" }, { role: "admin" });
  assert.equal(out.status, 403);
  assert.equal(sent(), undefined);
});

test("the server hears whether the address was proven, and its refusal has plain words", async () => {
  await signIn({ ...user, emailVerified: false }, { role: "merchant" });
  assert.equal(sent().email_verified, false);

  exchange = () => json({ error: { code: "UNAUTHORIZED", message: "Unauthorized: Firebase email not verified" } }, 401);
  const out = await signIn({ ...user, emailVerified: false }, { role: "merchant" });
  assert.equal(out.status, 401);
  assert.equal(out.body.error, "We could not confirm this email address. Sign in with Google or an email link.");
});

const paths = () => calls.map((c) => c.path.replace("/v1/internal", ""));
const TRY_AGAIN = /try again/i;

test("platform staff signing in with Google are asked first, and nothing is created", async () => {
  for (const role of ["admin", "merchant", "partner", "customer"]) {
    calls.length = 0;
    const out = await signIn(google, { role });
    assert.equal(out.status, 409);
    assert.equal(out.body.code, "CHOOSE_AREA");
    assert.equal(out.tokens, undefined);
    assert.deepEqual(paths(), ["/platform/lookup"]);
    assert.deepEqual(calls[0].body, { email: user.email });
  }
});

test("a role claim does not keep platform staff from the question", async () => {
  assert.equal((await signIn({ ...google, claimRole: "merchant" }, { role: "admin" })).body.code, "CHOOSE_AREA");
});

test("choosing the company is the usual sign-in", async () => {
  const out = await signIn(google, { role: "admin", area: "company" });
  assert.equal(out.status, 200);
  assert.equal(out.body.next, undefined);
  assert.equal(out.tokens?.access_token, "a");
  assert.deepEqual(paths(), ["/auth/exchange-firebase"]);
});

test("choosing the platform sends the verified identity and goes to the platform", async () => {
  const out = await signIn(google, { role: "admin", area: "platform" });
  assert.equal(out.status, 200);
  assert.equal(out.body.next, "/admin/platform");
  assert.equal(out.tokens?.access_token, "pa");
  assert.deepEqual(paths(), ["/auth/exchange-platform"]);
  assert.deepEqual(calls[0].body, { firebase_uid: "fb-1", email: user.email, email_verified: true, provider: "google.com" });
});

test("only a Google sign-in is asked, and only it opens the platform", async () => {
  for (const provider of ["facebook.com", "password", undefined]) {
    calls.length = 0;
    const other = { ...user, provider };
    assert.equal((await signIn(other, { role: "admin" })).status, 200);
    assert.deepEqual(paths(), ["/auth/exchange-firebase"]);
    calls.length = 0;
    const out = await signIn(other, { role: "admin", area: "platform" });
    assert.equal(out.status, 403);
    assert.equal(out.tokens, undefined);
    assert.equal(calls.length, 0);
  }
  assert.equal((await signIn({ ...google, emailVerified: false }, { role: "admin", area: "platform" })).status, 403);
  assert.equal(calls.length, 0);
});

test("someone who is not platform staff is answered as before", async () => {
  lookup = () => ok({ staff: false });
  const out = await signIn(google, { role: "admin" });
  const before = await signIn(user, { role: "admin" });
  assert.deepEqual(out, before);
});

test("a lookup that fails does not stop a company sign-in", async () => {
  lookup = () => json({ error: { code: "INTERNAL", message: "boom" } }, 500);
  const out = await signIn(google, { role: "admin" });
  assert.equal(out.status, 200);
  assert.ok(out.tokens);
});

test("a platform sign-in that fails says to try again, or that it cannot be used", async () => {
  platform = () => json({ error: { code: "INTERNAL", message: "db password wrong" } }, 500);
  const down = await signIn(google, { role: "admin", area: "platform" });
  assert.equal(down.status, 502);
  assert.match(String(down.body.error), TRY_AGAIN);
  assert.doesNotMatch(String(down.body.error), /password/);

  platform = () => forbidden("insufficient permissions for platform_refused");
  const refused = await signIn(google, { role: "admin", area: "platform" });
  assert.equal(refused.status, 403);
  assert.equal(refused.body.code, "PLATFORM_REFUSED");
  assert.doesNotMatch(String(refused.body.error), /permissions|platform_refused/);
  assert.equal(refused.tokens, undefined);
});

test("joining is never asked", async () => {
  previews = [preview(), preview({ state: "accepted" })];
  assert.equal((await signIn(google, { role: "", invitationToken: "tok" })).status, 200);
  await signIn(google, { role: "admin", acceptInvitationId: "inv-1" });
  await signIn(google, { role: "merchant", vendorCompany: "acme" });
  assert.ok(!paths().some((p) => p.startsWith("/platform")));
});

test("a closed company is told so", async () => {
  exchange = () => forbidden("insufficient permissions for company_closed");
  const out = await signIn(user, { role: "admin" });
  assert.equal(out.status, 403);
  assert.equal(out.body.code, "COMPANY_CLOSED");
  assert.equal(out.body.error, "This company's account is closed. Contact CargoMarket.");
});
