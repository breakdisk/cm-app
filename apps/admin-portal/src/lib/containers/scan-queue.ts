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
