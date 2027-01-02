/** Sending one decision or review at a time, apart from the screen so that it can be tested. */
import {
  problemFrom,
  type DialogKind, type Decision, type Problem, type ServiceName, type ServiceView,
} from "@/lib/api/partner-services";

export interface Sender {
  /** Read and written at once, so that two quick presses cannot both send. */
  lock: { current: boolean };
  setBusy: (busy: boolean) => void;
  /** False when the list could not be read. */
  reload: () => Promise<boolean>;
  announce: () => void;
}

/** "busy" = another is still being sent; null = done. */
export async function sendOnce(sender: Sender, action: () => Promise<void>): Promise<Problem | null | "busy"> {
  if (sender.lock.current) return "busy";
  sender.lock.current = true;
  sender.setBusy(true);
  let problem: Problem | null = null;
  try {
    await action();
  } catch (e) {
    problem = problemFrom(e);
  }
  // An old version reads the list again, so that the next try names the new one.
  if (!problem) await sender.reload();
  else if (problem.kind === "changed" && !(await sender.reload())) problem = { kind: "failed", detail: "" };
  if (!problem) sender.announce();
  sender.lock.current = false;
  sender.setBusy(false);
  return problem;
}

export interface DecisionApi {
  decide: (carrierId: string, service: ServiceName, decision: Decision, version: number, reason: string) => Promise<void>;
  rejectDocument: (documentId: string, reason: string) => Promise<void>;
}

/** `view` is the one on screen now: its version is the one named. */
export function confirmDecision(sender: Sender, api: DecisionApi, { carrierId, view, kind, documentId, reason }: {
  carrierId: string;
  view: ServiceView;
  kind: DialogKind;
  /** For `rejectDocument`. */
  documentId?: string | null;
  reason: string;
}) {
  return sendOnce(sender, () =>
    kind === "rejectDocument"
      ? api.rejectDocument(documentId!, reason.trim())
      : api.decide(carrierId, view.service, kind, view.version, reason));
}

/** Each call starts a read; the returned check says whether it is still the latest one. */
export function latestOnly(): () => () => boolean {
  let count = 0;
  return () => {
    const mine = ++count;
    return () => mine === count;
  };
}

/** For what follows an event a moment later. Returns the cancel. */
export function readAgainLater(read: () => void, ms = 3000): () => void {
  const timer = setTimeout(read, ms);
  return () => clearTimeout(timer);
}
