import { describe, expect, it } from "@jest/globals";
import { batchOutcome, MAX_BATCH, toggleSelected } from "./batch";

const ids = (n: number) => Array.from({ length: n }, (_, i) => `job-${i}`);
const UUID_A = "11111111-1111-1111-1111-111111111111";
const UUID_B = "22222222-2222-2222-2222-222222222222";

describe("batch selection", () => {
  it("stops at 24 parcels", () => {
    expect(MAX_BATCH).toBe(24);
    const full = ids(24);
    expect(toggleSelected(full, "one-more")).toBe(full);
    expect(toggleSelected(ids(23), "one-more")).toHaveLength(24);
  });

  it("can still remove a parcel when full", () => {
    expect(toggleSelected(ids(24), "job-0")).toHaveLength(23);
  });
});

describe("batchOutcome", () => {
  it("names the parcel that stopped a batch and keeps the others unsent", () => {
    const failure = { code: "job_not_assignable", status: 409, message: `Job ${UUID_B} is not on the shelf` };
    expect(batchOutcome([UUID_A, UUID_B], failure, [UUID_A])).toEqual([
      { jobId: UUID_A, result: "not_sent" },
      { jobId: UUID_B, result: "off_shelf" },
    ]);
  });

  it("marks every parcel that is no longer on the shelf", () => {
    expect(batchOutcome([UUID_A, UUID_B], { code: "job_not_found", status: 404 }, [])).toEqual([
      { jobId: UUID_A, result: "off_shelf" },
      { jobId: UUID_B, result: "off_shelf" },
    ]);
  });
});
