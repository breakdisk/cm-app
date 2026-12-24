/** The most parcels a manager gives one rider at once (dispatch `MAX_BATCH`). */
export const MAX_BATCH = 24;

/** Adds or removes one parcel. The same list comes back when it is full. */
export function toggleSelected(selected: string[], jobId: string): string[] {
  if (selected.includes(jobId)) return selected.filter((id) => id !== jobId);
  return selected.length >= MAX_BATCH ? selected : [...selected, jobId];
}

export interface BatchLine {
  jobId: string;
  /** `off_shelf`: this one stopped the batch. `not_sent`: still on the shelf. */
  result: "assigned" | "off_shelf" | "not_sent";
}

/**
 * A batch is all or nothing. After a refusal, say for each parcel whether it was
 * the cause: dispatch names one job in the message, and the reloaded shelf shows
 * any other that has moved.
 */
export function batchOutcome(sent: string[], failure: unknown, stillOnShelf: string[]): BatchLine[] {
  const { code, message } = (failure ?? {}) as { code?: string; message?: string };
  const named = code === "job_not_assignable" ? message?.match(/[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}/i)?.[0] : undefined;
  return sent.map((jobId) => ({
    jobId,
    result: jobId === named || !stillOnShelf.includes(jobId) ? "off_shelf" : "not_sent",
  }));
}
