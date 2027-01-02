/**
 * The box rate card as one CSV file, and back. Pure.
 *
 * One section per table, each starting with a `=== NAME ===` line and a line
 * of column names. Sea and PH prices have one column per box size id; a blank
 * price means not offered. A section that is not in the file keeps the saved
 * value, and is empty when nothing was saved.
 */
import type {
  AddOnService,
  AirCargoFixed,
  AirCargoZone,
  BalikbayanRates,
  BoxBundle,
  BoxBundleItem,
  BoxSize,
  PackingSettings,
  PhDeliveryZone,
  PhProvinceZoneEntry,
  SeaCargoRate,
  VolumetricGroup,
} from "@/lib/api/balikbayan-rates";
import {
  parseAmount, parseCsv, readTable, writeAmount, writeFile, writeRow,
  type CsvRecord, type Delimiter, type Problem, type Row,
} from "./csv";

export type BoxRates = Omit<BalikbayanRates, "carrier_id" | "updated_at" | "version">;
/** The card fields the CSV file carries, one section each. */
export type BoxSectionKey = Exclude<keyof BoxRates, "member_discounts">;

export type BoxImport =
  | { ok: true; rates: BoxRates; summary: string[] }
  | { ok: false; problems: Problem[] };

const SECTIONS: Record<BoxSectionKey, { title: string; label: string }> = {
  box_sizes:            { title: "BOX SIZES",               label: "Box sizes" },
  sea_cargo:            { title: "SEA CARGO RATES",         label: "Sea cargo" },
  air_cargo_zones:      { title: "AIR CARGO ZONES",         label: "Air zones" },
  air_cargo_fixed:      { title: "AIR CARGO FIXED CHARGES", label: "Air fixed charges" },
  ph_delivery_currency: { title: "PH DELIVERY CURRENCY",    label: "PH currency" },
  ph_delivery_zones:    { title: "PH DELIVERY ZONES",       label: "PH zones" },
  volumetric_groups:    { title: "VOLUMETRIC GROUPS",       label: "Volumetric" },
  province_zone_map:    { title: "PROVINCE ZONE MAP",       label: "Province map" },
  bundles:              { title: "BUNDLES",                 label: "Bundles" },
  addons:               { title: "ADD-ONS",                 label: "Add-ons" },
  packing:              { title: "PACKING",                 label: "Packing" },
};
const ORDER = Object.keys(SECTIONS) as BoxSectionKey[];

const SIZE_COLUMNS    = ["id", "name", "dimensions", "max_weight_kg", "sort_order"];
const SEA_COLUMNS     = ["origin", "currency", "transit_days"];
const AIR_COLUMNS     = ["zone_name", "currency", "origins", "rate_per_kg", "distance_surcharge_per_km", "transit_days"];
const FIXED_COLUMNS   = ["currency", "awb_fee", "fuel_surcharge_pct", "thc", "customs_clearance", "min_weight_kg", "volumetric_divisor"];
const PH_COLUMNS      = ["zone_code", "zone_name", "coverage", "transit_days"];
const VOLUME_COLUMNS  = ["group", "currency", "divisor", "base_rate", "rate_per_cbm", "min_charge", "surcharge_pct"];
const MAP_COLUMNS     = ["province", "zone_code"];
const BUNDLE_COLUMNS  = ["id", "name", "description", "items", "currency", "price", "valid_for", "notes"];
const ADDON_COLUMNS   = ["id", "name", "category", "currency", "rate", "rate_type", "min_charge", "description"];
/** Followed by one column per box size: the price of an empty box. */
const PACKING_COLUMNS = ["currency", "delivery_fee", "taken_off_shipping"];
const YES_NO = ["yes", "no"] as const;
/** Followed by the size id: what comes off at pickup. Optional when reading. */
const REFUND = "refund:";

/** The API's field names, accepted as column names too. */
const ALIASES: Record<string, string> = {
  rate_per_kg_usd: "rate_per_kg",
  awb_fee_usd: "awb_fee",
  thc_usd: "thc",
  customs_clearance_usd: "customs_clearance",
  base_rate_usd: "base_rate",
  rate_per_cbm_usd: "rate_per_cbm",
  min_charge_usd: "min_charge",
  price_usd: "price",
};

