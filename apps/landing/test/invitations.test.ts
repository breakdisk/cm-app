import assert from "node:assert/strict";
import { test } from "node:test";

import { invitationPage, joinedPath, postSession, roleLabel, signInSentence } from "@/lib/invitations";
import { sellPage } from "@/lib/sell-page";

const view = { company: "Acme", role: "hub_scanner", email_hint: "a***@example.com", store_name: null, state: "open" };

test("an open invitation names the company, the role and the address", () => {
  assert.deepEqual(invitationPage(view), {
    kind: "open",
    title: "Acme invited you as Hub staff",
    hint: "This invitation was sent to a***@example.com. Sign in with that address.",
  });
  assert.equal(roleLabel("tenant_admin"), "Admin");
  assert.equal(roleLabel("readonly"), "Read only");
});

test("expired, used, cancelled and unknown each have their own sentence", () => {
  const sentences = [null, { ...view, state: "expired" }, { ...view, state: "Accepted" }, { ...view, state: "cancelled" }].map((v) => {
    const page = invitationPage(v);
    assert.ok(page.kind === "gone");
    assert.match(page.sentence, /new link/);
    return page.sentence;
  });
  assert.equal(new Set(sentences).size, 4);
});

test("where people go after joining, and what a refusal says", () => {
  assert.equal(joinedPath(["finance"]), "/admin");
  assert.equal(joinedPath(["vendor"], null), "/merchant/storefront");
  assert.equal(signInSentence(403, "WRONG_ADDRESS"), "Sign in with the address the invitation was sent to.");
  assert.equal(signInSentence(403, "EMAIL_IN_USE"), "This email address is already in use. Use a different one.");
  assert.match(signInSentence(502), /not available/);
});

test("the page reads the session answer", async () => {
  const answer = (body: object, status: number) => {
    globalThis.fetch = async () => new Response(JSON.stringify(body), { status });
    return postSession({ idToken: "id" });
  };
  assert.deepEqual(await answer({ next: "/admin" }, 200), { kind: "in", next: "/admin" });
  const invitations = [{ id: "1", company: "Acme", role: "vendor" }];
  assert.deepEqual(await answer({ code: "INVITATION_PENDING", invitations }, 409), {
    kind: "pending", pending: { idToken: "id", invitations },
  });
  assert.equal((await answer({ code: "SIGNUP_BUSY" }, 403)).kind, "refused");
  globalThis.fetch = async () => { throw new Error("offline"); };
  assert.equal((await postSession({ idToken: "id" })).kind, "refused");
});

test("a seller page is open, closed or unreadable", async () => {
  const open = await sellPage("acme", async () => ({ company: "Acme" }));
  assert.ok(open.kind === "open");
  assert.equal(open.steps.length, 3);
  const closed = await sellPage("acme", async () => null);
  assert.deepEqual(closed, { kind: "closed", sentence: "This company is not taking new sellers here." });
  assert.equal((await sellPage("..", async () => ({ company: "x" }))).kind, "closed");
  console.error = () => {};
  assert.equal((await sellPage("acme", async () => { throw new Error("down"); })).kind, "failed");
});
