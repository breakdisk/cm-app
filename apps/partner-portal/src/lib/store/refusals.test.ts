import { describe, expect, it } from "@jest/globals";
import { describeFailure, REFUSAL_CODES } from "./refusals";
import en from "../../../messages/en.json";
import ar from "../../../messages/ar.json";

describe("describeFailure", () => {
  it("keeps a known refusal code", () => {
    expect(describeFailure({ code: "not_assigned_to_rider", status: 409 })).toEqual({
      outcome: "refused",
      key: "not_assigned_to_rider",
    });
  });

  it("says the parcel was not recorded for a code it does not know", () => {
    expect(describeFailure({ code: "something_new", status: 409 })).toEqual({ outcome: "refused", key: "unknown" });
    expect(describeFailure(undefined)).toEqual({ outcome: "unconfirmed", key: "no_answer" });
  });

  it("does not claim anything when no answer came back", () => {
    for (const failure of [{ code: "UNKNOWN_ERROR" }, { code: "INTERNAL_SERVER_ERROR", status: 500 }, { status: 502 }]) {
      expect(describeFailure(failure)).toEqual({ outcome: "unconfirmed", key: "no_answer" });
    }
  });

  it("asks a rate-limited caller to wait", () => {
    expect(describeFailure({ status: 429 })).toEqual({ outcome: "refused", key: "rate_limited" });
  });

  it.each([["en", en], ["ar", ar]])("has a sentence for every code in %s", (_locale, messages) => {
    const sentences = (messages as { store: { refusal: Record<string, string> } }).store.refusal;
    for (const key of [...REFUSAL_CODES, "unknown", "no_answer", "rate_limited"]) {
      expect(sentences[key]).toBeTruthy();
    }
  });
});