const GROUPS = ["Manila", "Luzon", "Visayas", "Mindanao", "Islands"] as const;
const SCOPES = ["sea", "air", "both"] as const;
const CATEGORIES = ["insurance", "crate", "packing", "surcharge"] as const;
const RATE_TYPES = ["fixed", "percent", "per_kg", "per_day"] as const;

// The server's limits.
const MAX_NUMBER = 10_000_000;
const MAX_TEXT = 500;
const MAX_ROWS = 500;
const MAX_PROVINCES = 2000;

// ── Writing ──────────────────────────────────────────────────────────────────

function priceCells(prices: Record<string, number>, sizes: BoxSize[]): string[] {
  return sizes.map((s) => (typeof prices[s.id] === "number" ? writeAmount(prices[s.id]) : ""));
}

function sectionLines(key: BoxSectionKey, r: BoxRates): string[] {
  const n = writeAmount;
  const ids = r.box_sizes.map((s) => s.id);
  switch (key) {
    case "box_sizes":
      return [writeRow(SIZE_COLUMNS), ...r.box_sizes.map((s) =>
        writeRow([s.id, s.name, s.dimensions, n(s.max_weight_kg), n(s.sort_order)]))];
    case "sea_cargo":
      return [writeRow([...SEA_COLUMNS, ...ids]), ...r.sea_cargo.map((s) =>
        writeRow([s.origin, s.currency ?? "USD", s.transit_days, ...priceCells(s.prices, r.box_sizes)]))];
    case "air_cargo_zones":
      return [writeRow(AIR_COLUMNS), ...r.air_cargo_zones.map((z) =>
        writeRow([z.zone_name, z.currency ?? "USD", z.origins, n(z.rate_per_kg_usd), n(z.distance_surcharge_per_km), z.transit_days]))];
    case "air_cargo_fixed": {
      const f = r.air_cargo_fixed;
      return [writeRow(FIXED_COLUMNS), writeRow([
        f.currency ?? "USD", n(f.awb_fee_usd), n(f.fuel_surcharge_pct), n(f.thc_usd),
        n(f.customs_clearance_usd), n(f.min_weight_kg), n(f.volumetric_divisor),
      ])];
    }
    case "ph_delivery_currency":
      return [writeRow(["ph_delivery_currency", r.ph_delivery_currency ?? "PHP"])];
    case "ph_delivery_zones":
      return [writeRow([...PH_COLUMNS, ...ids]), ...r.ph_delivery_zones.map((z) =>
        writeRow([z.zone_code, z.zone_name, z.coverage, z.transit_days, ...priceCells(z.prices, r.box_sizes)]))];
    case "volumetric_groups":
      return [writeRow(VOLUME_COLUMNS), ...r.volumetric_groups.map((g) =>
        writeRow([g.group, g.currency ?? "USD", n(g.divisor), n(g.base_rate_usd), n(g.rate_per_cbm_usd), n(g.min_charge_usd), n(g.surcharge_pct)]))];
    case "province_zone_map":
      return [writeRow(MAP_COLUMNS), ...(r.province_zone_map ?? []).map((e) => writeRow([e.province, e.zone_code]))];
    case "bundles":
      return [writeRow(BUNDLE_COLUMNS), ...r.bundles.map((b) =>
        writeRow([
          b.id, b.name, b.description, b.items.map((i) => `${i.size_id}×${i.quantity}`).join("; "),
          b.currency ?? "USD", n(b.price_usd), b.valid_for, b.notes,
        ]))];
    case "addons":
      return [writeRow(ADDON_COLUMNS), ...r.addons.map((a) =>
        writeRow([a.id, a.name, a.category, a.currency ?? "USD", n(a.rate), a.rate_type, n(a.min_charge), a.description]))];
    case "packing": {
      const p = r.packing!;
      return [writeRow([...PACKING_COLUMNS, ...ids, ...ids.map((id) => REFUND + id)]), writeRow([
        p.currency, n(p.delivery_fee), p.taken_off_shipping ? "yes" : "no", ...priceCells(p.box_prices, r.box_sizes),
        ...priceCells(p.refunds ?? {}, r.box_sizes),
      ])];
    }
  }
}

