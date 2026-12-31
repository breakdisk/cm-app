import { describe, expect, it } from "@jest/globals";
import { enqueue, outcomeOf, remember, scanLine, type Outcome } from "./scan-queue";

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

describe("scanning faster than the server answers", () => {
  it("sends every scan, one at a time, in order", async () => {
    const answers: Array<() => void> = [];
    const sent: string[] = [];
    const waiting: number[] = [];
    let idle = 0;
    const scan = scanLine({
      send: (awb) => new Promise((done) => { sent.push(awb); answers.push(done); }),
      onWaiting: (n) => waiting.push(n),
      onIdle: () => { idle += 1; },
    });
    scan("A");
    scan("B");
    expect(sent).toEqual(["A"]);
    answers[0]();
    await new Promise((r) => setTimeout(r));
    expect(sent).toEqual(["A", "B"]);
    expect(idle).toBe(0);
    answers[1]();
    await new Promise((r) => setTimeout(r));
    expect(waiting).toEqual([1, 2, 1, 0]);
    expect(idle).toBe(1);
  });
});

describe("the boxes that were refused", () => {
  const refused: Outcome = { awb: "CM-AE1-B00000016-001", tone: "error", message: "Unpaid." };

  it("stay listed when the next box is loaded", () => {
    expect(remember([refused], { awb: "B", tone: "ok" })).toEqual([refused]);
  });

  it("are listed once each, with the last reason", () => {
    const again: Outcome = { ...refused, awb: "cmae1b00000016001", message: "Not here." };
    expect(remember([refused], again)).toEqual([again]);
  });

  it("leave the list once they are in the container", () => {
    expect(remember([refused], { awb: "CMAE1B00000016001", tone: "ok" })).toEqual([]);
    expect(remember([refused], { awb: refused.awb, tone: "info", message: "Already in." })).toEqual([]);
  });
});
