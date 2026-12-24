import { describe, expect, it, jest } from "@jest/globals";
import { singleFlight } from "./single-flight";

describe("singleFlight", () => {
  it("runs one call at a time, so a double tap cannot send twice", async () => {
    let release = () => {};
    const action = jest.fn(() => new Promise<void>((resolve) => { release = resolve; }));
    const guarded = singleFlight();
    const first = guarded("assign", action);
    await guarded("assign", action);
    expect(action).toHaveBeenCalledTimes(1);
    release();
    await first;
    const third = guarded("assign", action);
    release();
    await third;
    expect(action).toHaveBeenCalledTimes(2);
  });

  it("frees the key when the call fails", async () => {
    const guarded = singleFlight();
    await expect(guarded("a", () => Promise.reject(new Error("no")))).rejects.toThrow("no");
    const action = jest.fn(() => Promise.resolve());
    await guarded("a", action);
    expect(action).toHaveBeenCalled();
  });
});
