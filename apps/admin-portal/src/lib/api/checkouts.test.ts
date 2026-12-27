import { describe, expect, it } from "@jest/globals";
import { byPartner, finishedText, pickupDate, type PointsEntry } from "./checkouts";

describe("finished share of a screen", () => {
  it("is not judged under 200 opened", () => {
    expect(finishedText(0, 0)).toBe("Too few to judge");
    expect(finishedText(199, 100)).toBe("Too few to judge");
  });

  it("is a whole percent from 200 opened", () => {
    expect(finishedText(200, 0)).toBe("0%");
    expect(finishedText(200, 51)).toBe("26%");
    expect(finishedText(300, 300)).toBe("100%");
  });
});

describe("points owed by partner", () => {
  const entry = (carrier_id: string, currency: string, total_cents: number): PointsEntry =>
    ({ carrier_id, currency, total_cents, bookings: [] });

  it("has one row per partner with each currency kept apart, named from the carrier list else by id", () => {
    const rows = byPartner(
      [entry("c2", "PHP", 200), entry("c1", "PHP", 300), entry("c1", "AED", 450)],
      new Map([["c1", "ATLAS"]]),
    );
    expect(rows.map((r) => [r.name, r.entries.map((e) => `${e.currency} ${e.total_cents}`)])).toEqual([
      ["ATLAS", ["AED 450", "PHP 300"]],
      ["c2", ["PHP 200"]],
    ]);
  });

  it("dates a pickup in the zone its month is counted in", () => {
    expect(pickupDate("2026-12-31T21:00:00Z", "AED")).toContain("2027");
    expect(pickupDate("2026-12-31T15:00:00Z", "PHP")).toContain("Dec");
  });
});