/** `only` writes some sections; `rates` then needs just the fields those use. */
export function exportBoxRatesCsv(rates: Partial<BoxRates>, only: BoxSectionKey[] = ORDER): string {
  // A card that sells no packing has no packing section.
  return writeFile(only.filter((key) => key !== "packing" || !!rates.packing).flatMap((key, i) => [
    ...(i ? [""] : []),
    `=== ${SECTIONS[key].title} ===`,
    ...sectionLines(key, rates as BoxRates),
  ]));
}

// ── Reading ──────────────────────────────────────────────────────────────────

function emptyRates(): BoxRates {
  return {
    box_sizes: [],
    sea_cargo: [],
    air_cargo_zones: [],
    // No charges. The divisor is not a price, and the server needs it above 0.
    air_cargo_fixed: {
      currency: "PHP", awb_fee_usd: 0, fuel_surcharge_pct: 0, thc_usd: 0,
      customs_clearance_usd: 0, min_weight_kg: 0, volumetric_divisor: 5000,
    },
    ph_delivery_zones: [],
    ph_delivery_currency: "PHP",
    province_zone_map: [],
    volumetric_groups: [],
    bundles: [],
    addons: [],
  };
}

interface Section { line: number; records: CsvRecord[] }

function splitSections(records: CsvRecord[], problems: Problem[]) {
  const found = new Map<BoxSectionKey, Section>();
  let current: Section | null = null;
  let skipping = false;
  let strayReported = false;

  for (const rec of records) {
    const first = rec.cells[0];
    const match = !first.quoted && /^\s*===\s*(.*?)\s*===\s*$/.exec(first.value);
    if (match && rec.cells.slice(1).every((c) => c.value.trim() === "")) {
      const key = ORDER.find((k) => SECTIONS[k].title === match[1].toUpperCase());
      current = null;
      skipping = true;
      if (!key) problems.push({ line: rec.line, message: `Unknown section "${match[1]}".` });
      else if (found.has(key)) problems.push({ line: rec.line, message: `Section "${match[1]}" is there twice.` });
      else {
        current = { line: rec.line, records: [] };
        found.set(key, current);
        skipping = false;
      }
    } else if (current) {
      current.records.push(rec);
    } else if (!skipping && !strayReported) {
      strayReported = true;
      problems.push({ line: rec.line, message: "Put a section line like === BOX SIZES === above this." });
    }
  }
  return found;
}

/** Field readers for one row. Each reports its own problem and returns a stand-in. */
function reader(row: Row, delimiter: Delimiter, problems: Problem[]) {
  const fail = (message: string) => { problems.push({ line: row.line, message }); };

  const number = (column: string, raw: string, max = MAX_NUMBER): number => {
    const v = parseAmount(raw, delimiter);
    if (v === null) {
      fail(raw.trim() ? `${column}: "${raw}" is not a number.` : `${column} needs a number.`);
      return 0;
    }
    if (v > max) fail(`${column}: ${raw} is too big. The most is ${max.toLocaleString("en-US")}.`);
    return v;
  };

  const text = (column: string): string => {
    const v = row.get(column);
    if (v.length > MAX_TEXT) fail(`${column} is longer than ${MAX_TEXT} characters.`);
    return v;
  };

  return {
    fail,
    text,
    number: (column: string) => number(column, row.get(column)),
    /** 0 to 1: 0.18 means 18%. */
    fraction: (column: string) => number(column, row.get(column), 1),
    positive(column: string): number {
      const v = number(column, row.get(column));
      if (v === 0 && parseAmount(row.get(column), delimiter) === 0) fail(`${column} must be more than 0.`);
      return v;
    },
    currency(column: string): string {
      const v = row.get(column).trim().toUpperCase();
      if (!/^[A-Z]{3}$/.test(v)) fail(`${column}: "${row.get(column)}" is not a currency code like PHP.`);
      return v;
    },
    oneOf<T extends string>(column: string, allowed: readonly T[]): T {
      const v = row.get(column).trim();
      const hit = allowed.find((a) => a.toLowerCase() === v.toLowerCase());
      if (!hit) fail(`${column}: "${v}" must be one of ${allowed.join(", ")}.`);
      return hit ?? allowed[0];
    },
    /** A blank cell is left out: not offered. */
    prices(sizes: BoxSize[], allowZero: boolean): Record<string, number> {
      const prices: Record<string, number> = {};
      for (const s of sizes) {
        const raw = row.get(s.id);
        if (!raw.trim()) continue;
        const v = number(s.id, raw);
        if (!allowZero && parseAmount(raw, delimiter) === 0) {
          fail(`${s.id}: 0 is not a price. Leave it blank if not offered.`);
        }
        prices[s.id] = v;
      }
      return prices;
    },
  };
}

