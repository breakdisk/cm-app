import { headlineSub, kitchenLine, kitchenRefused, showKitchen } from "../kitchen";
import type { KitchenStatus, KitchenView } from "@/api/tracking";

const fmt = () => "12:20";

function stall(status: KitchenStatus, over: Partial<KitchenView> = {}): KitchenView {
  return {
    vendor_name: "Jollibee",
    status,
    accepted_at: null,
    ready_in_minutes: null,
    expected_ready_at: null,
    ready_at: null,
    goods_subtotal_cents: 1000,
    ...over,
  };
}

describe("kitchenLine", () => {
  it("says every status in the agreed words", () => {
    expect(kitchenLine(stall("waiting"), fmt)).toBe("Waiting for Jollibee to accept");
    expect(kitchenLine(stall("ready"), fmt)).toBe("Ready at Jollibee");
    expect(kitchenLine(stall("collected"), fmt)).toBe("Collected from Jollibee");
    expect(kitchenLine(stall("served"), fmt)).toBe("Served by Jollibee");
    expect(kitchenLine(stall("refused"), fmt)).toBe(
      "Jollibee couldn't take this part of your order",
    );
    expect(kitchenLine(stall("problem"), fmt)).toBe(
      "There was a problem with Jollibee's part of your order. We'll be in touch.",
    );
  });

  it("gives the ready-by time while preparing", () => {
    const k = stall("preparing", { expected_ready_at: "2026-12-03T04:20:00Z" });
    expect(kitchenLine(k, fmt)).toBe("Jollibee is preparing it · ready about 12:20");
  });

  it("drops the time when the store gave no promise", () => {
    expect(kitchenLine(stall("preparing"), fmt)).toBe("Jollibee is preparing it");
  });

  it("falls back to Restaurant for an unknown name", () => {
    expect(kitchenLine(stall("waiting", { vendor_name: "" }), fmt)).toBe(
      "Waiting for Restaurant to accept",
    );
  });
});

describe("showKitchen", () => {
  const live = [stall("preparing")];

  it("shows while the kitchens are working", () => {
    expect(showKitchen("placed", live)).toBe(true);
    expect(showKitchen("awaiting_courier", live)).toBe(true);
    expect(showKitchen("collecting", live)).toBe(true);
  });

  it("hides once the courier has everything", () => {
    expect(showKitchen("delivering", live)).toBe(false);
    expect(showKitchen("delivered", live)).toBe(false);
  });

  it("explains a cancelled or failed order only when a stall refused or had a problem", () => {
    expect(showKitchen("cancelled", [stall("refused")])).toBe(true);
    expect(showKitchen("failed", [stall("problem")])).toBe(true);
    expect(showKitchen("cancelled", [stall("served")])).toBe(false);
    expect(showKitchen("failed", [stall("served"), stall("collected")])).toBe(false);
  });

  it("hides for an empty list", () => {
    expect(showKitchen("placed", [])).toBe(false);
    expect(showKitchen("cancelled", [])).toBe(false);
  });
});

describe("headlineSub", () => {
  it("narrates a single stall before a courier is on the job", () => {
    expect(headlineSub("placed", [stall("waiting")])).toBe("Waiting for the restaurant to accept");
    expect(headlineSub("placed", [stall("preparing")])).toBe(
      "The restaurant is preparing your order",
    );
    expect(headlineSub("awaiting_courier", [stall("ready")])).toBe(
      "Your order is ready. Finding you a courier",
    );
  });

  it("leaves multi-stall orders to the screen's own line", () => {
    expect(headlineSub("placed", [stall("preparing"), stall("waiting")])).toBeNull();
  });

  it("leaves later states alone", () => {
    expect(headlineSub("delivering", [stall("collected")])).toBeNull();
    expect(headlineSub("collecting", [stall("preparing")])).toBeNull();
  });

  it("has nothing to say for statuses it does not narrate", () => {
    expect(headlineSub("placed", [stall("collected")])).toBeNull();
    expect(headlineSub("placed", [])).toBeNull();
  });
});

describe("headlineSub when the restaurants refused", () => {
  const msg = "The restaurant couldn't take your order. We'll be in touch.";
  it("says so for one refused stall", () => {
    expect(headlineSub("placed", [stall("refused")])).toBe(msg);
  });
  it("says so when every stall refused or had a problem", () => {
    expect(headlineSub("awaiting_courier", [stall("refused"), stall("problem")])).toBe(msg);
    expect(headlineSub("placed", [stall("refused"), stall("refused")])).toBe(msg);
  });
  it("stays null for a refused stall alongside a preparing one", () => {
    expect(headlineSub("placed", [stall("refused"), stall("preparing")])).toBeNull();
  });
});

describe("kitchenLine with an empty formatted time", () => {
  it("drops the ready-about suffix", () => {
    const k = stall("preparing", { expected_ready_at: "garbage" });
    expect(kitchenLine(k, () => "")).toBe("Jollibee is preparing it");
  });
});

describe("kitchenRefused", () => {
  it("is true only when every stall refused or had a problem", () => {
    expect(kitchenRefused([stall("refused")])).toBe(true);
    expect(kitchenRefused([stall("refused"), stall("problem")])).toBe(true);
    expect(kitchenRefused([stall("refused"), stall("preparing")])).toBe(false);
    expect(kitchenRefused([stall("waiting")])).toBe(false);
  });

  it("is false with no kitchen at all (an older server)", () => {
    expect(kitchenRefused([])).toBe(false);
  });
});

describe("headlineSub once the server has cancelled a refused order", () => {
  it("says why, without any reason the restaurant gave", () => {
    expect(headlineSub("cancelled", [stall("refused")])).toBe(
      "The restaurant couldn't take your order.",
    );
  });

  it("leaves an ordinary cancellation to the screen's own line", () => {
    expect(headlineSub("cancelled", [stall("waiting")])).toBeNull();
    expect(headlineSub("cancelled", [])).toBeNull();
  });
});
