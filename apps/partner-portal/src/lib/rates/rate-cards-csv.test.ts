import { describe, expect, it } from "@jest/globals";
import type { RateCard } from "@/lib/api/carriers";
import { exportRateCardsCsv, parseRateCardsCsv, rateCardsTemplate } from "./rate-cards-csv";

const cards: RateCard[] = [
  { service_type: "standard", base_rate_cents: 8550, per_kg_cents: 1500, max_weight_kg: 25, coverage_zones: ["Metro Manila", "Parañaque, South", 'The "Bay"', "a;b\\c", "line\nbreak"] },
  { service_type: "next_day", base_rate_cents: 125050, per_kg_cents: 0, max_weight_kg: 0.25, coverage_zones: [] },
];

function problemsOf(text: string) {
  const r = parseRateCardsCsv(text, cards);
  if (r.ok === true) throw new Error("expected problems");
  return r.problems;
}

const HEAD = "service_type,base_rate,per_kg,max_weight_kg,coverage_zones";

describe("rate cards CSV", () => {
  it("lists every service in an empty partner's template, with prices to fill in", () => {
    const template = rateCardsTemplate([]);
    expect(template).toContain("standard,,,,");
    expect(parseRateCardsCsv(template, []).ok).toBe(false);
    expect(parseRateCardsCsv(template.replace(/,,,,/g, ",25,5,30,"), []).ok).toBe(true);
    expect(rateCardsTemplate(cards)).toBe(exportRateCardsCsv(cards));
  });

  it("gives back the same cards", () => {
    const r = parseRateCardsCsv(exportRateCardsCsv(cards), []);
    expect(r.ok && r.rates).toEqual(cards);
  });

  it("imports the old _php headers", () => {
    const r = parseRateCardsCsv('service_type,base_rate_php,per_kg_php,max_weight_kg,coverage_zones\nsame_day,150.00,25.00,10.0,"Cebu; Davao"\n', []);
    expect(r.ok && r.rates).toEqual([{ service_type: "same_day", base_rate_cents: 15000, per_kg_cents: 2500, max_weight_kg: 10, coverage_zones: ["Cebu", "Davao"] }]);
  });

  it("reads a semicolon file with a BOM", () => {
    const r = parseRateCardsCsv("\uFEFFservice_type;base_rate;per_kg;max_weight_kg;coverage_zones\r\nstandard;1,250.50;5;25;Cebu\r\n", []);
    expect(r.ok && r.rates[0].base_rate_cents).toBe(125050);
  });

  it("refuses duplicate service types on the second line", () => {
    expect(problemsOf(`${HEAD}\nstandard,1,1,1,\nstandard,2,2,2,\n`)).toEqual([{ line: 3, message: expect.stringMatching(/twice/) }]);
  });

  it.each([["12abc"], ["-5"], ['"12,5"'], [""], ["1.005"]])("refuses the base rate %s", (bad) => {
    expect(problemsOf(`${HEAD}\nstandard,${bad},1,1,\n`)[0].line).toBe(2);
  });

  it("refuses a zero max weight, an unknown service, an unknown column and a missing column", () => {
    expect(problemsOf(`${HEAD}\nstandard,1,1,0,\n`)[0].line).toBe(2);
    expect(problemsOf(`${HEAD}\nfast,1,1,1,\n`)[0].line).toBe(2);
    expect(problemsOf(`${HEAD},x\nstandard,1,1,1,,\n`)[0].line).toBe(1);
    expect(problemsOf("service_type,base_rate,max_weight_kg,coverage_zones\n")[0].message).toMatch(/per_kg/);
    expect(problemsOf("")[0].line).toBe(1);
  });

  it("says what changes", () => {
    const r = parseRateCardsCsv(exportRateCardsCsv([cards[0]]), cards);
    expect(r.ok && r.summary.join("\n")).toMatch(/1 removed/);
  });
});
