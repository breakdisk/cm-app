import { describe, expect, it, jest } from "@jest/globals";
import { createScanSession, type ScanEntry } from "./scan-session";

function setup() {
  const sent: ScanEntry[] = [];
  const answers: Array<{ ok: () => void; fail: (e: unknown) => void }> = [];
  let n = 0;
  let clock = 0;
  const session = createScanSession({
    send: (entry) => {
      sent.push(entry);
      return new Promise<void>((ok, fail) => answers.push({ ok: () => ok(), fail }));
    },
    newRef: () => `ref-${++n}`,
    now: () => new Date(Date.UTC(2026, 0, 1, 0, 0, ++clock)),
  });
  return { session, sent, answers };
}

const scan = { action: "receive" as const, awb: "CM-1" };

describe("scan session", () => {
  it("shows a scan as done only after the server answered", async () => {
    const { session, answers } = setup();
    const done = session.submit(scan);
    expect(session.getSnapshot()[0].state).toBe("sending");
    answers[0].ok();
    await done;
    expect(session.getSnapshot()[0].state).toBe("done");
  });

  it("retries a lost answer with the same client_ref and device_timestamp", async () => {
    const { session, sent, answers } = setup();
    const first = session.submit(scan);
    answers[0].fail({ code: "UNKNOWN_ERROR" });
    await first;
    expect(session.getSnapshot()[0].state).toBe("unconfirmed");

    const again = session.retry("ref-1");
    answers[1].ok();
    await again;
    expect(sent[1].ref).toBe(sent[0].ref);
    expect(sent[1].deviceTimestamp).toBe(sent[0].deviceTimestamp);
    expect(session.getSnapshot()).toHaveLength(1);
  });

  it("treats scanning the same parcel again after a lost answer as that retry", async () => {
    const { session, sent, answers } = setup();
    const first = session.submit(scan);
    answers[0].fail({ status: 503 });
    await first;
    void session.submit(scan);
    expect(sent[1].ref).toBe(sent[0].ref);
    expect(sent[1].deviceTimestamp).toBe(sent[0].deviceTimestamp);
  });

  it("does not send twice on a double tap", () => {
    const { session, sent } = setup();
    void session.submit(scan);
    void session.submit(scan);
    void session.retry("ref-1");
    expect(sent).toHaveLength(1);
  });

  it("gives a new scan its own client_ref, newest first", async () => {
    const { session, answers } = setup();
    const first = session.submit(scan);
    answers[0].fail({ code: "parcel_assigned", status: 409 });
    await first;
    void session.submit(scan);
    expect(session.getSnapshot().map((e) => e.ref)).toEqual(["ref-2", "ref-1"]);
    expect(session.getSnapshot()[1]).toMatchObject({ state: "refused", refusal: "parcel_assigned" });
  });

  it("keeps a hand over to another rider apart", () => {
    const { session, sent } = setup();
    void session.submit({ action: "release", awb: "CM-1", riderUserId: "a" });
    void session.submit({ action: "release", awb: "CM-1", riderUserId: "b" });
    expect(sent.map((e) => e.ref)).toEqual(["ref-1", "ref-2"]);
  });

  it("tells subscribers about every change", async () => {
    const { session, answers } = setup();
    const listener = jest.fn();
    session.subscribe(listener);
    const done = session.submit(scan);
    answers[0].ok();
    await done;
    expect(listener).toHaveBeenCalledTimes(2);
  });
});
