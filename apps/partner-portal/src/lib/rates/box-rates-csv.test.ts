import { describe, expect, it } from "@jest/globals";
import { buildDefaultRates } from "@/lib/data/balikbayan-defaults";
import { exportBoxRatesCsv, parseBoxRatesCsv, tidyForSave, type BoxRates, type BoxSectionKey } from "./box-rates-csv";

function defaults(): BoxRates {
  const { carrier_id: _c, updated_at: _u, ...rest } = buildDefaultRates("c1");
  return JSON.parse(JSON.stringify(rest)) as BoxRates;
}

function small(): BoxRates {
  return {
    box_sizes: [
      { id: "jumbo", name: "Jumbo", dimensions: "61x61x61 cm", max_weight_kg: 30, sort_order: 1 },
      { id: "small", name: "Small", dimensions: "41x30x30 cm", max_weight_kg: 15, sort_order: 2 },
    ],
    sea_cargo: [{ origin: "Dubai", currency: "AED", transit_days: "18-28", prices: { jumbo: 460, small: 213 } }],
    air_cargo_zones: [{ zone_name: "Asia", origins: "Hong Kong", currency: "USD", rate_per_kg_usd: 5.5, distance_surcharge_per_km: 0.018, transit_days: "2-5" }],
    air_cargo_fixed: { currency: "USD", awb_fee_usd: 25, fuel_surcharge_pct: 0.18, thc_usd: 15, customs_clearance_usd: 20, min_weight_kg: 5, volumetric_divisor: 5000 },
    ph_delivery_zones: [{ zone_code: "Z1", zone_name: "Manila", coverage: "NCR", transit_days: "1-2 days", prices: { jumbo: 1000, small: 450 } }],
    ph_delivery_currency: "PHP",
    province_zone_map: [{ province: "Makati", zone_code: "Z1" }],
    volumetric_groups: [{ group: "Manila", currency: "USD", divisor: 5000, base_rate_usd: 12, rate_per_cbm_usd: 85, min_charge_usd: 12, surcharge_pct: 0 }],
    bundles: [{ id: "b1", name: "Starter", description: "Two boxes", items: [{ size_id: "jumbo", quantity: 1 }, { size_id: "small", quantity: 2 }], currency: "USD", price_usd: 1250.5, valid_for: "sea", notes: "" }],
    addons: [{ id: "a1", name: "Insurance", category: "insurance", currency: "USD", rate: 0.015, rate_type: "percent", min_charge: 15, description: "All risk" }],
  };
}

function roundTrip(rates: BoxRates, saved: BoxRates | null = null): BoxRates {
  const r = parseBoxRatesCsv(exportBoxRatesCsv(rates), saved);
  if (r.ok === false) throw new Error(JSON.stringify(r.problems));
  return r.rates;
}

/** Line number (1-based) of the first line containing `needle`. */
function lineOf(text: string, needle: string): number {
  const i = text.split("\r\n").findIndex((l) => l.includes(needle));
  if (i < 0) throw new Error(`no line with ${needle}`);
  return i + 1;
}

function broken(from: string, to: string, saved: BoxRates | null = small()) {
  const good = exportBoxRatesCsv(small());
  expect(good).toContain(from);
  const text = good.replace(from, to);
  const before = JSON.stringify(saved);
  const r = parseBoxRatesCsv(text, saved);
  expect(JSON.stringify(saved)).toBe(before);
  if (r.ok === true) throw new Error("expected problems");
  return { text, problems: r.problems };
}

describe("box rates CSV round trip", () => {
  it("gives back the default card exactly", () => {
    expect(roundTrip(defaults())).toEqual(defaults());
  });

  it("keeps commas, quotes, line breaks, semicolons and non-ASCII letters", () => {
    const r = small();
    r.sea_cargo[0].origin = 'Parañaque, "North"\nsecond line; 東京';
    r.ph_delivery_zones[0].coverage = "=== not a section ===";
    r.bundles[0].notes = "  spaced  ";
    r.addons[0].description = "a,b;c\r\nd";
    expect(roundTrip(r)).toEqual(r);
  });

  it("keeps blank prices blank", () => {
    const r = small();
    r.sea_cargo[0].prices = { small: 213 };
    r.ph_delivery_zones[0].prices = { jumbo: 0 };
    expect(roundTrip(r)).toEqual(r);
  });

  it("can write one section, which keeps the rest", () => {
    const saved = small();
    const changed = small();
    changed.sea_cargo[0].prices.jumbo = 500;
    const only: BoxSectionKey[] = ["sea_cargo"];
    const r = parseBoxRatesCsv(exportBoxRatesCsv(changed, only), saved);
    expect(r.ok && r.rates).toEqual(changed);
  });
});

