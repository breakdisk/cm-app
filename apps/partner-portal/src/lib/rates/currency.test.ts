import { describe, expect, it } from "@jest/globals";
import { currencyFromToken } from "./currency";

const token = (claims: object) => `x.${Buffer.from(JSON.stringify(claims)).toString("base64url")}.y`;

describe("currencyFromToken", () => {
  it("reads the company currency", () => {
    expect(currencyFromToken(token({ currency: "AED" }))).toBe("AED");
  });

  it("is PHP when the token names none or cannot be read", () => {
    expect(currencyFromToken(token({}))).toBe("PHP");
    expect(currencyFromToken("nonsense")).toBe("PHP");
    expect(currencyFromToken(null)).toBe("PHP");
  });
});
