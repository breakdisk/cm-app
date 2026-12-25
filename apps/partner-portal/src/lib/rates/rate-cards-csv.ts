/** The carrier's rate cards as a CSV file, and back. Pure. */
import type { RateCard } from "@/lib/api/carriers";
import { describeChanges } from "./box-rates-csv";
import { parseAmount, parseCsv, readTable, writeAmount, writeFile, writeRow, type Problem } from "./csv";

export const SERVICE_TYPES = ["standard", "next_day", "same_day"] as const;

const COLUMNS = ["service_type", "base_rate", "per_kg", "max_weight_kg", "coverage_zones"];
/** Headers of files exported before the currency followed the company. */
const ALIASES = { base_rate_php: "base_rate", per_kg_php: "per_kg" };

export type RateCardImport =
  | { ok: true; rates: RateCard[]; summary: string[] }
  | { ok: false; problems: Problem[] };

/** Zones share one cell, separated by ";". A ";" or "\" in a name is escaped. */
function joinZones(zones: string[]): string {
  return zones.map((z) => z.replace(/[\\;]/g, "\\$&")).join("; ");
}

function splitZones(cell: string): string[] {
  const zones: string[] = [];
  let zone = "";
  for (let i = 0; i < cell.length; i++) {
    if (cell[i] === "\\" && (cell[i + 1] === ";" || cell[i + 1] === "\\")) zone += cell[++i];
    else if (cell[i] === ";") { zones.push(zone); zone = ""; }
    else zone += cell[i];
  }
  zones.push(zone);
  return zones.map((z) => z.trim()).filter(Boolean);
}

export function exportRateCardsCsv(cards: RateCard[]): string {
  return writeFile([
    writeRow(COLUMNS),
    ...cards.map((c) => writeRow([
      c.service_type,
      (c.base_rate_cents / 100).toFixed(2),
      (c.per_kg_cents / 100).toFixed(2),
      writeAmount(c.max_weight_kg),
      joinZones(c.coverage_zones),
    ])),
  ]);
}

/** The current cards, or one row per service with the prices still to fill in. */
export function rateCardsTemplate(cards: RateCard[]): string {
  return cards.length ? exportRateCardsCsv(cards) : writeFile([
    writeRow(COLUMNS),
    ...SERVICE_TYPES.map((s) => writeRow([s, "", "", "", ""])),
  ]);
}

export function parseRateCardsCsv(input: string, saved: RateCard[]): RateCardImport {
  const { delimiter, records, problems } = parseCsv(input);
  if (records.length === 0) return { ok: false, problems: [{ line: 1, message: "The file is empty." }] };
  const rows = readTable(records, COLUMNS, ALIASES, problems) ?? [];
  // A service type already saved stays valid, whatever it is called.
  const known = new Set<string>([...SERVICE_TYPES, ...saved.map((c) => c.service_type)]);
  const seen = new Set<string>();

  const cards = rows.map((row): RateCard => {
    const fail = (message: string) => { problems.push({ line: row.line, message }); };
    const number = (column: string): number => {
      const raw = row.get(column);
      const v = parseAmount(raw, delimiter);
      if (v === null) fail(raw.trim() ? `${column}: "${raw}" is not a number.` : `${column} needs a number.`);
      else if (v > 10_000_000) fail(`${column}: ${raw} is too big.`);
      return v ?? 0;
    };
    const cents = (column: string): number => {
      const v = number(column);
      if (Math.abs(v * 100 - Math.round(v * 100)) > 1e-6) fail(`${column}: use 2 decimals at most.`);
      return Math.round(v * 100);
    };

    const service_type = row.get("service_type").trim();
    if (!known.has(service_type)) fail(`service_type: "${service_type}" must be one of ${SERVICE_TYPES.join(", ")}.`);
    else if (seen.has(service_type)) fail(`service_type "${service_type}" is there twice.`);
    seen.add(service_type);

    const card = {
      service_type,
      base_rate_cents: cents("base_rate"),
      per_kg_cents: cents("per_kg"),
      max_weight_kg: number("max_weight_kg"),
      coverage_zones: splitZones(row.get("coverage_zones")),
    };
    if (parseAmount(row.get("max_weight_kg"), delimiter) === 0) fail("max_weight_kg must be more than 0.");
    return card;
  });

  if (problems.length) return { ok: false, problems: [...problems].sort((a, b) => a.line - b.line) };
  return {
    ok: true,
    rates: cards,
    summary: [`Rate cards: ${describeChanges(saved, cards, "service_type")}`],
  };
}
