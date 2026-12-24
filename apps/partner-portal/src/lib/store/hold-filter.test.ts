import { describe, expect, it } from "@jest/globals";
import { createHoldFilter } from "./hold-filter";

describe("createHoldFilter", () => {
  it("counts a code held in front of the camera once", () => {
    const accept = createHoldFilter(2000);
    const counted = [0, 200, 400, 2200, 4000].filter((t) => accept("CM-1", t));
    expect(counted).toEqual([0]);
  });

  it("counts it again once it has been away", () => {
    const accept = createHoldFilter(2000);
    expect(accept("CM-1", 0)).toBe(true);
    expect(accept("CM-1", 2500)).toBe(true);
  });

  it("does not recount two codes that are both in view", () => {
    const accept = createHoldFilter(2000);
    expect([accept("A", 0), accept("B", 0), accept("A", 200), accept("B", 200)]).toEqual([true, true, false, false]);
  });
});
