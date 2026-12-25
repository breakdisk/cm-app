import { describe, expect, it } from "@jest/globals";
import { phPrice, seaPrice, withPrice } from "./prices";

describe("box prices", () => {
  it("treats a missing or zero sea price as not offered", () => {
    expect(seaPrice({}, "jumbo")).toBeNull();
    expect(seaPrice({ jumbo: 0 }, "jumbo")).toBeNull();
    expect(seaPrice({ jumbo: 460 }, "jumbo")).toBe(460);
  });

  it("treats a missing PH price as not set, and keeps a real zero", () => {
    expect(phPrice({}, "jumbo")).toBeNull();
    expect(phPrice({ jumbo: 0 }, "jumbo")).toBe(0);
  });
});

describe("withPrice", () => {
  it("removes the price when the cell is emptied, and never writes 0 for it", () => {
    expect(withPrice({ jumbo: 460, small: 1 }, "jumbo", "")).toEqual({ small: 1 });
    expect(withPrice({}, "jumbo", "12.5")).toEqual({ jumbo: 12.5 });
  });
});
