"use client";
/** What waits for the company: read once, and again after each decision. */
import { useEffect, useState } from "react";
import { onDecision, partnerServicesApi, type Application } from "@/lib/api/partner-services";

export interface Waiting {
  data: Application[];
  total: number;
  failed: boolean;
}

const NOTHING: Waiting = { data: [], total: 0, failed: false };

/** `enabled` is carriers:manage; without it nothing is asked. */
export function useApplications(enabled: boolean): Waiting {
  const [waiting, setWaiting] = useState(NOTHING);

  useEffect(() => {
    if (!enabled) return;
    const read = () => {
      partnerServicesApi.applications()
        .then(({ data, total }) => setWaiting({ data, total, failed: false }))
        .catch(() => setWaiting((w) => ({ ...w, failed: true })));
    };
    read();
    return onDecision(read);
  }, [enabled]);

  return enabled ? waiting : NOTHING;
}
