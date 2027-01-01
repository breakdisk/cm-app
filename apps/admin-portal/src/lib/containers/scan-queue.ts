/** Scans wait their turn, so a hand scanner never outruns the server. */
import type { ApiError } from "@/lib/api/client";

export interface Outcome {
  awb: string;
  tone: "ok" | "info" | "error";
  /** The server's own words. */
  message?: string;
  /** No answer came back, so nobody knows whether the box was saved. */
  lost?: true;
}

export function enqueue(queue: string[], raw: string): string[] {
  const awb = raw.trim();
  return !awb || queue[queue.length - 1] === awb ? queue : [...queue, awb];
}

export function outcomeOf(
  awb: string,
  error?: Pick<ApiError, "code" | "message"> & { status?: number },
): Outcome {
  if (!error) return { awb, tone: "ok" };
  if (error.status === undefined) return { awb, tone: "error", lost: true };
  return { awb, tone: error.code === "already_loaded" ? "info" : "error", message: error.message };
}

/** One label, however the scanner wrote it. */
const same = (a: string, b: string) => {
  const plain = (awb: string) => awb.toUpperCase().replace(/[^A-Z0-9]/g, "");
  return plain(a) === plain(b);
};

/** The refused boxes, each until it is loaded or someone ticks it off. */
export function remember(refused: Outcome[], outcome: Outcome): Outcome[] {
  const rest = refused.filter((r) => !same(r.awb, outcome.awb));
  return outcome.tone === "error" ? [...rest, outcome] : rest;
}

/** Sends scans one at a time, in order. `send` deals with its own errors. */
export function scanLine({ send, onWaiting, onIdle }: {
  send: (awb: string) => Promise<void>;
  onWaiting?: (count: number) => void;
  onIdle?: () => void;
}): (raw: string) => void {
  // The first is the one being sent.
  let queue: string[] = [];
  async function drain() {
    while (queue.length > 0) {
      await send(queue[0]);
      queue = queue.slice(1);
      onWaiting?.(queue.length);
    }
    onIdle?.();
  }
  return (raw) => {
    const idle = queue.length === 0;
    queue = enqueue(queue, raw);
    onWaiting?.(queue.length);
    if (idle && queue.length > 0) void drain();
  };
}
