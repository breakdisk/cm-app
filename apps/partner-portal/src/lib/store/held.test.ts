import { describe, expect, it, jest } from "@jest/globals";
import { fetchAll, riderState, ridersHolding, splitHeld } from "./held";
import type { StoreParcel } from "../api/store-parcels";
import type { StoreJob } from "../api/store-delivery";

const parcel = (awb: string, status: StoreParcel["status"]): StoreParcel => ({
  id: `id-${awb}`, awb, status, assigned_at: "", updated_at: "",
});
const job = (awb: string, extra: Partial<StoreJob> = {}): StoreJob => ({
  job_id: `job-${awb}`, shipment_id: "s", awb, status: "assigned", attempt_no: 0, max_attempts: 3,
  version: 1, created_at: "", ...extra,
});

describe("splitHeld", () => {
  it("separates assigned parcels from the shelf", () => {
    const held = splitHeld([parcel("A", "received"), parcel("B", "received"), parcel("C", "with_rider")], [job("B")]);
    expect(held.shelf.map((p) => p.awb)).toEqual(["A"]);
    expect(held.assigned.map((p) => p.awb)).toEqual(["B"]);
    expect(held.out.map((p) => p.awb)).toEqual(["C"]);
  });

  it("puts parcels still at the hub and on the road under on the way", () => {
    const held = splitHeld([parcel("A", "assigned"), parcel("B", "in_transit")], []);
    expect(held.onTheWay.map((p) => p.awb)).toEqual(["A", "B"]);
  });
});

describe("riders", () => {
  it("lists each rider holding assigned parcels once, named when the name is known", () => {
    expect(ridersHolding([
      job("A", { rider_user_id: "r1" }),
      job("B", { rider_user_id: "r1", rider_name: "Ana C." }),
      job("C", { rider_user_id: "r2" }),
      job("D"),
    ])).toEqual([
      { userId: "r1", name: "Ana C.", count: 2 },
      { userId: "r2", name: undefined, count: 1 },
    ]);
  });

  it("is busy while holding parcels", () => {
    expect(riderState({ user_id: "r1" }, [job("A", { rider_user_id: "r1" })])).toBe("busy");
    expect(riderState({ user_id: "r2", active_route_id: "x" }, [])).toBe("onRoute");
    expect(riderState({ user_id: "r3" }, [])).toBe("free");
  });
});

describe("fetchAll", () => {
  const page = (data: number[], total: number, pages: number) => ({ data, total, total_pages: pages, page: 1, per_page: 2 });

  it("follows pages", async () => {
    const get = jest.fn(async (n: number) => page(n === 1 ? [1, 2] : [3], 3, 2));
    expect(await fetchAll(get)).toEqual({ data: [1, 2, 3], total: 3 });
  });

  it("stops at the page limit and keeps the true total", async () => {
    const get = jest.fn(async () => page([1, 2], 100, 50));
    const all = await fetchAll(get, 3);
    expect(get).toHaveBeenCalledTimes(3);
    expect(all.total).toBe(100);
    expect(all.data).toHaveLength(6);
  });
});
