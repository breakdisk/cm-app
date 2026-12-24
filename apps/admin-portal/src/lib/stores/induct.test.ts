import { describe, expect, it, jest } from "@jest/globals";
import { scanIntoHub, type InductDeps } from "./induct";
import { scanRefusalKey } from "./refusals";

const AWB = "CM-PH1-S0000001X";
const shipment = (over = {}) => ({ id: "s1", awb: AWB, status: "picked_up", ...over });

function deps(rows: unknown[], induction: unknown = { status: "inducted" }) {
  return {
    findByAwb: jest.fn(async () => rows),
    induct: jest.fn(async () => induction),
  } as unknown as InductDeps & { induct: jest.Mock; findByAwb: jest.Mock };
}

const refusal = (run: Promise<unknown>) =>
  run.then(() => "accepted", (err) => scanRefusalKey(err, "induct"));

describe("scanIntoHub", () => {
  it("records the shipment that has this tracking number", async () => {
    const d = deps([shipment()]);
    await scanIntoHub({ awb: AWB, hub_id: "h1" }, d);
    expect(d.findByAwb).toHaveBeenCalledWith(AWB);
    expect(d.induct).toHaveBeenCalledWith({ hub_id: "h1", shipment_id: "s1", tracking_number: AWB });
  });

  it("records the printed number when it was typed in small letters or without dashes", async () => {
    for (const awb of [AWB.toLowerCase(), AWB.replace(/-/g, "")]) {
      const d = deps([shipment()]);
      await scanIntoHub({ awb, hub_id: "h1" }, d);
      expect(d.induct).toHaveBeenCalledWith(expect.objectContaining({ tracking_number: AWB }));
    }
  });

  it("says so when no shipment has the number, and records nothing", async () => {
    const d = deps([]);
    expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, d))).toBe("refusal.not_found_shipment");
    expect(d.induct).not.toHaveBeenCalled();
  });

  // An order-intake without the `awb` filter answers with the newest shipments.
  it("never records another shipment, and does not call the number unknown", async () => {
    const d = deps([shipment({ awb: "CM-PH1-S0000002Y" })]);
    expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, d))).toBe("refusal.serverError");
    expect(d.induct).not.toHaveBeenCalled();
  });

  it.each(["delivered", "cancelled", "returned"])("refuses a %s shipment", async (status) => {
    const d = deps([shipment({ status })]);
    expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, d))).toBe("refusal.shipment_closed");
    expect(d.induct).not.toHaveBeenCalled();
  });

  it.each(["dispatched", "returned"])("does not report a parcel recorded as %s as scanned in", async (status) => {
    const d = deps([shipment()], { status });
    expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, d))).toBe("refusal.parcel_left_hub");
  });

  it("accepts a parcel that is already waiting here", async () => {
    for (const status of ["inducted", "sorted"]) {
      expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, deps([shipment()], { status })))).toBe("accepted");
    }
  });

  it("tells a full hub from other refusals", async () => {
    const d = deps([shipment()]);
    d.induct.mockImplementation(async () => { throw { code: "BUSINESS_RULE_VIOLATION", status: 422 }; });
    expect(await refusal(scanIntoHub({ awb: AWB, hub_id: "h1" }, d))).toBe("refusal.hub_full");
  });
});
