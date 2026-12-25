import { describe, expect, it } from "@jest/globals";
import { buildDefaultRates } from "@/lib/data/balikbayan-defaults";
import { boxCurrencyWarning } from "./box-currency";
import { exportBoxRatesCsv, parseBoxRatesCsv, tidyForSave, type BoxRates } from "./box-rates-csv";

function card(): BoxRates {
  const { carrier_id: _c, updated_at: _u, ...rest } = buildDefaultRates("c1");
  return JSON.parse(JSON.stringify(rest)) as BoxRates;
}

const packing = { currency: "AED", box_prices: { jumbo: 25, small: 10.5 }, delivery_fee: 15, taken_off_shipping: true };

describe("packing on the box card", () => {
  it("is always sent, null when not sold", () => {
    expect(tidyForSave(card())).toHaveProperty("packing", null);
    expect(tidyForSave({ ...card(), packing }).packing).toEqual(packing);
  });

  it("drops a box price of 0", () => {
    const saved = tidyForSave({ ...card(), packing: { ...packing, box_prices: { jumbo: 25, small: 0 } } });
    expect(saved.packing?.box_prices).toEqual({ jumbo: 25 });
  });

  it("goes to CSV and back", () => {
    const r = parseBoxRatesCsv(exportBoxRatesCsv({ ...card(), packing }), null);
    expect(r.ok && r.rates.packing).toEqual(packing);
  });

  it("is left out of the CSV when not sold", () => {
    expect(exportBoxRatesCsv(tidyForSave(card()))).not.toContain("=== PACKING ===");
  });

  it("keeps the saved packing when the file has none", () => {
    const r = parseBoxRatesCsv(exportBoxRatesCsv(card()), { ...card(), packing });
    expect(r.ok && r.rates.packing).toEqual(packing);
    expect(r.ok && r.summary).toContain("Packing: not in file, kept");
  });

  it("names a bad row", () => {
    const text = exportBoxRatesCsv({ ...card(), packing }).replace("AED,15,yes", "AED,15,maybe");
    const r = parseBoxRatesCsv(text, null);
    expect(r.ok).toBe(false);
  });

  it("warns when packing is in another currency", () => {
    const own: BoxRates = {
      ...card(), sea_cargo: [], air_cargo_zones: [], ph_delivery_zones: [], packing: { ...packing, currency: "USD" },
    };
    expect(boxCurrencyWarning(own, "AED")).toContain("cannot order packing");
  });

  const refunding = { ...packing, taken_off_shipping: false, refunds: { jumbo: 10 } };

  it("sends refunds only while that choice stands, for sold sizes", () => {
    const sent = (p: BoxRates["packing"]) => tidyForSave({ ...card(), packing: p }).packing;
    expect(sent(refunding)?.refunds).toEqual({ jumbo: 10 });
    expect(sent({ ...refunding, refund_chosen: true })).not.toHaveProperty("refund_chosen");
    expect(sent({ ...refunding, refund_chosen: false })).not.toHaveProperty("refunds");
    expect(sent({ ...refunding, taken_off_shipping: true })).not.toHaveProperty("refunds");
    expect(sent({ ...refunding, refunds: { jumbo: 0, xl: 5 } })).not.toHaveProperty("refunds");
  });

  it("takes refunds to CSV and back", () => {
    const r = parseBoxRatesCsv(exportBoxRatesCsv({ ...card(), packing: refunding }), null);
    expect(r.ok && r.rates.packing).toEqual(refunding);
  });

  it("loads a file without refund columns and keeps the saved refunds", () => {
    const old = exportBoxRatesCsv(card()) +
      "\r\n=== PACKING ===\r\ncurrency,delivery_fee,taken_off_shipping," +
      card().box_sizes.map((x) => x.id).join(",") + "\r\nAED,15,no," +
      card().box_sizes.map((x) => (x.id === "jumbo" ? "25" : "")).join(",") + "\r\n";
    const fresh = parseBoxRatesCsv(old, null);
    expect(fresh.ok && fresh.rates.packing).not.toHaveProperty("refunds");
    const kept = parseBoxRatesCsv(old, { ...card(), packing: refunding });
    expect(kept.ok && kept.rates.packing?.refunds).toEqual({ jumbo: 10 });
  });

  it.each([
    ["more than the box price", { ...refunding, refunds: { jumbo: 26 } }],
    ["for a size that is not sold", { ...refunding, refunds: { xl: 1 } }],
    ["below zero", { ...refunding, refunds: { jumbo: -1 } }],
    ["with taken off", { ...refunding, taken_off_shipping: true }],
  ])("refuses a refund %s", (_name, bad) => {
    expect(parseBoxRatesCsv(exportBoxRatesCsv({ ...card(), packing: bad }), null).ok).toBe(false);
  });
});