type Reader = ReturnType<typeof reader>;

export function parseBoxRatesCsv(input: string, saved: BoxRates | null): BoxImport {
  const { delimiter, records, problems } = parseCsv(input);
  const sections = splitSections(records, problems);
  if (sections.size === 0) {
    return {
      ok: false,
      problems: problems.length ? sorted(problems) : [{ line: 1, message: "The file has no rate sections." }],
    };
  }

  const base: BoxRates = saved ? JSON.parse(JSON.stringify(saved)) : emptyRates();
  const rates: BoxRates = { ...base, province_zone_map: base.province_zone_map ?? [] };
  const lineOf = new Map<object, number>();

  /** Reads one table. Returns null when the section is absent or unreadable. */
  function table<T extends object>(
    key: BoxSectionKey,
    columns: string[],
    make: (r: Reader, row: Row) => T,
    unique?: { column: string; of: (item: T) => string },
  ): T[] | null {
    const section = sections.get(key);
    if (!section) return null;
    if (section.records.length === 0) {
      problems.push({ line: section.line, message: "This section has no column names." });
      return null;
    }
    const rows = readTable(section.records, columns, ALIASES, problems);
    if (!rows) return null;
    const max = key === "province_zone_map" ? MAX_PROVINCES : MAX_ROWS;
    if (rows.length > max) problems.push({ line: section.line, message: `More than ${max} rows.` });

    const seen = new Set<string>();
    return rows.map((row) => {
      const r = reader(row, delimiter, problems);
      const item = make(r, row);
      lineOf.set(item, row.line);
      if (unique) {
        const value = unique.of(item).trim();
        if (!value) r.fail(`${unique.column} is blank.`);
        else if (seen.has(value)) r.fail(`${unique.column} "${value}" is there twice.`);
        seen.add(value);
      }
      return item;
    });
  }

  const sizes = table<BoxSize>("box_sizes", SIZE_COLUMNS, (r) => {
    const id = r.text("id");
    // An id is also a price column name and part of a bundle's item list.
    if (/[;×]/.test(id) || [...SEA_COLUMNS, ...PH_COLUMNS, ...PACKING_COLUMNS].includes(id) || id.startsWith(REFUND)) r.fail(`id "${id}" cannot be used.`);
    return {
      id, name: r.text("name"), dimensions: r.text("dimensions"),
      max_weight_kg: r.number("max_weight_kg"), sort_order: r.number("sort_order"),
    };
  }, { column: "id", of: (s) => s.id });
  if (sizes) rates.box_sizes = sizes;
  const sizeIds = rates.box_sizes.map((s) => s.id);

  const sea = table<SeaCargoRate>("sea_cargo", [...SEA_COLUMNS, ...sizeIds], (r) => ({
    origin: r.text("origin"), currency: r.currency("currency"), transit_days: r.text("transit_days"),
    prices: r.prices(rates.box_sizes, false),
  }), { column: "origin", of: (s) => s.origin });
  if (sea) rates.sea_cargo = sea;

  const air = table<AirCargoZone>("air_cargo_zones", AIR_COLUMNS, (r) => ({
    zone_name: r.text("zone_name"), currency: r.currency("currency"), origins: r.text("origins"),
    rate_per_kg_usd: r.positive("rate_per_kg"),
    distance_surcharge_per_km: r.number("distance_surcharge_per_km"),
    transit_days: r.text("transit_days"),
  }), { column: "zone_name", of: (z) => z.zone_name });
  if (air) rates.air_cargo_zones = air;

  const fixed = table<AirCargoFixed>("air_cargo_fixed", FIXED_COLUMNS, (r) => ({
    currency: r.currency("currency"), awb_fee_usd: r.number("awb_fee"),
    fuel_surcharge_pct: r.fraction("fuel_surcharge_pct"), thc_usd: r.number("thc"),
    customs_clearance_usd: r.number("customs_clearance"), min_weight_kg: r.number("min_weight_kg"),
    volumetric_divisor: r.positive("volumetric_divisor"),
  }));
  if (fixed) {
    if (fixed.length === 1) rates.air_cargo_fixed = fixed[0];
    else problems.push({ line: sections.get("air_cargo_fixed")!.line, message: "This section needs exactly one row." });
  }

  const ph = sections.get("ph_delivery_currency");
  if (ph) {
    const [row, extra] = ph.records;
    const code = row?.cells[1]?.value.trim().toUpperCase() ?? "";
    if (!row || extra || row.cells[0].value.trim() !== "ph_delivery_currency" || !/^[A-Z]{3}$/.test(code)) {
      problems.push({ line: row?.line ?? ph.line, message: "Write one line like: ph_delivery_currency,PHP" });
    } else {
      rates.ph_delivery_currency = code;
    }
  }

  const zones = table<PhDeliveryZone>("ph_delivery_zones", [...PH_COLUMNS, ...sizeIds], (r) => ({
    zone_code: r.text("zone_code"), zone_name: r.text("zone_name"), coverage: r.text("coverage"),
    transit_days: r.text("transit_days"), prices: r.prices(rates.box_sizes, true),
  }), { column: "zone_code", of: (z) => z.zone_code });
  if (zones) rates.ph_delivery_zones = zones;

  const groups = table<VolumetricGroup>("volumetric_groups", VOLUME_COLUMNS, (r) => ({
    group: r.oneOf("group", GROUPS), currency: r.currency("currency"), divisor: r.positive("divisor"),
    base_rate_usd: r.number("base_rate"), rate_per_cbm_usd: r.number("rate_per_cbm"),
    min_charge_usd: r.number("min_charge"), surcharge_pct: r.fraction("surcharge_pct"),
  }), { column: "group", of: (g) => g.group });
  if (groups) rates.volumetric_groups = groups;

  const map = table<PhProvinceZoneEntry>("province_zone_map", MAP_COLUMNS, (r) => ({
    province: r.text("province"), zone_code: r.text("zone_code"),
  }));
  if (map) rates.province_zone_map = map;

  const bundles = table<BoxBundle>("bundles", BUNDLE_COLUMNS, (r, row) => {
    const items: BoxBundleItem[] = [];
    for (const part of row.get("items").split(";").map((p) => p.trim()).filter(Boolean)) {
      const m = /^(.*\S)\s*[×x*]\s*(\d+)$/.exec(part);
      if (!m || Number(m[2]) < 1) r.fail(`items: "${part}" should look like jumbo×2.`);
      else items.push({ size_id: m[1], quantity: Number(m[2]) });
    }
    return {
      id: r.text("id"), name: r.text("name"), description: r.text("description"), items,
      currency: r.currency("currency"), price_usd: r.number("price"),
      valid_for: r.oneOf("valid_for", SCOPES), notes: r.text("notes"),
    };
  }, { column: "id", of: (b) => b.id });
  if (bundles) rates.bundles = bundles;

  const addons = table<AddOnService>("addons", ADDON_COLUMNS, (r) => {
    const rate_type = r.oneOf("rate_type", RATE_TYPES);
    return {
      id: r.text("id"), name: r.text("name"), category: r.oneOf("category", CATEGORIES),
      currency: r.currency("currency"),
      rate: rate_type === "percent" ? r.fraction("rate") : r.number("rate"),
      rate_type, min_charge: r.number("min_charge"), description: r.text("description"),
    };
  }, { column: "id", of: (a) => a.id });
  if (addons) rates.addons = addons;

  // A file from before refunds has no refund columns: the saved refunds stay.
  const header = sections.get("packing")?.records[0]?.cells.map((x) => x.value.trim()) ?? [];
  const refundColumns = sizeIds.map((id) => REFUND + id).filter((column) => header.includes(column));
  const packing = table<PackingSettings>("packing", [...PACKING_COLUMNS, ...sizeIds, ...refundColumns], (r, row) => {
    const taken = r.oneOf("taken_off_shipping", YES_NO) === "yes";
    const box_prices = r.prices(rates.box_sizes, false);
    let refunds: Record<string, number> = {};
    if (refundColumns.length) {
      for (const column of refundColumns) {
        if (!row.get(column).trim()) continue;
        const value = r.number(column);
        if (value > 0) refunds[column.slice(REFUND.length)] = value;
      }
    } else if (!taken) {
      refunds = saved?.packing?.refunds ?? {};
    }
    for (const [id, value] of Object.entries(refunds)) {
      if (taken) r.fail(`${REFUND}${id}: no refund when packing is taken off the shipping price.`);
      else if (!(value <= (box_prices[id] ?? 0))) r.fail(`${REFUND}${id}: cannot be more than the box price.`);
    }
    return {
      currency: r.currency("currency"),
      delivery_fee: r.number("delivery_fee"),
      taken_off_shipping: taken,
      box_prices,
      ...(Object.keys(refunds).length ? { refunds } : {}),
    };
  });
  if (packing) {
    if (packing.length === 1) rates.packing = packing[0];
    else problems.push({ line: sections.get("packing")!.line, message: "This section needs exactly one row." });
  }

  if (!saved && !fixed) rates.air_cargo_fixed.currency = rates.ph_delivery_currency;

  // Do the tables still fit together? Skipped while any is unreadable.
  if (problems.length === 0) checkLinks(rates, sections, lineOf, problems);

  if (problems.length) return { ok: false, problems: sorted(problems) };
  return { ok: true, rates, summary: summarise(saved, rates, sections) };
}

