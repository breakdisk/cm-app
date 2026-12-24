/**
 * The hub's scans of one browser session. One scan is one `client_ref` and one
 * `device_timestamp`, made here when the scan happens; a retry sends the same
 * body again.
 */
import { asFailure, scanRefusalKey, type ScanAction } from "./refusals";

export interface ScanBody {
  awb: string;
  client_ref: string;
  device_timestamp: string;
  carrier_id?: string;
  hub_id?: string;
}

export interface ScanEntry {
  id: string;
  action: ScanAction;
  body: ScanBody;
  /** For display: the store chosen when the parcel was scanned. */
  storeName?: string;
  state: "sending" | "done" | "failed";
  errorKey?: string;
  /** No usable answer: the server may or may not have recorded it. */
  unanswered?: boolean;
}

export type SendScan = (entry: ScanEntry) => Promise<unknown>;

interface Clock {
  newRef: () => string;
  now: () => string;
}

const defaultClock: Clock = {
  // randomUUID exists only in secure contexts.
  newRef: () => globalThis.crypto?.randomUUID?.() ?? `${Date.now().toString(36)}-${Math.random().toString(36).slice(2)}`,
  now: () => new Date().toISOString(),
};

export class ScanSession {
  entries: ScanEntry[] = [];
  private listeners = new Set<() => void>();

  constructor(private send: SendScan, private clock: Clock = defaultClock) {}

  subscribe = (listener: () => void) => {
    this.listeners.add(listener);
    return () => void this.listeners.delete(listener);
  };

  snapshot = () => this.entries;

  scan(action: ScanAction, target: Pick<ScanBody, "awb" | "carrier_id" | "hub_id">, storeName?: string): Promise<void> {
    const same = this.entries.find(
      (e) =>
        e.action === action &&
        e.body.awb === target.awb &&
        e.body.carrier_id === target.carrier_id &&
        e.body.hub_id === target.hub_id &&
        (e.state === "sending" || e.unanswered),
    );
    if (same) return this.retry(same.id);
    const client_ref = this.clock.newRef();
    const entry: ScanEntry = {
      id: client_ref,
      action,
      storeName,
      body: { ...target, client_ref, device_timestamp: this.clock.now() },
      state: "sending",
    };
    this.publish([entry, ...this.entries]);
    return this.deliver(entry);
  }

  retry(id: string): Promise<void> {
    const entry = this.entries.find((e) => e.id === id);
    if (!entry || entry.state !== "failed") return Promise.resolve();
    return this.deliver(this.update(id, { state: "sending", errorKey: undefined, unanswered: false }));
  }

  private async deliver(entry: ScanEntry): Promise<void> {
    try {
      await this.send(entry);
      this.update(entry.id, { state: "done" });
    } catch (err) {
      const { status } = asFailure(err);
      this.update(entry.id, {
        state: "failed",
        errorKey: scanRefusalKey(err, entry.action),
        unanswered: status === undefined || status >= 500,
      });
    }
  }

  private update(id: string, patch: Partial<ScanEntry>): ScanEntry {
    this.publish(this.entries.map((e) => (e.id === id ? { ...e, ...patch } : e)));
    return this.entries.find((e) => e.id === id)!;
  }

  private publish(entries: ScanEntry[]) {
    this.entries = entries;
    this.listeners.forEach((l) => l());
  }
}
