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
});
