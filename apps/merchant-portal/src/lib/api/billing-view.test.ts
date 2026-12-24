import { describe, it, expect } from "@jest/globals";

declare const jest: typeof import("@jest/globals").jest;

const get = jest.fn<(url: string) => Promise<{ data: unknown }>>();
jest.mock("./client", () => ({ createApiClient: () => ({ get: (url: string) => get(url) }) }));

import { billingApi } from "./billing";
import { canUseInvoiceActions, loadBilling, tokenClaims } from "./billing-view";

const token = (claims: object) => `h.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.s`;

describe("tokenClaims", () => {
  it("reads permissions and tenant from the access token", () =>
    expect(tokenClaims(token({ tenant_id: "t1", permissions: ["billing:view_own"] })))
      .toEqual({ tenantId: "t1", permissions: ["billing:view_own"] }));
  it("is empty for no token or a broken one", () => {
    expect(tokenClaims(null).permissions).toEqual([]);
    expect(tokenClaims("junk").permissions).toEqual([]);
  });
});

describe("canUseInvoiceActions", () => {
  it("view-own may not resend or download", () =>
    expect(canUseInvoiceActions(["billing:view_own"])).toBe(false));
  it("payments:read and the platform wildcard may", () => {
    expect(canUseInvoiceActions(["payments:read"])).toBe(true);
    expect(canUseInvoiceActions(["*"])).toBe(true);
  });
});

describe("loadBilling", () => {
  const refused = () => Promise.reject({ message: "Permission denied", status: 403 });
  const api = {
    listInvoices: () => Promise.resolve({ data: [{ id: "i1" }] }),
    getWallet: () => Promise.resolve({ tenant_id: "t1", balance_php: 5 }),
    getCodBalance: (id: string) => Promise.resolve({ merchant_id: id }),
    listCodRemittances: () => Promise.resolve({ data: [{ id: "r1" }] }),
  };

  it("keeps the rest when one call is refused", async () => {
    const out = await loadBilling({ ...api, getWallet: refused } as never, "t1");
    expect(out.invoices).toHaveLength(1);
    expect(out.wallet).toBeNull();
    expect(out.codBalance).toEqual({ merchant_id: "t1" });
    expect(out.remittances).toHaveLength(1);
    expect(out.error).toBe("Permission denied");
  });

  it("has no error when all answer", async () =>
    expect((await loadBilling(api as never, null)).error).toBeNull());
});

describe("billingApi shapes", () => {
  it("maps a remittance batch from cents to what the table shows", async () => {
    get.mockResolvedValue({ data: { total: 1, data: [{
      id: "r1", merchant_id: "t1", net_cents: 12345, cod_count: 2, status: "paid",
      created_at: "2026-12-01T00:00:00Z", paid_at: "2026-12-02T00:00:00Z",
    }] } });
    const { data } = await billingApi.listCodRemittances({ merchant_id: "t1" }, "");
    expect(data[0]).toMatchObject({ amount_php: 123.45, shipment_count: 2, status: "completed" });
  });

  it("maps an invoice's lines from the stored shape", async () => {
    get.mockResolvedValue({ data: { data: { line_items: [{
      description: "Base freight", quantity: 3,
      unit_price: { amount: 8500, currency: "PHP" }, discount: { amount: 500, currency: "PHP" },
    }] } } });
    expect(await billingApi.getInvoiceLines("i1", "")).toEqual([
      { description: "Base freight", quantity: 3, unit_price_php: 85, total_php: 250 },
    ]);
  });
});