describe("box rates CSV reading", () => {
  it("reads a BOM, LF line ends and trailing commas after section lines", () => {
    const text = "\uFEFF" + exportBoxRatesCsv(small()).replace(/^\uFEFF/, "").replace(/(=== [A-Z -]+ ===)/g, "$1,,,,,").replace(/\r\n/g, "\n");
    const r = parseBoxRatesCsv(text, null);
    expect(r.ok && r.rates).toEqual(small());
  });

  it("reads a semicolon file", () => {
    const text = "=== BOX SIZES ===;;\r\nid;name;dimensions;max_weight_kg;sort_order\r\njumbo;Jumbo;;30;1\r\n=== SEA CARGO RATES ===\r\norigin;currency;transit_days;jumbo\r\nDubai;aed;18-28;1,250.50\r\n";
    const r = parseBoxRatesCsv(text, null);
    expect(r.ok && r.rates.sea_cargo[0]).toEqual({ origin: "Dubai", currency: "AED", transit_days: "18-28", prices: { jumbo: 1250.5 } });
  });

  it("accepts a quoted number with a thousands comma", () => {
    const text = exportBoxRatesCsv(small()).replace(",460,", ',"1,250.50",');
    const r = parseBoxRatesCsv(text, null);
    expect(r.ok && r.rates.sea_cargo[0].prices.jumbo).toBe(1250.5);
  });

  it("does not guess at 12,500 in a semicolon file", () => {
    const text = "=== BOX SIZES ===\r\nid;name;dimensions;max_weight_kg;sort_order\r\njumbo;Jumbo;;30;1\r\n=== SEA CARGO RATES ===\r\norigin;currency;transit_days;jumbo\r\nDubai;AED;;12,500\r\n";
    const r = parseBoxRatesCsv(text, null);
    expect(r.ok === false && r.problems[0].line).toBe(6);
  });

  it.each([
    ["12abc"], ["-5"], ['"12,5"'], ["0"], ["1e3"], ["99999999"],
  ])("refuses the sea price %s on its line", (bad) => {
    const { text, problems } = broken(",460,", `,${bad},`);
    expect(problems).toHaveLength(1);
    expect(problems[0].line).toBe(lineOf(text, "Dubai"));
  });

  it("reports an unknown section", () => {
    const { text, problems } = broken("=== ADD-ONS ===", "=== EXTRAS ===");
    expect(problems[0].line).toBe(lineOf(text, "EXTRAS"));
  });

  it("reports an unknown column and a missing column on the header line", () => {
    const unknown = broken("province,zone_code", "province,zone_code,colour");
    expect(unknown.problems[0]).toMatchObject({ line: lineOf(unknown.text, "colour") });
    expect(unknown.problems[0].message).toMatch(/colour/);
    const missing = broken("province,zone_code", "province");
    const header = missing.text.split("\r\n").indexOf("province") + 1;
    expect(missing.problems[0].line).toBe(header);
    expect(missing.problems[0].message).toMatch(/zone_code/);
  });

  it("reports a duplicate box size", () => {
    const { text, problems } = broken("small,Small,", "jumbo,Small,");
    expect(problems.some((p) => p.line === lineOf(text, "jumbo,Small,") && /twice/.test(p.message))).toBe(true);
  });

  it("reports a duplicate origin", () => {
    const row = "Dubai,AED,18-28,460,213";
    const { text, problems } = broken(row, `${row}\r\n${row}`);
    expect(problems).toEqual([{ line: lineOf(text, row) + 1, message: expect.stringMatching(/twice/) }]);
  });

  it("reports an unknown zone code in the province map", () => {
    const { text, problems } = broken("Makati,Z1", "Makati,Z9");
    expect(problems).toEqual([{ line: lineOf(text, "Makati,Z9"), message: expect.stringMatching(/Z9/) }]);
  });

  it("reports a bundle item with no such box", () => {
    const { text, problems } = broken("jumbo×1", "giant×1");
    expect(problems[0].line).toBe(lineOf(text, "giant"));
  });

  it("reports a fraction above 1 and a zero air rate", () => {
    expect(broken("25,0.18,", "25,18,").problems).toHaveLength(1);
    expect(broken(",5.5,0.018,", ",0,0.018,").problems).toHaveLength(1);
  });

  it("refuses a file with no sections", () => {
    const r = parseBoxRatesCsv("hello,world\r\n", null);
    expect(r.ok === false && r.problems[0].line).toBe(1);
  });
});

