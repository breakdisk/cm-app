import { eventLabel } from "../timeline";

describe("eventLabel", () => {
  it("never shows the raw unanswered-leg key", () => {
    const l = eventLabel("vendor_leg.unanswered");
    expect(l).not.toBeNull();
    expect(l).not.toContain("vendor_leg");
    expect(l).toBe("We're chasing the restaurant for an answer");
  });

  it("keeps the existing labels", () => {
    expect(eventLabel("order.placed")).toBe("Order placed");
    expect(eventLabel("courier.claimed")).toBe("Courier accepted");
  });

  it("hides an event type it has no customer wording for", () => {
    expect(eventLabel("some.internal_event")).toBeNull();
  });
});
