import { describe, expect, it } from "@jest/globals";
import { ScanSession, type ScanBody } from "./scans";

function harness() {
  const sent: ScanBody[] = [];
  const answers: Array<{ ok: (v?: unknown) => void; fail: (e: unknown) => void }> = [];
  let n = 0;
  const session = new ScanSession(
    (entry) => {
      sent.push(entry.body);
      return new Promise((ok, fail) => answers.push({ ok, fail }));
    },
    { newRef: () => `ref-${++n}`, now: () => `2026-12-23T10:00:0${n}.000Z` },
  );
  return { session, sent, answers };
}

describe("ScanSession", () => {
  it("shows a scan as done only after the server answered", async () => {
    const { session, answers } = harness();
    const run = session.scan("dispatch", { awb: "A1" });
    expect(session.entries[0].state).toBe("sending");
    answers[0].ok();
    await run;
    expect(session.entries[0].state).toBe("done");
  });

  it("retries with the client_ref and device_timestamp of the scan", async () => {
    const { session, sent, answers } = harness();
    const run = session.scan("assign", { awb: "A1", carrier_id: "c1", hub_id: "h1" });
    answers[0].fail({ code: "hold_parcel", status: 503 });
    await run;
    expect(session.entries[0]).toMatchObject({ state: "failed", errorKey: "refusal.hold_parcel" });
    const again = session.retry(session.entries[0].id);
    answers[1].ok();
    await again;
    expect(sent[1]).toEqual(sent[0]);
    expect(sent[1].client_ref).toBe("ref-1");
    expect(sent[1].device_timestamp).toBe("2026-12-23T10:00:01.000Z");
  });

  it("treats a rescan after a lost answer as a retry", async () => {
    const { session, sent, answers } = harness();
    const run = session.scan("return", { awb: "A1" });
    answers[0].fail({ code: "UNKNOWN_ERROR" });
    await run;
    const again = session.scan("return", { awb: "A1" });
    answers[1].ok();
    await again;
    expect(sent[1].client_ref).toBe(sent[0].client_ref);
    expect(session.entries).toHaveLength(1);
  });

  it("makes a new scan after an answered refusal", async () => {
    const { session, sent, answers } = harness();
    const run = session.scan("return", { awb: "A1" });
    answers[0].fail({ code: "parcel_received", status: 409 });
    await run;
    void session.scan("return", { awb: "A1" });
    expect(sent[1].client_ref).not.toBe(sent[0].client_ref);
  });

  it("does not send twice while the first is in flight", () => {
    const { session, sent } = harness();
    void session.scan("dispatch", { awb: "A1" });
    void session.scan("dispatch", { awb: "A1" });
    void session.retry(session.entries[0].id);
    expect(sent).toHaveLength(1);
  });

  it("does not resend a scan the server accepted", async () => {
    const { session, sent, answers } = harness();
    const run = session.scan("dispatch", { awb: "A1" });
    answers[0].ok();
    await run;
    await session.retry(session.entries[0].id);
    expect(sent).toHaveLength(1);
  });
});
