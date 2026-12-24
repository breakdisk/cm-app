"use client";
/**
 * One scan session for the whole store area, so the list of scans and any
 * unconfirmed one survive moving between screens.
 */
import { createContext, useContext, useState, useSyncExternalStore, type ReactNode } from "react";
import { storeParcelsApi } from "@/lib/api/store-parcels";
import { createScanSession, type ScanEntry, type ScanSession } from "@/lib/store/scan-session";

function send(entry: ScanEntry) {
  const stamp = { client_ref: entry.ref, device_timestamp: entry.deviceTimestamp };
  switch (entry.action) {
    case "receive":
      return storeParcelsApi.receive({ ...stamp, awb: entry.awb });
    case "release":
      return storeParcelsApi.release({ ...stamp, awb: entry.awb, rider_user_id: entry.riderUserId! });
    case "report":
      return storeParcelsApi.report(entry.parcelId!, { ...stamp, kind: entry.kind!, note: entry.note });
  }
}

const ScanContext = createContext<ScanSession | null>(null);

export function ScanProvider({ children }: { children: ReactNode }) {
  const [session] = useState(() => createScanSession({ send }));
  return <ScanContext.Provider value={session}>{children}</ScanContext.Provider>;
}

export function useScans() {
  const session = useContext(ScanContext);
  if (!session) throw new Error("useScans must be used within a ScanProvider");
  const entries = useSyncExternalStore(session.subscribe, session.getSnapshot, session.getSnapshot);
  // Changes each time the service answers: the cue to reload what it changed.
  const answered = entries.filter((e) => e.state === "done" || e.state === "refused").length;
  return { entries, answered, submit: session.submit, retry: session.retry };
}
