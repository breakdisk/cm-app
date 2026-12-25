import { describe, expect, test } from "@jest/globals";

import { getStatus } from "../tracking-status";

describe("getStatus", () => {
  test.each([
    ["assigned_to_driver", "Driver Assigned"],
    ["out_for_pickup", "Driver On The Way"],
    ["delivery_attempted", "Delivery Attempted"],
    ["delivery_failed", "Delivery Failed"],
    ["return_initiated", "Return Initiated"],
    ["out_for_delivery", "Out for Delivery"],
  ])("%s reads %s", (status, label) => {
    expect(getStatus(status).label).toBe(label);
  });

  test("an unknown status reads in words", () => {
    expect(getStatus("held_at_customs").label).toBe("Held At Customs");
    expect(getStatus("toString").label).toBe("ToString");
    expect(getStatus("held_at_customs").icon).toBeDefined();
  });
});
