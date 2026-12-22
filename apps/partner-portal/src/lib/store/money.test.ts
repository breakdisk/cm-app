import { describe, expect, it } from "@jest/globals";
import { formatMoney } from "./money";

const plain = (s: string) => s.replace(/\u00a0/g, " ");

describe("formatMoney", () => {
  it("formats cents in the entry's own currency", () => {
    expect(plain(formatMoney(2550, "PHP", "en"))).toBe("₱25.50");
    expect(plain(formatMoney(2550, "USD", "en"))).toBe("$25.50");
    expect(plain(formatMoney(-100000, "EUR", "en"))).toBe("-€1,000.00");
  });

  it("does not round cents away for a currency printed without decimals", () => {
    expect(plain(formatMoney(2550, "JPY", "en"))).toBe("¥25.50");
    expect(plain(formatMoney(2500, "JPY", "en"))).toBe("¥25");
  });

  it("falls back to the code for a currency the browser rejects", () => {
    expect(formatMoney(150, "??", "en")).toBe("1.50 ??");
  });
});
