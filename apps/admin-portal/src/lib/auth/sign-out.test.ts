import { beforeEach, describe, expect, it } from "@jest/globals";

// Global `jest` (not imported) so next/jest hoists these above the imports.
declare const jest: typeof import("@jest/globals")["jest"];
// The real module, with `clearAuthCache` observable.
jest.mock("@/lib/auth/auth-fetch", () => {
  const actual = jest.requireActual<typeof import("@/lib/auth/auth-fetch")>("@/lib/auth/auth-fetch");
  return { ...actual, clearAuthCache: jest.fn(actual.clearAuthCache) };
});
jest.mock("@/hooks/usePermissions", () => ({ clearPermissionsCache: jest.fn() }));

type Answer = { ok: boolean; status?: number; json?: () => Promise<unknown> };

const fetchMock = jest.fn<(url: string, init: RequestInit) => Promise<Answer>>();
const answered = (body: unknown = {}): Answer => ({ ok: true, status: 200, json: async () => body });
const refused: Answer = { ok: false, status: 500 };

let location: { pathname: string; search: string; href: string };
let signOut: typeof import("./sign-out")["signOut"];
let auth: typeof import("@/lib/auth/auth-fetch");
let permissions: typeof import("@/hooks/usePermissions");

beforeEach(async () => {
  // Stopping refreshes is module state, so every test starts from a fresh one.
  jest.resetModules();
  ({ signOut } = await import("./sign-out"));
  auth = await import("@/lib/auth/auth-fetch");
  permissions = await import("@/hooks/usePermissions");
  location = { pathname: "/admin/dispatch", search: "", href: "" };
  Object.assign(global, { window: { location }, fetch: fetchMock });
  fetchMock.mockReset().mockResolvedValue(answered());
});

const calls = (path: string) => fetchMock.mock.calls.filter(([url]) => url.endsWith(path)).length;

function expectSignedOutOfPage() {
  expect(auth.clearAuthCache).toHaveBeenCalled();
  expect(permissions.clearPermissionsCache).toHaveBeenCalled();
  expect(location.href).toBe("/login?role=admin");
}

describe("signOut", () => {
  it("posts under the base path with a time limit, then clears state and leaves", async () => {
    const timeout = jest.spyOn(AbortSignal, "timeout");

    await expect(signOut()).resolves.toBe(true);

    expect(fetchMock).toHaveBeenCalledTimes(1);
    expect(fetchMock).toHaveBeenCalledWith(
      "/admin/api/auth/signout",
      expect.objectContaining({ method: "POST", credentials: "same-origin", signal: expect.any(AbortSignal) }),
    );
    expect(timeout).toHaveBeenCalledWith(10_000);
    expectSignedOutOfPage();
    timeout.mockRestore();
  });

  it("posts without a prefix when there is no base path", async () => {
    location.pathname = "/dispatch";

    await signOut();

    expect(fetchMock).toHaveBeenCalledWith("/api/auth/signout", expect.anything());
  });

  it("does not leave before the server has answered", async () => {
    let answer: (res: Answer) => void = () => {};
    fetchMock.mockReturnValue(new Promise((resolve) => { answer = resolve; }));

    const done = signOut();
    expect(location.href).toBe("");

    answer(answered());
    await done;
    expectSignedOutOfPage();
  });

  it("retries a refused response once", async () => {
    fetchMock.mockResolvedValueOnce(refused);

    await expect(signOut()).resolves.toBe(true);

    expect(calls("/api/auth/signout")).toBe(2);
    expectSignedOutOfPage();
  });

  it("retries a thrown error once", async () => {
    fetchMock.mockRejectedValueOnce(new Error("offline"));

    await expect(signOut()).resolves.toBe(true);

    expect(calls("/api/auth/signout")).toBe(2);
    expectSignedOutOfPage();
  });

  it.each([
    ["refused", () => fetchMock.mockResolvedValue(refused)],
    ["unreachable", () => fetchMock.mockRejectedValue(new Error("offline"))],
  ])("stays and reports failure when the server is %s twice", async (_, fail) => {
    fail();

    await expect(signOut()).resolves.toBe(false);

    expect(calls("/api/auth/signout")).toBe(2);
    expect(auth.clearAuthCache).not.toHaveBeenCalled();
    expect(permissions.clearPermissionsCache).not.toHaveBeenCalled();
    expect(location.href).toBe("");
  });
});

