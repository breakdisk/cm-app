import { describe, expect, it, jest } from "@jest/globals";
import { authFetch, onRestricted } from "./auth-fetch";
import { createApiClient } from "@/lib/api/client";

const refusal = { error: { code: "COMPANY_RESTRICTED", message: "No new orders." } };

describe("a refusal of a restricted company", () => {
  it("is reported, and the request keeps the gateway's sentence", async () => {
    (globalThis as { window?: unknown }).window = { location: { pathname: "/merchant/shipments" } };
    globalThis.fetch = (async (input: RequestInfo | URL) =>
      String(input).endsWith("/api/token")
        ? new Response(JSON.stringify({ access_token: "t" }))
        : new Response(JSON.stringify(refusal), { status: 403 })) as typeof fetch;
    const heard = jest.fn();
    const off = onRestricted(heard);

    const res = await authFetch("http://api/v1/shipments", { method: "POST" });
    expect(await res.json()).toEqual(refusal);

    const client = createApiClient();
    client.defaults.adapter = async (config) => {
      const response = { status: 403, data: refusal, headers: {}, config, statusText: "" };
      throw Object.assign(new Error("refused"), { config, response });
    };
    await expect(client.post("/v1/shipments")).rejects.toMatchObject({ message: "No new orders." });

    expect(heard).toHaveBeenCalledTimes(2);
    off();
  });
});
