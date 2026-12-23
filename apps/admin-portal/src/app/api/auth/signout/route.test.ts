import { afterEach, beforeEach, describe, expect, it, jest } from "@jest/globals";
import { NextRequest } from "next/server";
import { POST } from "./route";

const request = (cookie?: string) =>
  new NextRequest("http://localhost/api/auth/signout", {
    method:  "POST",
    headers: cookie ? { cookie } : {},
  });

function expectCookiesCleared(res: Awaited<ReturnType<typeof POST>>) {
  expect(res.status).toBe(200);
  for (const name of ["__session", "__los_at", "__los_rt"]) {
    const cookie = res.cookies.get(name);
    expect(cookie).toMatchObject({ value: "", maxAge: 0, path: "/" });
  }
  expect(res.headers.get("set-cookie")).toContain("Max-Age=0");
}

describe("POST /api/auth/signout", () => {
  let fetchMock: jest.SpiedFunction<typeof fetch>;
  let warn: jest.SpiedFunction<typeof console.warn>;

  beforeEach(() => {
    fetchMock = jest
      .spyOn(global, "fetch")
      .mockResolvedValue(new Response(null, { status: 204 }));
    warn = jest.spyOn(console, "warn").mockImplementation(() => {});
  });

  afterEach(() => {
    jest.restoreAllMocks();
  });

  it("ends the sign-in on the server and expires every sign-in cookie", async () => {
    const res = await POST(request("__los_rt=refresh-abc"));

    expect(fetchMock).toHaveBeenCalledTimes(1);
    const [url, init] = fetchMock.mock.calls[0];
    expect(String(url)).toMatch(/\/v1\/auth\/logout$/);
    expect(init).toMatchObject({
      method:  "POST",
      headers: { "Content-Type": "application/json" },
      body:    JSON.stringify({ refresh_token: "refresh-abc" }),
    });
    expect(init?.signal).toBeInstanceOf(AbortSignal);
    expect(warn).not.toHaveBeenCalled();
    expectCookiesCleared(res);
  });

  it.each([404, 503])("still clears the cookies when the server answers %i", async (status) => {
    fetchMock.mockResolvedValue(new Response(null, { status }));

    const res = await POST(request("__los_rt=refresh-abc"));

    expectCookiesCleared(res);
    expect(warn).toHaveBeenCalledWith(expect.any(String), status);
    expect(JSON.stringify(warn.mock.calls)).not.toContain("refresh-abc");
  });

  it("still clears the cookies when the server cannot be reached", async () => {
    fetchMock.mockRejectedValue(new DOMException("timed out", "TimeoutError"));

    const res = await POST(request("__los_rt=refresh-abc"));

    expectCookiesCleared(res);
    expect(warn).toHaveBeenCalledWith(expect.any(String), "TimeoutError");
    expect(JSON.stringify(warn.mock.calls)).not.toContain("refresh-abc");
  });

  it("calls nothing when there is no refresh cookie", async () => {
    const res = await POST(request());

    expect(fetchMock).not.toHaveBeenCalled();
    expectCookiesCleared(res);
  });
});
