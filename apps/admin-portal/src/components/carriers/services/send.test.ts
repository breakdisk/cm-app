import { describe, expect, it, jest } from "@jest/globals";
import type { ServiceView } from "@/lib/api/partner-services";
import { confirmDecision, latestOnly, readAgainLater, sendOnce, type Sender } from "./send";

const view = (version: number) => ({ service: "pickup", version }) as ServiceView;

function screen(reloaded = true) {
  let version = 2;
  const sender: Sender = {
    lock: { current: false },
    setBusy: jest.fn(),
    reload: jest.fn(async () => { version += 1; return reloaded; }),
    announce: jest.fn(),
  };
  return { sender, latest: () => view(version) };
}

const conflict = { status: 409, message: "Conflict: This service was changed somewhere else. Reload the page and try again." };

describe("sending a decision", () => {
  it("reads the list again after a 409 and names the new version next", async () => {
    const { sender, latest } = screen();
    const decide = jest.fn(async (_c: string, _s: string, _d: string, version: number, _r: string) => {
      if (version === 2) throw conflict;
    });
    const api = { decide, rejectDocument: jest.fn(async () => {}) };
    const reason = "No insurance";
    const confirm = () => confirmDecision(sender, api, { carrierId: "c1", view: latest(), kind: "stop", reason });

    // The server's "reload the page" is not passed on: the screen has read it again.
    expect(await confirm()).toEqual({ kind: "changed", detail: "" });
    expect(sender.reload).toHaveBeenCalledTimes(1);
    expect(sender.announce).not.toHaveBeenCalled();

    expect(await confirm()).toBeNull();
    expect(decide.mock.calls.map((c) => [c[3], c[4]])).toEqual([[2, "No insurance"], [3, "No insurance"]]);
    expect(sender.announce).toHaveBeenCalledTimes(1);
  });

  it("rejects a document with the trimmed reason", async () => {
    const { sender, latest } = screen();
    const api = { decide: jest.fn(async () => {}), rejectDocument: jest.fn(async () => {}) };
    await confirmDecision(sender, api, {
      carrierId: "c1", view: latest(), kind: "rejectDocument", documentId: "d1", reason: "  Blurred  ",
    });
    expect(api.rejectDocument).toHaveBeenCalledWith("d1", "Blurred");
    expect(api.decide).not.toHaveBeenCalled();
  });

  it("sends one at a time", async () => {
    const { sender } = screen();
    let finish = () => {};
    const first = sendOnce(sender, () => new Promise<void>((done) => { finish = done; }));
    const second = jest.fn(async () => {});
    expect(await sendOnce(sender, second)).toBe("busy");
    expect(second).not.toHaveBeenCalled();
    finish();
    expect(await first).toBeNull();
    expect(await sendOnce(sender, second)).toBeNull();
  });

  it("does not claim a newer version when it could not be read", async () => {
    const { sender } = screen(false);
    expect(await sendOnce(sender, async () => { throw conflict; })).toEqual({ kind: "failed", detail: "" });
  });

  it("keeps the list after another refusal", async () => {
    const { sender } = screen();
    const problem = await sendOnce(sender, async () => { throw { status: 422, message: "Validation failed: Too long" }; });
    expect(problem).toEqual({ kind: "failed", detail: "Too long" });
    expect(sender.reload).not.toHaveBeenCalled();
    expect(sender.lock.current).toBe(false);
  });
});

describe("reading once more", () => {
  it("reads after the wait, and not once cancelled", () => {
    jest.useFakeTimers();
    const read = jest.fn();
    readAgainLater(read);
    const cancel = readAgainLater(read);
    cancel();
    expect(read).not.toHaveBeenCalled();
    jest.runAllTimers();
    expect(read).toHaveBeenCalledTimes(1);
    jest.useRealTimers();
  });
});

describe("reads that answer out of order", () => {
  it("keeps only the latest one", () => {
    const start = latestOnly();
    const first = start();
    expect(first()).toBe(true);
    const second = start();
    expect(first()).toBe(false);
    expect(second()).toBe(true);
  });
});