describe("a missing section", () => {
  const onlySizesAndSea = () => exportBoxRatesCsv(small(), ["box_sizes", "sea_cargo"]);

  it("keeps the saved value", () => {
    const r = parseBoxRatesCsv(onlySizesAndSea(), small());
    expect(r.ok && r.rates).toEqual(small());
    expect(r.ok && r.summary.join("\n")).toMatch(/Add-ons: not in file, kept/);
  });

  it("is empty when nothing was saved", () => {
    const r = parseBoxRatesCsv(onlySizesAndSea(), null);
    if (r.ok === false) throw new Error(JSON.stringify(r.problems));
    expect(r.rates.air_cargo_zones).toEqual([]);
    expect(r.rates.ph_delivery_zones).toEqual([]);
    expect(r.rates.province_zone_map).toEqual([]);
    expect(r.rates.volumetric_groups).toEqual([]);
    expect(r.rates.bundles).toEqual([]);
    expect(r.rates.addons).toEqual([]);
    expect(r.rates.air_cargo_fixed).toMatchObject({ awb_fee_usd: 0, fuel_surcharge_pct: 0, thc_usd: 0, customs_clearance_usd: 0 });
    expect(r.rates.ph_delivery_currency).toBe("PHP");
  });

  it("is a problem when the kept rows no longer fit the file", () => {
    const sizes = small();
    sizes.box_sizes = [sizes.box_sizes[0]];
    const r = parseBoxRatesCsv(exportBoxRatesCsv(sizes, ["box_sizes"]), small());
    expect(r.ok).toBe(false);
  });
});

describe("neutral fixed charges", () => {
  it("are in the file's PH currency when nothing was saved", () => {
    const r = small();
    r.ph_delivery_currency = "AED";
    const parsed = parseBoxRatesCsv(exportBoxRatesCsv(r, ["box_sizes", "sea_cargo", "ph_delivery_currency"]), null);
    expect(parsed.ok && parsed.rates.air_cargo_fixed).toEqual({
      currency: "AED", awb_fee_usd: 0, fuel_surcharge_pct: 0, thc_usd: 0,
      customs_clearance_usd: 0, min_weight_kg: 0, volumetric_divisor: 5000,
    });
  });
});

describe("summary", () => {
  it("says what changes", () => {
    const next = small();
    next.sea_cargo[0].prices.jumbo = 500;
    next.addons = [];
    const r = parseBoxRatesCsv(exportBoxRatesCsv(next), small());
    const text = r.ok ? r.summary.join("\n") : "";
    expect(text).toMatch(/Sea cargo: 1 changed/);
    expect(text).toMatch(/Add-ons: 1 removed/);
    expect(text).toMatch(/Box sizes: no change/);
  });
});

describe("tidyForSave", () => {
  it("drops a sea price of 0, which means not offered", () => {
    const r = small();
    r.sea_cargo[0].prices = { jumbo: 0, small: 213 };
    expect(tidyForSave(r).sea_cargo[0].prices).toEqual({ small: 213 });
    expect(r.sea_cargo[0].prices.jumbo).toBe(0);
  });
});

describe("member discounts", () => {
  it("stays as saved after a CSV export and import, and is sent again", () => {
    const saved = { ...small(), member_discounts: true };
    const read = roundTrip(saved, tidyForSave(saved));
    expect(tidyForSave(read).member_discounts).toBe(true);
  });

  it("is off when the saved card does not have it", () => {
    expect(tidyForSave(roundTrip(small(), small())).member_discounts).toBeUndefined();
    expect(tidyForSave({ ...small(), member_discounts: false }).member_discounts).toBeUndefined();
  });
});
