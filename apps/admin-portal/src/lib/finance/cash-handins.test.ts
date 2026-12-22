import { describe, expect, it } from "@jest/globals";
import { handinErrorMessage, parseReceived } from "./cash-handins";

describe("parseReceived", () => {
  it("reads pesos into cents", () => {
    expect(parseReceived("389", 50_000)).toEqual({ cents: 38_900 });
    expect(parseReceived(" 1,000.5 ", 200_000)).toEqual({ cents: 100_050 });
    expect(parseReceived("0.29", 29)).toEqual({ cents: 29 });
  });

  it("refuses what is not a positive amount with at most two decimals", () => {
    for (const bad of ["", "0", "-5", "1.234", "abc", "1e3"]) {
      expect(parseReceived(bad, 1_000_000)).toHaveProperty("error");
    }
  });

  it("refuses more than the courier holds", () => {
    expect(parseReceived("10.01", 1_000)).toEqual({ error: "They hold only ₱10.00." });
  });
});

describe("handinErrorMessage", () => {
  it("explains the refusals the service can give", () => {
    expect(handinErrorMessage(403)).toContain("payments:reconcile");
    expect(handinErrorMessage(409)).toContain("Refresh");
    expect(handinErrorMessage(422)).toContain("more than");
    expect(handinErrorMessage(500)).toBe("HTTP 500");
  });
});