describe("leaving the platform area", () => {
  it.each(["/admin/platform", "/admin/platform/people", "/platform"])("from %s lets the person choose again", async (path) => {
    location.pathname = path;

    await signOut();

    expect(location.href).toBe("/login");
  });

  it("is not what a company page does", async () => {
    location.pathname = "/admin/platforms";

    await signOut();

    expect(location.href).toBe("/login?role=admin");
  });
});

describe("signOut and token refresh", () => {
  it("starts no refresh once sign-out has begun, and does not report an expired session", async () => {
    let answer: (res: Answer) => void = () => {};
    fetchMock.mockImplementation((url) =>
      url.endsWith("/api/auth/signout")
        ? new Promise((resolve) => { answer = resolve; })
        : Promise.resolve({ ok: false, status: 401 }),
    );

    const done = signOut();
    await expect(auth.getAccessToken()).resolves.toBeNull();
    await expect(auth.getAccessToken(true)).resolves.toBeNull();
    await auth.authFetch("https://api.test/v1/things");

    expect(calls("/api/auth/refresh")).toBe(0);
    expect(calls("/api/token")).toBe(0);
    expect(location.href).toBe("");

    answer(answered());
    await done;
    expectSignedOutOfPage();
  });

  it("starts no refresh for a call that was already looking for a token", async () => {
    let noCookie: (res: Answer) => void = () => {};
    fetchMock.mockImplementation((url) =>
      url.endsWith("/api/token")
        ? new Promise((resolve) => { noCookie = resolve; })
        : Promise.resolve(answered({ access_token: "new" })),
    );
    const early = auth.getAccessToken();

    await signOut();
    noCookie({ ok: false, status: 401 });

    await expect(early).resolves.toBeNull();
    expect(calls("/api/auth/refresh")).toBe(0);
  });

  it("waits for a refresh already under way before posting", async () => {
    let finishRefresh: (res: Answer) => void = () => {};
    fetchMock.mockImplementation((url) =>
      url.endsWith("/api/auth/refresh")
        ? new Promise((resolve) => { finishRefresh = resolve; })
        : Promise.resolve(answered()),
    );
    const refresh = auth.getAccessToken(true);

    const done = signOut();
    await new Promise((resolve) => setImmediate(resolve));
    expect(calls("/api/auth/signout")).toBe(0);

    finishRefresh(answered({ access_token: "new" }));
    await refresh;
    await done;
    expect(calls("/api/auth/signout")).toBe(1);
  });

  it("aborts a refresh that never answers, so sign-out still goes ahead", async () => {
    jest.useFakeTimers();
    fetchMock.mockImplementation((url, init) =>
      url.endsWith("/api/auth/refresh")
        ? new Promise((_, reject) => { init.signal?.addEventListener("abort", () => reject(new Error("aborted"))); })
        : Promise.resolve(answered()),
    );
    void auth.getAccessToken(true);

    const done = signOut();
    await jest.advanceTimersByTimeAsync(10_000);

    await expect(done).resolves.toBe(true);
    jest.useRealTimers();
  });

  it("refreshes again after a failed sign-out", async () => {
    fetchMock.mockImplementation(async (url) =>
      url.endsWith("/api/auth/signout") ? refused : answered({ access_token: "new" }),
    );

    await signOut();

    await expect(auth.getAccessToken(true)).resolves.toBe("new");
    expect(calls("/api/auth/refresh")).toBe(1);
  });
});
