/**
 * This session's scans. One scan is one `client_ref` and one
 * `device_timestamp`, both made when it happens; a retry sends the same two.
 */
import { describeFailure } from "./refusals";

export type ScanAction = "receive" | "release" | "report";

export interface ScanRequest {
  action: ScanAction;
  awb: string;
  /** Release only. */
  riderUserId?: string;
  riderName?: string;
  /** Report only. */
  parcelId?: string;
  kind?: "missing" | "damaged";
  note?: string;
}

export interface ScanEntry extends ScanRequest {
  ref: string;
  deviceTimestamp: string;
  state: "sending" | "done" | "refused" | "unconfirmed";
  /** Key under `store.refusal`, once it was not recorded or not confirmed. */
  refusal?: string;
}

export interface ScanSessionOptions {
  send: (entry: ScanEntry) => Promise<unknown>;
  newRef?: () => string;
  now?: () => Date;
}

/** `randomUUID` exists only on secure origins; `getRandomValues` everywhere. */
export function newClientRef(): string {
  if (typeof crypto.randomUUID === "function") return crypto.randomUUID();
  return Array.from(crypto.getRandomValues(new Uint8Array(16)), (b) => b.toString(16).padStart(2, "0")).join("");
}

const sameScan = (a: ScanRequest, b: ScanRequest) =>
  a.action === b.action && a.awb === b.awb && a.riderUserId === b.riderUserId && a.kind === b.kind;

export function createScanSession({ send, newRef = newClientRef, now = () => new Date() }: ScanSessionOptions) {
  let entries: ScanEntry[] = [];
  const listeners = new Set<() => void>();

  const publish = (next: ScanEntry[]) => {
    entries = next;
    listeners.forEach((l) => l());
  };
  const update = (ref: string, patch: Partial<ScanEntry>) =>
    publish(entries.map((e) => (e.ref === ref ? { ...e, ...patch } : e)));

  async function run(entry: ScanEntry) {
    try {
      await send(entry);
      update(entry.ref, { state: "done", refusal: undefined });
    } catch (e) {
      const { outcome, key } = describeFailure(e);
      update(entry.ref, { state: outcome, refusal: key });
    }
  }

  async function retry(ref: string) {
    const entry = entries.find((e) => e.ref === ref);
    if (entry?.state !== "unconfirmed") return;
    update(ref, { state: "sending", refusal: undefined });
    await run({ ...entry, state: "sending" });
  }

  return {
    async submit(request: ScanRequest) {
      const open = entries.find((e) => (e.state === "sending" || e.state === "unconfirmed") && sameScan(e, request));
      if (open) return retry(open.ref); // nothing to do while it is still sending
      const entry: ScanEntry = { ...request, ref: newRef(), deviceTimestamp: now().toISOString(), state: "sending" };
      publish([entry, ...entries]);
      await run(entry);
    },
    retry,
    subscribe(listener: () => void) {
      listeners.add(listener);
      return () => { listeners.delete(listener); };
    },
    getSnapshot: () => entries,
  };
}

export type ScanSession = ReturnType<typeof createScanSession>;
