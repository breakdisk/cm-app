import { describe, expect, it } from "@jest/globals";
import {
  addressProblem, boxLines, boxesText, buildCreate, buildPriceBody, buildReadyBody, companyCurrency,
  dayProblem, declaredCents, emptyAddress, errorCode, extraLines, formatDay, keyFor, kgToGrams, latestDay, localDay,
  money, originsIn, packingTotalCents, stateLabel, hasRefund, refundLines, type PackingPartner, type ReadyForm,
} from "./view";

// 2026-12-25 21:00 UTC is already the 26th in the UAE and the Philippines.
const NOW = new Date("2026-12-25T21:00:00Z");

const offer: PackingPartner = {
  carrier_id: "c1", carrier_name: "Ace", rate_version: 3, currency: "AED", origin_name: "Dubai",
  transit_days: "20-30", taken_off_shipping: false, delivery_fee_cents: 1500,
  sizes: [{ id: "jumbo", name: "Jumbo", dimensions: "", max_weight_kg: 30, box_cents: 2000, shipping_from_cents: 40000 }],
  extras: [{ id: "tape", name: "Tape", description: "", unit_cents: 500 }],
};

const form: ReadyForm = {
  boxIds: ["b1", "b2"], mode: "sea", visitOn: "2026-12-27", weights: { b1: "12.5", b2: "20" },
  otherPickup: false, pickup: emptyAddress("AE"),
  recipientName: " Ana ", recipientPhone: "0917", description: "Clothes", declaredValue: "",
  destination: { ...emptyAddress("PH"), line1: "12 Mabini St", city: "Cebu", province: "Cebu" },
};

describe("days", () => {
  it("is the date where the parcel starts, not the browser's", () => {
    expect(localDay("AE", NOW)).toBe("2026-12-26");
    expect(localDay("PH", NOW)).toBe("2026-12-26");
    expect(localDay("AE", new Date("2026-12-25T19:00:00Z"))).toBe("2026-12-25");
    expect(localDay("PH", new Date("2026-12-25T19:00:00Z"))).toBe("2026-12-26");
  });
  it("allows today to today+60", () => {
    expect(latestDay("AE", NOW)).toBe("2027-02-24");
    expect(dayProblem("2026-12-26", "AE", NOW)).toBeNull();
    expect(dayProblem("2027-02-24", "AE", NOW)).toBeNull();
    expect(dayProblem("2026-12-25", "AE", NOW)).not.toBeNull();
    expect(dayProblem("2027-02-25", "AE", NOW)).not.toBeNull();
    expect(dayProblem("", "AE", NOW)).not.toBeNull();
  });
  it("shows a date as written", () => {
    expect(formatDay("2026-12-31")).toBe("31 Dec 2026");
    expect(formatDay(null)).toBe("—");
  });
});

describe("words and money", () => {
  it("labels states", () => {
    expect(stateLabel("with_customer")).toBe("Packing with customer");
    expect(stateLabel("zzz")).toBe("Unknown");
  });
  it("formats cents, negative too", () => {
    expect(money(12345, "AED")).toContain("123.45");
    expect(money(-500, "PHP")).toMatch(/-/);
  });
  it("counts boxes by size", () => {
    expect(boxesText([{ size_name: "Jumbo" }, { size_name: "Jumbo" }, { size_name: "Small" }])).toBe("2 x Jumbo, 1 x Small");
  });
  it("reads the company currency from the token", () => {
    const t = `x.${Buffer.from(JSON.stringify({ currency: "AED" })).toString("base64url")}.y`;
    expect(companyCurrency(t)).toBe("AED");
    expect(companyCurrency(null)).toBe("PHP");
  });
});

describe("creating", () => {
  it("drops empty counts and totals boxes, extras and delivery", () => {
    expect(boxLines({ jumbo: 2, small: 0 })).toEqual([{ size_id: "jumbo", count: 2 }]);
    expect(extraLines({ tape: 3, wrap: 0 })).toEqual([{ id: "tape", qty: 3 }]);
    expect(packingTotalCents(offer, { jumbo: 2 }, { tape: 3 })).toBe(2 * 2000 + 3 * 500 + 1500);
  });
  it("builds the body for both answers", () => {
    const address = { ...emptyAddress("AE"), line1: "Villa 12 St 4", city: "Dubai" };
    const base = { offer, counts: { jumbo: 1 }, qty: {}, name: " Jo ", phone: " 050 ", email: "  ", address };
    const yes = buildCreate({ ...base, hasPacking: true, visitOn: "2026-12-27" });
    expect(yes).toMatchObject({ has_packing: true, expected_total_cents: 3500, visit_on: "2026-12-27", customer_name: "Jo", customer_phone: "050" });
    expect(yes).not.toHaveProperty("customer_email");
    const no = buildCreate({ ...base, hasPacking: false, qty: { tape: 2 }, visitOn: "2026-12-27" });
    expect(no).toMatchObject({ has_packing: false, extras: [], visit_on: null, expected_total_cents: 0, rate_version: 3 });
  });
  it("lists only origins priced in the company currency", () => {
    const card = {
      version: 2,
      box_sizes: [{ id: "jumbo", name: "Jumbo" }, { id: "small", name: "Small" }],
      sea_cargo: [
        { origin: "Dubai", currency: "AED", prices: { jumbo: 400, small: 0 } },
        { origin: "Riyadh", currency: "SAR", prices: { jumbo: 400 } },
      ],
    };
    expect(originsIn(card, "AED")).toEqual([{ origin_name: "Dubai", sizes: [{ id: "jumbo", name: "Jumbo" }] }]);
  });
});

