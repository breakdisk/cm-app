import { describe, expect, it } from "@jest/globals";
import { formatMoney, parseAmountToCents, parseKgToGrams } from "./money";

// Intl separates the code from the figure with a non-breaking space.
const plain = (s: string) => s.replace(/\u00a0/g, " ");

describe("formatMoney", () => {
  it("uses the currency it is given, never a default one", () => {
    expect(plain(formatMoney(12345, "AED"))).toBe("AED 123.45");
    expect(plain(formatMoney(12345, "USD"))).toBe("$123.45");
  });
  it("keeps the sign and the cents", () => {
    expect(plain(formatMoney(-50, "AED"))).toBe("-AED 0.50");
    expect(plain(formatMoney(0, "AED"))).toBe("AED 0.00");
  });
  it("shows an unknown code rather than guessing", () => {
    expect(formatMoney(100, "??")).toBe("?? 1.00");
  });
});

describe("parseAmountToCents", () => {
  it("builds integer cents from the digits", () => {
    expect(parseAmountToCents("0.29")).toBe(29);
    expect(parseAmountToCents("19.99")).toBe(1999);
    expect(parseAmountToCents(" 7 ")).toBe(700);
    expect(parseAmountToCents("7.5")).toBe(750);
  });
  it("takes a minus only when asked to", () => {
    expect(parseAmountToCents("-2.50")).toBeNull();
    expect(parseAmountToCents("-2.50", { signed: true })).toBe(-250);
  });
  it("refuses what is not an amount", () => {
    for (const bad of ["", "1,5", "1.234", "abc", "1e3", ".5", "99999999999999999999"]) {
      expect(parseAmountToCents(bad)).toBeNull();
    }
  });
});

describe("parseKgToGrams", () => {
  it("converts without floating point drift", () => {
    expect(parseKgToGrams("1.005")).toBe(1005);
    expect(parseKgToGrams("20")).toBe(20000);
    expect(parseKgToGrams("1.0005")).toBeNull();
  });
});
