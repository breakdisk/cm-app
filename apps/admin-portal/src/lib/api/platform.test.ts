import { beforeEach, describe, expect, it } from "@jest/globals";

// Global `jest` (not imported) so the mocks are hoisted above the imports.
declare const jest: typeof import("@jest/globals")["jest"];
jest.mock("@/lib/auth/auth-fetch", () => ({ authFetch: jest.fn(), renewalUnavailable: jest.fn(() => false) }));
jest.mock("@/lib/auth/sign-out", () => ({ signOut: jest.fn(async () => true) }));

type Mocks = {
  authFetch: import("@jest/globals").jest.Mock<(url: string, init?: RequestInit) => Promise<Response>>;
  renewalUnavailable: import("@jest/globals").jest.Mock<() => boolean>;
};
let api: typeof import("./platform");
let auth: Mocks;
let signOut: import("@jest/globals").jest.Mock<() => Promise<boolean>>;

beforeEach(async () => {
  jest.resetModules();
  jest.clearAllMocks();
  api = await import("./platform");
  auth = (await import("@/lib/auth/auth-fetch")) as unknown as Mocks;
  signOut = (await import("@/lib/auth/sign-out")).signOut as unknown as typeof signOut;
  auth.renewalUnavailable.mockReturnValue(false);
});

const answer = (status: number, body: unknown) =>
  auth.authFetch.mockResolvedValue(new Response(typeof body === "string" ? body : JSON.stringify(body), { status }));
const refused = (message: string) => ({ error: { code: "FORBIDDEN", message } });

describe("platform requests", () => {
  it("answers with data", async () => {
    answer(200, { data: { review_new_companies: true } });
    await expect(api.platformApi.settings()).resolves.toEqual({ review_new_companies: true });
  });

  const invite = { email: "ada@example.test", first_name: "Ada", last_name: "L", reason: "why" };
  it.each([
    ["invite", () => api.platformApi.inviteAdmin("c 1", invite), "POST", "", JSON.stringify(invite)],
    ["renew", () => api.platformApi.renewAdminInvitation("c 1"), "POST", "/renew", undefined],
    ["cancel", () => api.platformApi.cancelAdminInvitation("c 1"), "DELETE", "", undefined],
  ])("%s an admin invitation", async (_name, send, method, end, body) => {
    answer(200, { data: null });
    await send();
    const [url, init] = auth.authFetch.mock.calls[0];
    expect(url.endsWith(`/v1/platform/companies/c%201/admin-invitation${end}`)).toBe(true);
    expect(init).toEqual({ method, body });
  });

  it("keeps the code of a refusal", async () => {
    answer(409, { error: { code: "HAS_ADMIN", message: "x" } });
    await expect(api.platformApi.renewAdminInvitation("1")).rejects.toMatchObject({ kind: "conflict", code: "HAS_ADMIN" });
    answer(409, "nonsense");
    await expect(api.platformApi.renewAdminInvitation("1")).rejects.toMatchObject({ kind: "conflict", code: "" });
  });

  it.each([
    [401, refused("x")],
    [403, refused("Forbidden: insufficient permissions for platform_refused")],
  ])("signs out once on %s", async (status, body) => {
    answer(status, body);
    await expect(api.platformApi.me()).rejects.toMatchObject({ kind: "ended" });
    answer(status, body);
    await expect(api.platformApi.me()).rejects.toMatchObject({ kind: "ended" });
    expect(signOut).toHaveBeenCalledTimes(1);
  });

  it("keeps the session when it only could not be renewed just now", async () => {
    auth.renewalUnavailable.mockReturnValue(true);
    answer(401, "");
    await expect(api.platformApi.me()).rejects.toMatchObject({ kind: "general" });
    expect(signOut).not.toHaveBeenCalled();
  });

  it("stays signed in on other refusals", async () => {
    answer(409, { error: { code: "CONFLICT", message: "closed" } });
    await expect(api.platformApi.reopen("1", "why")).rejects.toMatchObject({ kind: "conflict" });
    answer(403, refused("Forbidden: insufficient permissions for platform:manage"));
    await expect(api.platformApi.staff()).rejects.toMatchObject({ kind: "owner_only" });
    expect(signOut).not.toHaveBeenCalled();
  });
});
