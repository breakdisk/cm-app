import { describe, it, expect, beforeEach } from "@jest/globals";

// Global `jest` (not imported) so next/jest hoists the mock above the module import.
declare const jest: typeof import("@jest/globals")["jest"];
const mockAuthFetch = jest.fn<(url: string, init?: RequestInit) => Promise<Response>>();
jest.mock("@/lib/auth/auth-fetch", () => ({ authFetch: (...a: [string, RequestInit?]) => mockAuthFetch(...a) }));

import { setWebOrdering } from "./vendors";

describe("setWebOrdering", () => {
  beforeEach(() => mockAuthFetch.mockReset());

  it("PUTs exactly { enabled } to the store's web-ordering route", async () => {
    mockAuthFetch.mockResolvedValue(new Response(null, { status: 204 }));
    await setWebOrdering("v1", true);
    const [url, init] = mockAuthFetch.mock.calls[0];
    expect(url).toMatch(/\/v1\/omnideliv\/admin\/vendors\/v1\/web-ordering$/);
    expect(init?.method).toBe("PUT");
    expect(JSON.parse(init?.body as string)).toEqual({ enabled: true });
  });

  it("says why the server refused, in its words", async () => {
    mockAuthFetch.mockResolvedValue(new Response("this store has no coordinates", { status: 409 }));
    await expect(setWebOrdering("v1", true)).rejects.toThrow("this store has no coordinates");
  });

  it("reads a JSON refusal too, and falls back to the status", async () => {
    mockAuthFetch.mockResolvedValue(new Response(JSON.stringify({ error: { message: "not allowed" } }), { status: 403 }));
    await expect(setWebOrdering("v1", false)).rejects.toThrow("not allowed");
    mockAuthFetch.mockResolvedValue(new Response("", { status: 500 }));
    await expect(setWebOrdering("v1", false)).rejects.toThrow("HTTP 500");
  });
});
