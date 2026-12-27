import { describe, expect, it, jest } from "@jest/globals";
import { NextRequest } from "next/server";
import { POST } from "./route";

describe("renewing the session", () => {
  it("keeps the new tokens identity sends", async () => {
    globalThis.fetch = jest.fn(async () => new Response(JSON.stringify({
      data: { access_token: "at2", refresh_token: "rt2", expires_in: 900, token_type: "Bearer" },
    }))) as unknown as typeof fetch;
    const res = await POST(new NextRequest("http://localhost/api/auth/refresh", { method: "POST", headers: { cookie: "__los_rt=rt" } }));
    expect(await res.json()).toMatchObject({ access_token: "at2" });
    expect(res.cookies.get("__los_at")?.value).toBe("at2");
    expect(res.cookies.get("__los_rt")?.value).toBe("rt2");
  });
});
