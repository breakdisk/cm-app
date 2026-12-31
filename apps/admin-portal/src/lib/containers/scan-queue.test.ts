import { describe, expect, it } from "@jest/globals";
import { enqueue, outcomeOf } from "./scan-queue";

describe("the scan queue", () => {
  it("makes a second scan wait instead of losing it", () => {
    expect(enqueue(["A"], "B")).toEqual(["A", "B"]);
  });

  it("ignores blank scans", () => {
    expect(enqueue(["A"], "  \r")).toEqual(["A"]);
    expect(enqueue([], " A \n")).toEqual(["A"]);
  });

  it("keeps the same label twice in a row once", () => {
    expect(enqueue(["A"], "A")).toEqual(["A"]);
    expect(enqueue(["A", "B"], "A")).toEqual(["A", "B", "A"]);
  });
});

describe("the result of a scan", () => {
  it("is good without an error", () => {
    expect(outcomeOf("A")).toEqual({ awb: "A", tone: "ok" });
  });

  it("is no problem for a box that is already in", () => {
    const error = { code: "already_loaded", message: "A is already in this container.", status: 409 };
    expect(outcomeOf("A", error)).toEqual({ awb: "A", tone: "info", message: error.message });
  });

  it("is an error with the server's reason for anything else", () => {
    const error = { code: "not_in_hub", message: "Scan it into the hub first.", status: 409 };
    expect(outcomeOf("A", error)).toEqual({ awb: "A", tone: "error", message: error.message });
  });

  it("says the box was not saved when the connection is lost", () => {
    const error = { code: "UNKNOWN_ERROR", message: "Network Error", status: undefined };
    expect(outcomeOf("A", error)).toEqual({ awb: "A", tone: "error", lost: true });
  });
});
