import { describe, expect, it } from "@jest/globals";
import { applyRefusal, readRefusal, rejectionReason } from "./storefront";

describe("refusals", () => {
  it("reads JSON and plain text", () => {
    expect(readRefusal(JSON.stringify({ error: { code: "X", message: "No such item" } }))).toBe("No such item");
    expect(readRefusal("this store already has an item with SKU A")).toBe("this store already has an item with SKU A");
    expect(readRefusal("")).toBe("");
  });
  it("answers an application in plain words", () => {
    expect(applyRefusal(403)).toBe("You can't open a store with this login.");
    expect(applyRefusal(400)).toBe("Check the store name, what you sell, the address and the location.");
    expect(applyRefusal(500)).toBe("Something went wrong. Try again.");
  });
});

describe("rejectionReason", () => {
  const store = { id: "1", name: "A", address: "B", prep_time_minutes: null };
  it("is given only for a rejected store", () => {
    expect(rejectionReason({ ...store, status: "offboarded", rejected_reason: "No menu" })).toBe("No menu");
    expect(rejectionReason({ ...store, status: "offboarded", rejected_reason: null })).toBeNull();
    expect(rejectionReason({ ...store, status: "active" })).toBeNull();
    expect(rejectionReason(null)).toBeNull();
  });
});
