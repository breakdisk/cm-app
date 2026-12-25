import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";

type Api = typeof import("../balikbayan-rates");

const get = jest.fn<(url: string) => Promise<{ data: unknown }>>();
let api: Api["balikbayanRatesApi"];

// doMock + a late import, as in marketplace.test.ts.
beforeAll(async () => {
  jest.doMock("../client", () => ({ createApiClient: () => ({ get }) }));
  ({ balikbayanRatesApi: api } = await import("../balikbayan-rates"));
});

beforeEach(() => get.mockReset());

describe("balikbayanRatesApi.get", () => {
  it("is null only when nothing is saved", async () => {
    get.mockRejectedValue({ status: 404 });
    await expect(api.get("c1")).resolves.toBeNull();
  });

  it.each([[undefined], [403], [500]])("throws for status %s", async (status) => {
    get.mockRejectedValue({ status, message: "x" });
    await expect(api.get("c1")).rejects.toMatchObject({ message: "x" });
  });
});
