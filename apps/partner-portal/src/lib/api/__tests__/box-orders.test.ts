import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";

type Api = typeof import("../box-orders");

const get = jest.fn<(url: string, config?: unknown) => Promise<{ data: unknown }>>();
const post = jest.fn<(url: string, body?: unknown) => Promise<{ data: unknown }>>();
let api: Api["boxOrdersApi"];
let paymentLabel: Api["paymentLabel"];

beforeAll(async () => {
  jest.doMock("../client", () => ({ createApiClient: () => ({ get, post }) }));
  ({ boxOrdersApi: api, paymentLabel } = await import("../box-orders"));
});

beforeEach(() => { get.mockReset(); post.mockReset(); });

describe("boxOrdersApi", () => {
  it("sends only the filters that are set", async () => {
    get.mockResolvedValue({ data: { data: [], total: 0 } });
    await api.list({ phone: " 050 ", state: "", limit: 20, offset: 40 });
    expect(get).toHaveBeenCalledWith("/v1/box-orders", { params: { phone: "050", limit: 20, offset: 40 } });
  });

  it("is null for a server without box orders, and throws anything else", async () => {
    get.mockRejectedValue({ status: 404 });
    await expect(api.list({ limit: 20, offset: 0 })).resolves.toBeNull();
    get.mockRejectedValue({ status: 500, message: "x" });
    await expect(api.list({ limit: 20, offset: 0 })).rejects.toMatchObject({ message: "x" });
  });

  it("asks for offers with the country and city only", async () => {
    post.mockResolvedValue({ data: {} });
    await expect(api.packingOffers({ country_code: "ae", city: " Dubai " })).resolves.toEqual([]);
    expect(post).toHaveBeenCalledWith("/v1/box-orders/packing-offers", { address: { country_code: "AE", city: "Dubai" } });
  });

  it("reads a created order, wrapped or not", async () => {
    post.mockResolvedValue({ data: { data: { id: "o1", boxes: [] } } });
    await expect(api.create({} as never)).resolves.toMatchObject({ id: "o1" });
    post.mockResolvedValue({ data: { id: "o2", boxes: [] } });
    await expect(api.create({} as never)).resolves.toMatchObject({ id: "o2" });
  });

  it("uses the action routes", async () => {
    post.mockResolvedValue({ data: {} });
    await api.price("o1", {} as never);
    await api.ready("o1", {} as never);
    await api.cancel("o1");
    await api.close("o1");
    expect(post.mock.calls.map((c) => c[0])).toEqual([
      "/v1/box-orders/o1/ready/price", "/v1/box-orders/o1/ready",
      "/v1/box-orders/o1/cancel", "/v1/box-orders/o1/close",
    ]);
  });
});

describe("paymentLabel", () => {
  const of = (method: string, status: string) =>
    paymentLabel({ method, status, amount_cents: 48500, pay_until: null } as never);

  it("says how a box order is paid", () => {
    expect(of("cash", "due")).toBe("Cash");
    expect(of("card", "waiting")).toBe("Waiting for card payment");
    expect(of("card", "paid")).toBe("Paid by card");
    expect(of("card", "not_paid")).toBe("Not paid");
    expect(of("card", "refunded")).toBe("Refunded");
  });

  it("says nothing for an older server or a word it does not know", () => {
    expect(paymentLabel(undefined)).toBeNull();
    expect(paymentLabel(null)).toBeNull();
    expect(of("card", "zzz")).toBeNull();
  });
});