function sorted(problems: Problem[]): Problem[] {
  return [...problems].sort((a, b) => a.line - b.line);
}

function checkLinks(
  rates: BoxRates,
  sections: Map<BoxSectionKey, Section>,
  lineOf: Map<object, number>,
  problems: Problem[],
) {
  const sizes = new Set(rates.box_sizes.map((s) => s.id));
  const zones = new Set(rates.ph_delivery_zones.map((z) => z.zone_code));
  const at = (key: BoxSectionKey) => sections.get(key)?.line ?? 1;
  const reported = new Set<string>();
  /** A row from the file is reported on its line; a kept row, once, on the line that broke it. */
  const report = (row: object, cause: BoxSectionKey, inFile: string, kept: string) => {
    const line = lineOf.get(row);
    if (line !== undefined) problems.push({ line, message: inFile });
    else if (!reported.has(kept)) {
      reported.add(kept);
      problems.push({ line: at(cause), message: kept });
    }
  };

  for (const [key, rows] of [["sea_cargo", rates.sea_cargo], ["ph_delivery_zones", rates.ph_delivery_zones]] as const) {
    for (const row of rows) {
      const unknown = Object.keys(row.prices).find((id) => !sizes.has(id));
      if (unknown) {
        report(row, "box_sizes", `No box size "${unknown}".`,
          `The saved ${SECTIONS[key].label} still has prices for box size "${unknown}". Add the ${SECTIONS[key].title} section.`);
      }
    }
  }
  for (const b of rates.bundles) {
    for (const item of b.items) {
      if (!sizes.has(item.size_id)) {
        report(b, "box_sizes", `No box size "${item.size_id}".`,
          `A saved bundle uses box size "${item.size_id}". Add the BUNDLES section.`);
      }
    }
  }
  for (const e of rates.province_zone_map) {
    if (!zones.has(e.zone_code)) {
      report(e, "ph_delivery_zones", `No PH zone "${e.zone_code}".`,
        `The saved province map uses zone "${e.zone_code}". Add the PROVINCE ZONE MAP section.`);
    }
  }
  if (rates.box_sizes.length === 0) {
    problems.push({ line: at("box_sizes"), message: "There is no box size. Add at least one." });
  }
  if (rates.sea_cargo.length === 0 && rates.air_cargo_zones.length === 0) {
    problems.push({ line: at("sea_cargo"), message: "There is no sea or air price. Add at least one row." });
  }
}

