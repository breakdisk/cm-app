import { describe, expect, it } from "@jest/globals";
import { driverRefusal } from "./refusal";

const body = (code: string, message: string) => JSON.stringify({ error: { code, message } });

describe("a refused driver registration", () => {
  it("shows the gateway's sentence for a restricted company, and nothing around it", () => {
    const sentence = "This company cannot take new orders right now.";
    expect(driverRefusal("Identity error", 403, body("COMPANY_RESTRICTED", sentence))).toBe(sentence);
  });

  it("never prints a permission code", () => {
    expect(driverRefusal("Identity error", 403, body("FORBIDDEN", "insufficient permissions for users:invite")))
      .toBe("You don't have permission to do this.");
  });

  it("prints the message of other answers, not the JSON", () => {
    expect(driverRefusal("Driver profile error", 409, body("CONFLICT", "Already registered")))
      .toBe("Driver profile error: Already registered");
    expect(driverRefusal("Identity error", 502, "<html>bad gateway</html>")).toBe("Identity error: 502");
    expect(driverRefusal("Identity error", 500, "")).toBe("Identity error: 500");
  });
});
