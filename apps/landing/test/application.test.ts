import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";
import { NextRequest } from "next/server";

import { GET, POST } from "@/app/api/company/route";
import { POST as finalize } from "@/app/api/tenants/finalize/route";
import { applicationView, finalizeSentence, readCompany, sendApplication, signInPath } from "@/lib/application";
import { signInSentence } from "@/lib/invitations";
import { fakeServer, json, type Call } from "./fake-web";

console.warn = () => {};

const jwt = (claims: object) => `h.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.s`;
const fresh = { access_token: jwt({}), refresh_token: "rt2", expires_in: 900, token_type: "Bearer" };
const company = (state: string) => ({
  id: "t", name: "Acme", currency: "PHP", region: "PH", owner_email: "ann@example.test",
  standing: { state, review_note: "Name the business." },
});

let state: string;
let me: (call: Call) => Response;
let renew: () => Response;
let calls: Call[];

beforeEach(() => {
  state = "under_review";
  me = () => json({ data: company(state) });
  renew = () => json({ data: fresh });
  calls = fakeServer((call) => {
    if (call.path === "/v1/auth/refresh") return renew();
    if (call.path.endsWith("/finalize")) return json({ error: { code: "CONFLICT", message: "raw words" } }, 409);
    return me(call);
  });
});

const request = (cookie: Record<string, string>, body?: unknown) =>
  new NextRequest("http://localhost/api/company", {
    method: body === undefined ? "GET" : "POST",
    headers: { cookie: Object.entries(cookie).map(([k, v]) => `${k}=${v}`).join("; ") },
    body: body === undefined ? undefined : JSON.stringify(body),
  });
const signedIn = { __los_at: jwt({}), __los_rt: "rt" };
const paths = () => calls.map((c) => c.path);

test("each state has its view", () => {
  const views = { draft: "form", under_review: "waiting", rejected: "rejected", active: "open", restricted: "open", closed: "closed" };
  for (const [name, view] of Object.entries(views)) assert.equal(applicationView({ state: name }), view, name);
});

test("the company is read with the session, without renewing", async () => {
  const res = await GET(request(signedIn));
  assert.equal(res.status, 200);
  assert.deepEqual(await res.json(), { name: "Acme", currency: "PHP", region: "PH", standing: company(state).standing });
  assert.deepEqual(paths(), ["/v1/tenants/me"]);
});

test("an expired session is renewed once", async () => {
  me = (call) => call.token === `Bearer ${signedIn.__los_at}x` ? json({}, 401) : json({ data: company(state) });
  const res = await GET(request({ ...signedIn, __los_at: `${signedIn.__los_at}x` }));
  assert.equal(res.status, 200);
  assert.deepEqual(paths(), ["/v1/tenants/me", "/v1/auth/refresh", "/v1/tenants/me"]);
  assert.match(res.headers.get("set-cookie") ?? "", /__los_rt=rt2/);

  calls.length = 0;
  assert.equal((await GET(request({ __los_rt: "rt" }))).status, 200);
  assert.deepEqual(paths(), ["/v1/auth/refresh", "/v1/tenants/me"]);
});

test("checking again always renews", async () => {
  const res = await POST(request(signedIn, {}));
  assert.equal(res.status, 200);
  assert.deepEqual(paths(), ["/v1/auth/refresh", "/v1/tenants/me"]);
});

test("an approval found with the applicant's token renews it before the portal", async () => {
  state = "active";
  const res = await GET(request({ ...signedIn, __los_at: jwt({ onboarding: true }) }));
  assert.equal(res.status, 200);
  assert.deepEqual(paths(), ["/v1/tenants/me", "/v1/auth/refresh"]);
  assert.match(res.headers.get("set-cookie") ?? "", /__los_rt=rt2/);
});

test("without a session, or with an ended one, the answer is 401", async () => {
  const nobody = await GET(request({}));
  assert.equal(nobody.status, 401);
  assert.equal(((await nobody.json()) as { code: string }).code, "NO_SESSION");
  assert.equal(calls.length, 0);
  renew = () => json({ error: { code: "UNAUTHORIZED", message: "Unauthorized: Session ended" } }, 401);
  const res = await POST(request(signedIn, {}));
  assert.equal(res.status, 401);
  assert.match(res.headers.get("set-cookie") ?? "", /__los_rt=;/);
  assert.equal(((await res.json()) as { code: string }).code, "SESSION_ENDED");
});

test("a platform session is told apart from a fault, and keeps its cookies", async () => {
  me = () => json({ error: { code: "FORBIDDEN", message: "Forbidden" } }, 403);
  const res = await GET(request(signedIn));
  assert.equal(res.status, 403);
  assert.equal(((await res.json()) as { code: string }).code, "NOT_COMPANY");
  assert.equal(res.headers.get("set-cookie"), null);
});

