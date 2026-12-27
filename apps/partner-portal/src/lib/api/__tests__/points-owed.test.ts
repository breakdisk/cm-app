import { describe, expect, it } from "@jest/globals";
import { byCurrency, pickupDate } from "../points-owed";

const booking = (shipment_id: string, picked_up_at: string, points_cents: number) =>
  ({ shipment_id, tracking_number: `LS-${shipment_id}`, picked_up_at, points_cents });

describe("points owed list", () => {
  it("has one group per currency, with its total and bookings by pickup time", () => {
    const groups = byCurrency([
      { carrier_id: "c1", currency: "PHP", total_cents: 4500, bookings: [booking("p", "2026-12-02T01:00:00Z", 4500)] },
      { carrier_id: "c1", currency: "AED", total_cents: 450, bookings: [booking("b", "2026-12-09T01:00:00Z", 450)] },
      { carrier_id: "c1", currency: "AED", total_cents: 100, bookings: [booking("a", "2026-12-03T01:00:00Z", 100)] },
    ]);
    expect(groups.map((g) => [g.currency, g.total_cents, g.bookings.map((b) => b.shipment_id)])).toEqual([
      ["AED", 550, ["a", "b"]],
      ["PHP", 4500, ["p"]],
    ]);
  });

  it("is empty when nothing is owed", () => {
    expect(byCurrency([])).toEqual([]);
  });

  it("dates a pickup in the zone its month is counted in", () => {
    expect(pickupDate("2026-12-31T21:00:00Z", "AED", "en")).toBe("Jan 1, 2027");
    expect(pickupDate("2026-12-31T21:00:00Z", "USD", "en")).toBe("Dec 31, 2026");
  });
});
