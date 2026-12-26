import { beforeAll, beforeEach, describe, expect, it, jest } from "@jest/globals";
import type { CardEntry } from "../card-sales";

type Api = typeof import("../card-sales");

const get = jest.fn<(url: string, config?: unknown) => Promise<{ data: unknown }>>();
let api: Api;

beforeAll(async () => {
  jest.doMock("../client", () => ({ createApiClient: () => ({ get }) }));
  api = await import("../card-sales");
});

beforeEach(() => get.mockReset());

const row = (entry_type: string, amount_cents: number, extra: Partial<CardEntry> = {}): CardEntry => ({
  id: `${entry_type}-${extra.shipment_id ?? "s1"}`,
  entry_type,
  amount_cents,
  currency: "AED",
  shipment_id: "s1",
  awb: "AWB1",
  occurred_at: "2026-12-26T08:00:00Z",
  reason: null,
  commission_bps: null,
  ...extra,
});

describe("cardSalesApi", () => {
  it("asks for one page of the partner's own sales", async () => {
    const body = { balances: [{ currency: "AED", balance_cents: 43650 }], data: [], total: 0 };
    get.mockResolvedValue({ data: body });
    await expect(api.cardSalesApi.mine(2)).resolves.toEqual(body);
    expect(get).toHaveBeenCalledWith("/v1/card-sales/me", { params: { page: 2, per_page: 20 } });
  });

  it("asks for a chosen partner's sales", async () => {
    get.mockResolvedValue({ data: { balances: [], data: [], total: 0 } });
    await api.cardSalesApi.forCarrier("c1", 1);
    expect(get).toHaveBeenCalledWith("/v1/card-sales", { params: { carrier_id: "c1", page: 1, per_page: 20 } });
  });

  it("is null for a server without card sales, and throws anything else", async () => {
    get.mockRejectedValue({ status: 404 });
    await expect(api.cardSalesApi.mine(1)).resolves.toBeNull();
    get.mockRejectedValue({ status: 500, message: "x" });
    await expect(api.cardSalesApi.mine(1)).rejects.toMatchObject({ message: "x" });
  });
});

describe("saleLines", () => {
  it("joins a sale and its commission in minor units", () => {
    const lines = api.saleLines([row("commission", -4850, { commission_bps: 1000 }), row("card_sale", 48500)]);
    expect(lines).toEqual([
      expect.objectContaining({
        kind: "sale", awb: "AWB1", currency: "AED", paid: 48500, commission: 4850, share: 43650, commissionBps: 1000,
      }),
    ]);
  });

  it("gives no share when half of the sale is on another page", () => {
    expect(api.saleLines([row("card_sale", 48500)])[0]).toMatchObject({ paid: 48500, commission: null, share: null });
    expect(api.saleLines([row("commission", -4850)])[0]).toMatchObject({ paid: null, commission: 4850, share: null });
  });

  it("never adds two shipments or two currencies together", () => {
    const lines = api.saleLines([
      row("card_sale", 100),
      row("card_sale", 200, { shipment_id: "s2" }),
      row("commission", -10, { currency: "PHP" }),
    ]);
    expect(lines.map((l) => (l.kind === "sale" ? l.share : 0))).toEqual([null, null, null]);
  });

  it("lists every other entry on its own, with its reason", () => {
    const lines = api.saleLines([
      row("refund", -500, { reason: "Damaged" }),
      row("payout", -1000, { shipment_id: null, awb: null, reason: "Bank transfer" }),
    ]);
    expect(lines).toEqual([
      expect.objectContaining({ kind: "other", type: "refund", amount: -500, reason: "Damaged", awb: "AWB1" }),
      expect.objectContaining({ kind: "other", type: "payout", amount: -1000, reason: "Bank transfer", awb: null }),
    ]);
  });
});
