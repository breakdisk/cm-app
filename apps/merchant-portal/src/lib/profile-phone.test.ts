import { describe, it, expect } from "@jest/globals";
import { phoneStep, plainError } from "./profile-phone";

describe("phoneStep", () => {
  it.each([
    ["the same number", "+639175550123", "+639175550123", "keep"],
    ["the same number with spaces", "+639175550123", " +63 917 555-0123 ", "keep"],
    ["no number before or after", null, "", "keep"],
    ["an emptied field", "+639175550123", "  ", "remove"],
    ["a first number", null, "+639175550123", "code"],
    ["another number", "+639175550123", "+639175550124", "code"],
    ["text without digits, which the server refuses", null, "abc", "code"],
  ])("%s", (_name, current, typed, step) => {
    expect(phoneStep(current, typed)).toBe(step);
  });
});

describe("plainError", () => {
  it("drops the kind of error and keeps the sentence", () => {
    expect(plainError({ message: "Validation failed: That code is wrong." }, "x")).toBe("That code is wrong.");
    expect(plainError({ message: "Network Error" }, "x")).toBe("Network Error");
  });

  it("falls back when there is no message", () => {
    expect(plainError(null, "Save failed")).toBe("Save failed");
    expect(plainError({}, "Save failed")).toBe("Save failed");
  });
});