test("an application that was sent stays sent when the session cannot be renewed", async () => {
  renew = () => json({}, 500);
  calls = fakeServer((call) => call.path === "/v1/auth/refresh" ? renew() : json({ data: { tenant_id: "t", slug: "acme", status: "draft" } }));
  const res = await finalize(request(signedIn, { business_name: "Acme", currency: "PHP", region: "PH" }));
  assert.equal(res.status, 200);
  assert.equal(((await res.json()) as { tenant: { status: string } }).tenant.status, "draft");
});

test("a fault on the server is not passed on", async () => {
  me = () => json({ error: { code: "INTERNAL", message: "db password wrong" } }, 500);
  const res = await GET(request(signedIn));
  assert.equal(res.status, 502);
  assert.doesNotMatch(await res.text(), /password/);
});

test("sending the application works after the access token ran out, and refusals are plain", async () => {
  const res = await finalize(request({ __los_rt: "rt" }, { business_name: "Acme", currency: "PHP", region: "PH" }));
  assert.equal(res.status, 409);
  assert.equal(((await res.json()) as { error: string }).error, finalizeSentence(409));
  assert.deepEqual(paths(), ["/v1/auth/refresh", "/v1/tenants/me/finalize"]);
  assert.doesNotMatch(finalizeSentence(403), /permission/);
});

/** Scripts the page's own routes; returns what was asked. */
function pageRoutes(answers: Record<string, [number, unknown]>): string[] {
  const asked: string[] = [];
  globalThis.fetch = async (input, init) => {
    const key = `${init?.method} ${String(input)}`;
    asked.push(key);
    const [status, body] = answers[key] ?? [500, {}];
    return json(body, status);
  };
  return asked;
}

test("the page learns whether it is signed in, and whether reading worked", async () => {
  const cases: [number, unknown, object][] = [
    [401, { code: "NO_SESSION" }, { kind: "signed_out", ended: false }],
    [401, { code: "SESSION_ENDED" }, { kind: "signed_out", ended: true }],
    [403, { code: "NOT_COMPANY" }, { kind: "signed_out", ended: false }],
    [502, {}, { kind: "failed" }],
  ];
  for (const [status, body, expected] of cases) {
    pageRoutes({ "GET /api/company": [status, body] });
    assert.deepEqual(await readCompany(false), expected);
  }
  pageRoutes({ "POST /api/company": [200, { name: "Acme", standing: { state: "draft" } }] });
  assert.equal((await readCompany(true)).kind, "company");
});

test("signing in again keeps the portal, and says expired only when it did", () => {
  assert.equal(signInPath("merchant", false), "/login?role=merchant");
  assert.equal(signInPath("partner", true), "/login?role=partner&error=expired");
});

const SEND = "POST /api/tenants/finalize";
const READ = "GET /api/company";
const form = { business_name: "Acme", currency: "PHP", region: "PH" };
const stored = (state: string) => ({ name: "Acme", currency: "PHP", region: "PH", standing: { state } });

test("sending: active goes to the portal, anything else waits, without another read", async () => {
  for (const [status, kind] of [["active", "portal"], ["draft", "waiting"]]) {
    const asked = pageRoutes({ [SEND]: [200, { ok: true, tenant: { status } }] });
    assert.equal((await sendApplication(form)).kind, kind);
    assert.deepEqual(asked, [SEND]);
  }
});

test("sending: already sent shows where it stands", async () => {
  pageRoutes({ [SEND]: [409, {}], [READ]: [200, stored("under_review")] });
  assert.deepEqual(await sendApplication(form), { kind: "company", company: stored("under_review") });
});

test("sending: sent but unreadable is not a failure to send", async () => {
  for (const send of [[409, {}], [200, {}]] as [number, unknown][]) {
    pageRoutes({ [SEND]: send, [READ]: [502, {}] });
    assert.deepEqual(await sendApplication(form), { kind: "unread" });
  }
});

test("sending: signed out, refused and unreachable", async () => {
  pageRoutes({ [SEND]: [401, { code: "NO_SESSION" }] });
  assert.deepEqual(await sendApplication(form), { kind: "signed_out", ended: false });
  pageRoutes({ [SEND]: [401, { code: "SESSION_ENDED" }] });
  assert.deepEqual(await sendApplication(form), { kind: "signed_out", ended: true });
  pageRoutes({ [SEND]: [422, {}] });
  assert.deepEqual(await sendApplication(form), { kind: "refused", sentence: finalizeSentence(422) });
  globalThis.fetch = async () => { throw new Error("offline"); };
  assert.equal((await sendApplication(form)).kind, "refused");
});

test("a platform refusal says what to do", () => {
  assert.equal(
    signInSentence(403, "PLATFORM_REFUSED"),
    "This account cannot open the platform. Choose My company, or use a different account.",
  );
});

test("an older identity answers without a standing: the status decides", async () => {
  for (const [status, expected] of [["draft", "draft"], ["active", "active"]]) {
    const { standing: _, ...old } = company("draft");
    me = () => json({ data: { ...old, status } });
    const res = await GET(request(signedIn));
    assert.equal(res.status, 200, status);
    assert.deepEqual(((await res.json()) as { standing: unknown }).standing, { state: expected });
  }
});
