import { describe, expect, it, jest } from "@jest/globals";

const get = jest.fn<(url: string, config: { params: { limit: number; offset: number } }) => Promise<{ data: unknown }>>();

describe("listAllCarriers", () => {
  it("reads past the first hundred partners until a short page", async () => {
    jest.doMock("./client", () => ({ createApiClient: () => ({ get }) }));
    const { createCarriersApi } = await import("./carriers");
    get.mockImplementation(async (_url, { params }) => ({
      data: {
        carriers: Array.from({ length: Math.max(0, Math.min(params.limit, 230 - params.offset)) }, (_, i) => ({
          id: `c${params.offset + i}`,
        })),
      },
    }));

    const all = await createCarriersApi().listAllCarriers();

    expect(all).toHaveLength(230);
    expect(all[229].id).toBe("c229");
    expect(get.mock.calls.map((c) => c[1].params)).toEqual([
      { limit: 100, offset: 0 }, { limit: 100, offset: 100 }, { limit: 100, offset: 200 },
    ]);
  });
});
