import { expect, test } from "@jest/globals";
import { boxCurrencyWarning, otherCurrencyParts } from "./box-currency";

type Rates = Parameters<typeof otherCurrencyParts>[0];

const rates = (sea = "AED", air = "AED", fixed = "AED", delivery = "AED", fee = 10): Rates => ({
  sea_cargo: [{ origin: "UAE", transit_days: "20", currency: sea, prices: {} }],
  air_cargo_zones: [{
    zone_name: "Gulf", origins: "UAE", currency: air, rate_per_kg_usd: 1,
    distance_surcharge_per_km: 0, transit_days: "7",
  }],
  air_cargo_fixed: {
    currency: fixed, awb_fee_usd: fee, fuel_surcharge_pct: 5, thc_usd: 0,
    customs_clearance_usd: 0, min_weight_kg: 1, volumetric_divisor: 6000,
  },
  ph_delivery_zones: [{ zone_code: "1", zone_name: "Metro", coverage: "", prices: {}, transit_days: "2" }],
  ph_delivery_currency: delivery,
});

test("nothing to say when everything is in the company currency", () => {
  expect(otherCurrencyParts(rates(), "AED")).toEqual([]);
  expect(boxCurrencyWarning(rates(), "AED")).toBeNull();
});

test("names the part that differs", () => {
  expect(otherCurrencyParts(rates("USD"), "AED")).toEqual(["sea freight"]);
  expect(otherCurrencyParts(rates("AED", "USD"), "AED")).toEqual(["air freight"]);
  expect(otherCurrencyParts(rates("AED", "AED", "USD"), "AED")).toEqual(["air freight"]);
  expect(otherCurrencyParts(rates("AED", "AED", "AED", "PHP"), "AED")).toEqual(["Philippine delivery"]);
  expect(boxCurrencyWarning(rates("USD", "AED", "AED", "PHP"), "AED")).toBe(
    "Customers cannot book until sea freight and Philippine delivery are priced in AED, your company's currency.",
  );
});

test("billing is in PHP unless the company is in AED", () => {
  expect(otherCurrencyParts(rates("PHP", "PHP", "PHP", "PHP"), "USD")).toEqual([]);
});

test("delivery without a currency is PHP", () => {
  const card = { ...rates(), ph_delivery_currency: undefined as unknown as string };
  expect(otherCurrencyParts(card, "AED")).toEqual(["Philippine delivery"]);
});

test("unused parts do not matter", () => {
  expect(otherCurrencyParts(rates("AED", "AED", "USD", "AED", 0), "AED")).toEqual([]);
  const none = { ...rates("AED", "AED", "USD", "PHP"), air_cargo_zones: [], ph_delivery_zones: [] };
  expect(otherCurrencyParts(none, "AED")).toEqual([]);
});
