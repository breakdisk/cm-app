import { describe, expect, it } from "@jest/globals";
import type { AdminCourier } from "@/lib/api/couriers";
import { courierState, sortAwaitingFirst, toggleCopy } from "./approval-view";
import { courierCounts, dispatchView } from "./compliance-view";
import { LEGACY_AVAILABLE, LEGACY_SUSPENDED, NOW_MS } from "./fixtures";

const AWAITING: AdminCourier = {
  ...LEGACY_AVAILABLE,
  id:           "f0000000-0000-0000-0000-00000000000f",
  is_active:    false,
  dispatchable: false,
  approved_at:  null,
  block_reason: "awaiting_approval",
};

const SUSPENDED: AdminCourier = {
  ...LEGACY_SUSPENDED,
  approved_at:  "2026-08-01T00:00:00Z",
  block_reason: "suspended",
};

describe("courierState", () => {
  it("separates a signup awaiting approval from a suspension", () => {
    expect(courierState(AWAITING)).toBe("awaiting_approval");
    expect(courierState(SUSPENDED)).toBe("suspended");
    expect(courierState(LEGACY_AVAILABLE)).toBe("active");
  });

  it("does not read an absent approved_at as awaiting approval", () => {
    expect(courierState(LEGACY_SUSPENDED)).toBe("suspended");
  });

  it("reads an explicit null approved_at on an inactive courier as awaiting", () => {
    expect(courierState({ ...AWAITING, block_reason: undefined })).toBe("awaiting_approval");
  });

  it("treats an active courier as active even with no approval on record", () => {
    expect(courierState({ ...LEGACY_AVAILABLE, approved_at: null })).toBe("active");
  });
});

describe("the ops action", () => {
  it("is named for the courier's state", () => {
    expect(toggleCopy(AWAITING)).toMatchObject({ action: "Approve", activate: true });
    expect(toggleCopy(SUSPENDED)).toMatchObject({ action: "Reinstate", activate: true });
    expect(toggleCopy(LEGACY_AVAILABLE)).toMatchObject({ action: "Suspend", activate: false });
  });
});

describe("the roster", () => {
  it("shows awaiting approval in amber, not as a suspension", () => {
    const v = dispatchView(AWAITING, NOW_MS);
    expect(v.label).toBe("awaiting approval");
    expect(v.tone).toContain("amber");
    expect(dispatchView(SUSPENDED, NOW_MS).tone).toContain("rose");
  });

  it("counts awaiting apart from suspended", () => {
    const n = courierCounts([AWAITING, SUSPENDED, LEGACY_AVAILABLE]);
    expect(n.awaitingApproval).toBe(1);
    expect(n.suspended).toBe(1);
  });

  it("sorts awaiting couriers first and keeps the order otherwise", () => {
    const input = [LEGACY_AVAILABLE, SUSPENDED, AWAITING];
    expect(sortAwaitingFirst(input)).toEqual([AWAITING, LEGACY_AVAILABLE, SUSPENDED]);
    expect(input[0]).toBe(LEGACY_AVAILABLE);
  });
});
