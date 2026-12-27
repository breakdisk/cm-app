import { beforeEach, describe, expect, it, jest } from "@jest/globals";
import { authFetch, clearAuthCache, onRestricted, renewalUnavailable } from "./auth-fetch";
import { createApiClient } from "@/lib/api/client";

const reply = (body: unknown, status = 200) => new Response(JSON.stringify(body), { status });
const underReview = () => reply({ error: { code: "COMPANY_UNDER_REVIEW", message: "This company is not approved yet." } }, 403);

const assign = jest.fn<(url: string) => void>();
let refreshes: number;
let upstream: Response[];

beforeEach(() => {
  clearAuthCache();
  assign.mockReset();
  refreshes = 0;
  upstream = [];
  (globalThis as { window?: unknown }).window = { location: { pathname: "/admin/drivers", assign } };
  globalThis.fetch = (async (input: RequestInfo | URL) => {
    const url = String(input);
    if (url.endsWith("/api/token")) return reply({ access_token: "old" });
    if (url.endsWith("/api/auth/refresh")) { refreshes += 1; return reply({ access_token: "new" }); }
    return upstream.shift() ?? underReview();
  }) as typeof fetch;
});

describe("a company that is not approved", () => {
  it("renews the session once, and carries on if that was enough", async () => {
    upstream = [underReview(), reply({ data: 1 })];
    const res = await authFetch("http://api/v1/drivers");
    expect(res.status).toBe(200);
    expect(refreshes).toBe(1);
    expect(assign).not.toHaveBeenCalled();
  });

  it("goes to the application page if it is still under review, without a loop", async () => {
    const res = await authFetch("http://api/v1/drivers");
    expect(res.status).toBe(403);
    expect(refreshes).toBe(1);
    expect(assign.mock.calls).toEqual([["/setup?role=admin"]]);
  });

  it("leaves other refusals alone", async () => {
    upstream = [reply({ error: { code: "FORBIDDEN" } }, 403)];
    expect((await authFetch("http://api/v1/drivers")).status).toBe(403);
    expect(refreshes).toBe(0);
    expect(assign).not.toHaveBeenCalled();
  });

  it("is handled the same by the API client", async () => {
    let asked = 0;
    const client = createApiClient();
    client.defaults.adapter = async (config) => {
      asked += 1;
      const response = { status: 403, data: { error: { code: "COMPANY_UNDER_REVIEW" } }, headers: {}, config, statusText: "" };
      throw Object.assign(new Error("refused"), { config, response });
    };
    await expect(client.get("/v1/shipments")).rejects.toMatchObject({ code: "COMPANY_UNDER_REVIEW" });
    expect(asked).toBe(2);
    expect(refreshes).toBe(1);
    expect(assign.mock.calls).toEqual([["/setup?role=admin"]]);
  });

  /** Refuses the old token; the second request's refusal arrives after the renewal. */
  function slowSecondRefusal() {
    let release = () => {};
    const renewed = new Promise<void>((done) => { release = done; });
    let asked = 0;
    return {
      release: () => release(),
      async refuses(authorization: string) {
        if (authorization !== "Bearer old") return false;
        asked += 1;
        if (asked === 2) await renewed;
        return true;
      },
    };
  }

  it("does not renew again for a request sent before the last renewal", async () => {
    const slow = slowSecondRefusal();
    const plain = globalThis.fetch;
    globalThis.fetch = (async (input: RequestInfo | URL, init?: RequestInit) => {
      if (!String(input).startsWith("http://api/")) return plain(input, init);
      return (await slow.refuses(new Headers(init?.headers).get("Authorization") ?? "")) ? underReview() : reply({});
    }) as typeof fetch;
    const first = authFetch("http://api/v1/a");
    const second = authFetch("http://api/v1/b");
    // Either may be the one held back.
    await Promise.race([first, second]);
    slow.release();
    expect((await first).status).toBe(200);
    expect((await second).status).toBe(200);
    expect(refreshes).toBe(1);
  });

  it("the API client does not renew again either", async () => {
    const slow = slowSecondRefusal();
    const client = createApiClient();
    client.defaults.adapter = async (config) => {
      const response = { status: 200, data: {}, headers: {}, config, statusText: "" };
      if (await slow.refuses(String(config.headers.Authorization))) {
        response.status = 403;
        response.data = { error: { code: "COMPANY_UNDER_REVIEW" } };
        throw Object.assign(new Error("refused"), { config, response });
      }
      return response;
    };
    const first = client.get("/v1/a");
    const second = client.get("/v1/b");
    await Promise.race([first, second]);
    slow.release();
    await Promise.all([first, second]);
    expect(refreshes).toBe(1);
  });
});

describe("a restricted company", () => {
  const restricted = () => reply({ error: { code: "COMPANY_RESTRICTED", message: "No new orders." } }, 403);

  it("is reported to whoever asked, without renewing", async () => {
    const heard = jest.fn();
    const off = onRestricted(heard);
    upstream = [restricted()];
    expect((await authFetch("http://api/v1/drivers")).status).toBe(403);
    const client = createApiClient();
    client.defaults.adapter = async (config) => {
      const response = { status: 403, data: { error: { code: "COMPANY_RESTRICTED" } }, headers: {}, config, statusText: "" };
      throw Object.assign(new Error("refused"), { config, response });
    };
    await expect(client.post("/v1/drivers")).rejects.toMatchObject({ code: "COMPANY_RESTRICTED" });
    expect(heard).toHaveBeenCalledTimes(2);
    off();
    upstream = [restricted()];
    await authFetch("http://api/v1/drivers");
    expect(heard).toHaveBeenCalledTimes(2);
    expect(refreshes).toBe(0);
  });
});

describe("a renewal that cannot be answered just now", () => {
  it("does not send the person to sign-in", async () => {
    let renewal = 503;
    globalThis.fetch = (async (input: RequestInfo | URL) => {
      const url = String(input);
      if (url.endsWith("/api/token")) return reply({ access_token: "old" });
      if (url.endsWith("/api/auth/refresh")) return reply({}, renewal);
      return reply({}, 401);
    }) as typeof fetch;
    const location = (globalThis as unknown as { window: { location: { href?: string; search?: string } } }).window.location;
    location.search = "";

    await authFetch("http://api/v1/drivers");
    expect(location.href).toBeUndefined();
    expect(renewalUnavailable()).toBe(true);

    clearAuthCache();
    renewal = 401;
    await authFetch("http://api/v1/drivers");
    expect(location.href).toContain("/login?error=expired");
    expect(renewalUnavailable()).toBe(false);
  });
});

describe("a sign-in that has ended", () => {
  async function endedAt(pathname: string) {
    const location = { pathname, search: "?tab=1", href: "" };
    (globalThis as { window?: unknown }).window = { location };
    globalThis.fetch = (async (input: RequestInfo | URL) =>
      String(input).endsWith("/api/token") ? reply({ access_token: "old" }) : reply({}, 401)) as typeof fetch;
    await authFetch("http://api/v1/x");
    return location.href;
  }

  it.each(["/admin/platform", "/admin/platform/people"])("does not return to %s", async (path) => {
    expect(await endedAt(path)).toBe("/login?error=expired&role=admin");
  });

  it("returns to a company page", async () => {
    expect(await endedAt("/admin/platforms")).toBe("/login?error=expired&returnTo=%2Fadmin%2Fplatforms%3Ftab%3D1");
  });
});
