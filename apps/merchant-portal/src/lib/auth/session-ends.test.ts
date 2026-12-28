import { beforeEach, describe, expect, it, jest } from "@jest/globals";
import { authFetch, clearAuthCache } from "./auth-fetch";
import { createApiClient } from "@/lib/api/client";

const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });

const assign = jest.fn<(url: string) => void>();
let refreshes: number;
let upstream: Response[];

beforeEach(() => {
  clearAuthCache();
  assign.mockReset();
  refreshes = 0;
  upstream = [];
  (globalThis as { window?: unknown }).window = { location: { pathname: "/merchant/shipments", search: "", href: "", assign } };
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/api/token")) return reply({ access_token: "old" });
    if (url.endsWith("/api/auth/refresh")) { refreshes += 1; return reply({ access_token: "new" }); }
    return upstream.shift() ?? reply({});
  }) as typeof fetch;
});

const platform = () => reply({ error: { code: "PLATFORM_SESSION", message: "Signed in to the platform." } }, 403);

describe("another tab signed in to the platform area", () => {
  it("goes to sign-in for this portal, without renewing", async () => {
    upstream = [platform()];
    expect((await authFetch("http://api/v1/x")).status).toBe(403);
    expect(assign.mock.calls).toEqual([["/login?role=merchant"]]);
    expect(refreshes).toBe(0);
  });

  it("is handled the same by the API client", async () => {
    const client = createApiClient();
    client.defaults.adapter = async (config) => {
      const response = { status: 403, data: { error: { code: "PLATFORM_SESSION" } }, headers: {}, config, statusText: "" };
      throw Object.assign(new Error("refused"), { config, response });
    };
    await expect(client.get("/v1/x")).rejects.toMatchObject({ code: "PLATFORM_SESSION" });
    expect(assign.mock.calls).toEqual([["/login?role=merchant"]]);
  });

  it("leaves other refusals alone", async () => {
    upstream = [reply({ error: { code: "FORBIDDEN" } }, 403)];
    await authFetch("http://api/v1/x");
    expect(assign).not.toHaveBeenCalled();
  });
});

describe("a renewal that cannot be answered just now", () => {
  it.each([
    ["a server fault", () => Promise.resolve(reply({}, 503))],
    ["no network", () => Promise.reject(new TypeError("offline"))],
  ])("keeps the session after %s, and the next request tries again", async (_, renewal) => {
    let answer: () => Promise<Response> = renewal;
    const location = { pathname: "/merchant/shipments", search: "", href: "", assign };
    (globalThis as { window?: unknown }).window = { location };
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      const url = String(input);
      if (url.endsWith("/api/token")) return reply({ access_token: "old" });
      if (url.endsWith("/api/auth/refresh")) return answer();
      return new Headers(init?.headers).get("Authorization") === "Bearer new" ? reply({}) : reply({}, 401);
    }) as typeof fetch;

    expect((await authFetch("http://api/v1/x")).status).toBe(401);
    expect(location.href).toBe("");

    answer = () => Promise.resolve(reply({ access_token: "new" }));
    expect((await authFetch("http://api/v1/x")).status).toBe(200);
  });

  it("still goes to sign-in when the renewal is refused", async () => {
    const location = { pathname: "/merchant/shipments", search: "", href: "", assign };
    (globalThis as { window?: unknown }).window = { location };
    globalThis.fetch = (async (input: RequestInfo | URL) =>
      String(input).endsWith("/api/token") ? reply({ access_token: "old" }) : reply({}, 401)) as typeof fetch;
    await authFetch("http://api/v1/x");
    expect(location.href).toContain("/login?error=expired");
  });
});
