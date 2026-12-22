import { describe, expect, it } from "@jest/globals";
import { describePayoutRun, readPayoutRun, type PayoutRunResult } from "./payout-run";

const run: PayoutRunResult = {
  period: "2026-W52",
  batch: "payout-2026-W52",
  paid_count: 3,
  paid_cents: 123450,
  skipped_holding_cash: 0,
  skipped_nothing_owed: 0,
  failed_count: 0,
};

describe("readPayoutRun", () => {
  it("reads the counts field-ops sends", () => {
    expect(readPayoutRun(200, run)).toEqual({ kind: "done", result: run });
  });

  it("treats a success it cannot read as unknown", () => {
    for (const body of [undefined, null, "ok", {}, { paid_cents: 1, paid: [], failed: [] }]) {
      expect(readPayoutRun(200, body).kind).toBe("unknown");
    }
  });

  it("treats no response and server errors as unknown", () => {
    for (const status of [null, 408, 500, 502, 504]) {
      expect(readPayoutRun(status, undefined).kind).toBe("unknown");
    }
  });

  it("treats a refusal as not run", () => {
    expect(readPayoutRun(403, undefined)).toEqual({
      kind: "refused",
      message: "You need the payments:reconcile permission. Nothing was paid.",
    });
    expect(readPayoutRun(422, undefined).kind).toBe("refused");
  });
});

describe("describePayoutRun", () => {
  it("reports the count and total", () => {
    expect(describePayoutRun({ kind: "done", result: run })).toEqual({
      tone: "success",
      text: "Paid ₱1234.50 to 3 courier(s).",
    });
  });

  it("reports failures and skips as a warning when something failed", () => {
    const { tone, text } = describePayoutRun({
      kind: "done",
      result: { ...run, failed_count: 1, skipped_holding_cash: 2, skipped_nothing_owed: 4 },
    });
    expect(tone).toBe("warning");
    expect(text).toContain("2 skipped while holding cash");
    expect(text).toContain("4 had nothing owed");
    expect(text).toContain("1 could not be paid");
  });

  it("says an unknown run may have gone through", () => {
    const { tone, text } = describePayoutRun(readPayoutRun(null, undefined));
    expect(tone).toBe("error");
    expect(text).toContain("may have gone through");
    expect(text).toContain("Refresh and check before running it again");
  });
});
