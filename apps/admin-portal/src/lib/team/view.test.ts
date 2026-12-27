import { describe, expect, it } from "@jest/globals";
import { inviteMessage, inviteState, joinLink, listState, memberState, refusalText, roleLabel, sellLink } from "./view";

describe("links and messages", () => {
  it("builds both links from the page's own address", () => {
    expect(joinLink("https://x.test", "a+b/c")).toBe("https://x.test/join?token=a%2Bb%2Fc");
    expect(sellLink("https://x.test", "demo")).toBe("https://x.test/sell/demo");
  });
  it("names the person, company, role and address", () => {
    const text = inviteMessage({ firstName: "Ana", company: "Demo", role: "readonly", email: "ana@x.test", link: "L" });
    expect(text).toContain("Hi Ana, Demo invited you to join as Read only.");
    expect(text).toContain("sign in with ana@x.test: L");
    expect(inviteMessage({ firstName: "", company: "", role: "vendor", email: "a@x.test", link: "L" }))
      .toContain("Hi, our company invited you to sell with us.");
  });
});

describe("states", () => {
  const now = new Date("2026-12-26T00:00:00Z");
  it("tells open from expired invitations", () => {
    expect(inviteState({ expires_at: "2026-12-27T00:00:00Z" }, now)).toBe("Invited");
    expect(inviteState({ expires_at: "2026-12-25T00:00:00Z" }, now)).toBe("Invitation expired");
    expect(inviteState({ state: "Expired" }, now)).toBe("Invitation expired");
    expect(memberState({ active: false })).toBe("Off");
  });
  it("picks what a list shows", () => {
    expect(listState({ loading: true, count: 0 })).toBe("loading");
    expect(listState({ loading: false, count: 0 })).toBe("empty");
    expect(listState({ loading: false, count: 2 })).toBe("ready");
    expect(listState({ loading: false, status: 404, count: 0 })).toBe("unavailable");
    expect(listState({ loading: false, status: 500, count: 0 })).toBe("failed");
  });
  it("uses the agreed role names", () => {
    expect(["admin", "tenant_admin", "hub_scanner"].map(roleLabel)).toEqual(["Admin", "Admin", "Hub staff"]);
  });
});

describe("refusalText", () => {
  it("reads JSON and plain text", () => {
    const json = JSON.stringify({ error: { code: "CONFLICT", message: "Conflict: This email address is already in use. Use a different one." } });
    expect(refusalText(409, json)).toBe("This email address is already in use. Use a different one.");
    expect(refusalText(409, "already invited")).toBe("This person is already invited.");
    expect(refusalText(409, "this store is already live")).toBe("This store is already live.");
  });
  it("keeps technical answers out", () => {
    expect(refusalText(403, "Forbidden: insufficient permissions for users:manage")).toBe("You don't have permission to do this.");
    expect(refusalText(502, "<html>")).toBe("Something went wrong. Try again.");
    expect(refusalText(400, "")).toBe("Something went wrong. Try again.");
  });
});
