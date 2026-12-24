import { describe, expect, it } from "@jest/globals";
import { singleFlight } from "./guard";

describe("singleFlight", () => {
  it("sends once on a double click", async () => {
    let calls = 0;
    let done!: () => void;
    const submit = singleFlight(() => {
      calls += 1;
      return new Promise<void>((resolve) => (done = resolve));
    });
    const first = submit();
    const second = submit();
    expect(calls).toBe(1);
    expect(second).toBe(first);
    done();
    await first;
  });

  it("sends again after the first one finished, even if it failed", async () => {
    let calls = 0;
    const submit = singleFlight(async () => {
      calls += 1;
      throw new Error("no");
    });
    await expect(submit()).rejects.toThrow("no");
    await expect(submit()).rejects.toThrow("no");
    expect(calls).toBe(2);
  });
});
