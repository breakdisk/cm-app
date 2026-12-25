import { describe, expect, it } from "@jest/globals";
import { parseCsv, writeRow } from "./csv";

const read = (text: string) => parseCsv(text).records[0].cells.map((c) => c.value);

describe("text a spreadsheet would run as a formula", () => {
  const risky = [
    '=HYPERLINK("http://example.test","x")', "+1+1", "-1+1", "@SUM(1)", " =1+1", "\t=1", "\rx", "\uFF1D1+1",
    "'=1", "''=1", "' +1", "=== BOX SIZES ===", "+971 4 000 0000", "\n=1",
  ];

  it.each(risky)("%j is written as text and reads back the same", (value) => {
    const line = writeRow(["a", value]);
    expect(line.replace(/^a,"?/, "")).toMatch(/^'/);
    expect(read(line)).toEqual(["a", value]);
  });

  it("leaves numbers and ordinary text alone", () => {
    const row = ["120.5", "-5", "Dubai", "'s-Hertogenbosch", "30\u201345", "a=b"];
    expect(writeRow(row)).toBe(row.join(","));
    expect(read(writeRow(row))).toEqual(row);
  });

  it("does not take a guarded text for a section line", () => {
    expect(parseCsv(writeRow(["=== BOX SIZES ==="])).records[0].cells[0].quoted).toBe(true);
  });
});