describe("refunds", () => {
  const back = { ...offer, sizes: [{ ...offer.sizes[0], refund_cents: 1000 }] };
  it("says what each chosen size gives back", () => {
    expect(refundLines(back, { jumbo: 2 })).toEqual([`Jumbo: ${money(1000, "AED")} back at pickup for each box.`]);
    expect(refundLines(back, {})).toEqual([]);
    expect(refundLines({ ...back, taken_off_shipping: true }, { jumbo: 1 })).toEqual([]);
    expect(refundLines(offer, { jumbo: 1 })).toEqual([]);
  });
  it("tells a refund from all of it taken off", () => {
    const boxes = [{ id: "b", size_id: "jumbo", size_name: "Jumbo", credit_cents: 1000, shipment_id: null, tracking_number: null }];
    expect(hasRefund({ taken_off_shipping: false, boxes })).toBe(true);
    expect(hasRefund({ taken_off_shipping: true, boxes })).toBe(false);
    expect(hasRefund({ taken_off_shipping: false, boxes: [] })).toBe(false);
  });
});

describe("ready", () => {
  it("turns kilos into grams", () => {
    expect(kgToGrams("12.5")).toBe(12500);
    expect(kgToGrams("0")).toBeNull();
    expect(kgToGrams("a")).toBeNull();
  });
  it("reads the declared value", () => {
    expect(declaredCents("")).toBeUndefined();
    expect(declaredCents(" 1500 ")).toBe(150000);
    expect(declaredCents("1500.5")).toBe(150050);
    expect(declaredCents("0.29")).toBe(29);
    for (const bad of ["1,500", "-1", "1.234", "PHP 10", "."]) expect(declaredCents(bad)).toBeNull();
  });
  it("sends the declared value only when given, and waits while it is wrong", () => {
    expect(buildPriceBody(form, "AE", NOW)).not.toHaveProperty("declared_value_cents");
    const price = buildPriceBody({ ...form, declaredValue: "20" }, "AE", NOW)!;
    expect(price).toMatchObject({ declared_value_cents: 2000 });
    expect(buildReadyBody(price, form, 1)).toMatchObject({ declared_value_cents: 2000 });
    expect(buildPriceBody({ ...form, declaredValue: "x" }, "AE", NOW)).toBeNull();
  });
  it("needs a street, a city and a country", () => {
    expect(addressProblem(form.destination, true)).toBeNull();
    expect(addressProblem({ ...form.destination, province: "" }, true)).not.toBeNull();
    expect(addressProblem({ ...form.destination, line1: "12" }, false)).not.toBeNull();
  });
  it("builds the price body only when it can be priced", () => {
    expect(buildPriceBody(form, "AE", NOW)).toEqual({
      box_ids: ["b1", "b2"], freight_mode: "sea", visit_on: "2026-12-27", weights_grams: [12500, 20000],
      destination: { line1: "12 Mabini St", city: "Cebu", province: "Cebu", postal_code: "", country_code: "PH" },
    });
    expect(buildPriceBody({ ...form, weights: { b1: "1" } }, "AE", NOW)).toBeNull();
    expect(buildPriceBody({ ...form, boxIds: [] }, "AE", NOW)).toBeNull();
    expect(buildPriceBody({ ...form, otherPickup: true }, "AE", NOW)).toBeNull();
  });
  it("adds the receiver and the price shown", () => {
    const body = buildReadyBody(buildPriceBody(form, "AE", NOW)!, form, 9900);
    expect(body).toMatchObject({ recipient_name: "Ana", expected_fee_cents: 9900, description: "Clothes" });
    expect(body).not.toHaveProperty("pickup_address");
  });
});

describe("retries and refusals", () => {
  it("keeps the key for the same request and renews it for another", () => {
    const store = { current: null as { print: string; key: string } | null };
    let n = 0;
    const make = () => `k${++n}`;
    expect(keyFor(store, { a: 1 }, make)).toBe("k1");
    expect(keyFor(store, { a: 1 }, make)).toBe("k1");
    expect(keyFor(store, { a: 2 }, make)).toBe("k2");
  });
  it("finds the refusal code", () => {
    expect(errorCode({ code: "PRICE_CHANGED", message: "" })).toBe("PRICE_CHANGED");
    expect(errorCode({ code: "CONFLICT", message: "BOX_ALREADY_SENT: already" })).toBe("BOX_ALREADY_SENT");
    expect(errorCode({ code: "X", message: "no" })).toBeNull();
  });
});
