import { describe, expect, it, jest } from "@jest/globals";

let answer: { status: number; data: unknown };
const sent: unknown[] = [];
jest.mock("./client", () => ({
  createApiClient: () => ({
    post: async (...args: unknown[]) => {
      sent.push(args);
      return answer;
    },
  }),
}));
const { failureMessage, stopAndReturnShipment } = jest.requireActual<typeof import("./shipments")>("./shipments");

describe("stopAndReturnShipment", () => {
  it("posts the reason and returns who holds the parcel", async () => {
    answer = { status: 200, data: { data: { held_by: "store", status: "at_hub" } } };
    await expect(stopAndReturnShipment("s1", { reason_code: "damaged" })).resolves.toBe("store");
    expect(sent.at(-1)).toEqual(["/v1/shipments/s1/stop-and-return", { reason_code: "damaged" }]);
  });
  it.each([
    [202, { data: { held_by: "hub" } }],
    [200, {}],
  ])("does not call a %i answer of %j a success", async (status, data) => {
    answer = { status, data };
    await expect(stopAndReturnShipment("s1", { reason_code: "damaged" })).rejects.toEqual({ code: "UNCONFIRMED" });
  });
});

describe("failureMessage", () => {
  it("shows the server's own words: the client rejects with a plain object, not an Error", () => {
    const refusal = { code: "BUSINESS_RULE_VIOLATION", status: 422, message: "A neighborhood store has the parcel." };
    expect(failureMessage(refusal, "Reschedule failed")).toBe("A neighborhood store has the parcel.");
    expect(failureMessage(new Error("boom"), "Reschedule failed")).toBe("boom");
    expect(failureMessage(undefined, "Reschedule failed")).toBe("Reschedule failed");
  });
});