// ── Summary ──────────────────────────────────────────────────────────────────

const KEY_OF: Partial<Record<BoxSectionKey, string>> = {
  box_sizes: "id", sea_cargo: "origin", air_cargo_zones: "zone_name", ph_delivery_zones: "zone_code",
  volumetric_groups: "group", province_zone_map: "province", bundles: "id", addons: "id",
};

/** JSON with sorted keys, so that two equal rows compare equal. */
function canonical(value: unknown): string {
  if (Array.isArray(value)) return `[${value.map(canonical).join(",")}]`;
  if (value && typeof value === "object") {
    const o = value as Record<string, unknown>;
    return `{${Object.keys(o).sort().map((k) => `${JSON.stringify(k)}:${canonical(o[k])}`).join(",")}}`;
  }
  return JSON.stringify(value) ?? "null";
}

export function describeChanges(before: object[], after: object[], key: string): string {
  const keyed = (rows: object[]) =>
    new Map(rows.map((r) => [String((r as Record<string, unknown>)[key]), canonical(r)]));
  const a = keyed(before);
  const b = keyed(after);
  const added = [...b.keys()].filter((k) => !a.has(k)).length;
  const removed = [...a.keys()].filter((k) => !b.has(k)).length;
  const changed = [...b.keys()].filter((k) => a.has(k) && a.get(k) !== b.get(k)).length;
  const parts = [
    added && `${added} added`,
    changed && `${changed} changed`,
    removed && `${removed} removed`,
  ].filter(Boolean);
  if (parts.length) return parts.join(", ");
  return canonical(before) === canonical(after) ? "no change" : "order changed";
}

function summarise(saved: BoxRates | null, next: BoxRates, sections: Map<BoxSectionKey, Section>): string[] {
  return ORDER.filter((key) => key !== "packing" || sections.has(key) || !!saved?.packing).map((key) => {
    const { label } = SECTIONS[key];
    if (!sections.has(key)) return `${label}: not in file, ${saved ? "kept" : "empty"}`;
    const value = next[key];
    const rowKey = KEY_OF[key];
    if (!saved) return `${label}: ${Array.isArray(value) ? `${value.length} rows` : "set"}`;
    if (rowKey) return `${label}: ${describeChanges((saved[key] ?? []) as object[], value as object[], rowKey)}`;
    return `${label}: ${canonical(saved[key]) === canonical(value) ? "no change" : "changed"}`;
  });
}

// ── Saving ───────────────────────────────────────────────────────────────────

/**
 * The rates as they are sent to the server: only the rate fields, and a price
 * that is not offered is absent. A sea price of 0 means not offered; any other
 * wrong number is left for the server to name.
 */
export function tidyForSave(rates: BoxRates): BoxRates {
  const copy = JSON.parse(JSON.stringify(rates)) as BoxRates;
  const clean = (prices: Record<string, number>, keep: (v: number) => boolean) =>
    Object.fromEntries(Object.entries(prices).filter(([, v]) => typeof v === "number" && keep(v)));
  return {
    box_sizes:            copy.box_sizes,
    sea_cargo:            copy.sea_cargo.map((r) => ({ ...r, prices: clean(r.prices, (v) => v !== 0) })),
    air_cargo_zones:      copy.air_cargo_zones,
    air_cargo_fixed:      copy.air_cargo_fixed,
    ph_delivery_zones:    copy.ph_delivery_zones.map((z) => ({ ...z, prices: clean(z.prices, () => true) })),
    ph_delivery_currency: copy.ph_delivery_currency ?? "PHP",
    province_zone_map:    copy.province_zone_map ?? [],
    volumetric_groups:    copy.volumetric_groups,
    bundles:              copy.bundles,
    addons:               copy.addons,
    // Always sent: the server refuses a save that leaves out packing it has.
    packing: copy.packing ? tidyPacking(copy.packing) : null,
    // Not in the CSV file, so the saved value travels with the card. Absent = off.
    ...(copy.member_discounts ? { member_discounts: true } : {}),
  };
}

/** Refunds go only when that choice stands, and only for sizes that are sold. */
function tidyPacking({ refunds, refund_chosen, ...packing }: PackingSettings): PackingSettings {
  const box_prices = Object.fromEntries(
    Object.entries(packing.box_prices).filter(([, v]) => typeof v === "number" && v !== 0),
  );
  const kept = packing.taken_off_shipping || refund_chosen === false
    ? []
    : Object.entries(refunds ?? {}).filter(([id, v]) => typeof v === "number" && v !== 0 && id in box_prices);
  return { ...packing, box_prices, ...(kept.length ? { refunds: Object.fromEntries(kept) } : {}) };
}
