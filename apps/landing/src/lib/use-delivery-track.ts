/** Asks how an order is doing every ten seconds, while someone is looking. */
import { useEffect, useState } from "react";

import { SignedOut, customerFetch } from "@/lib/customer-session";
import type { Track } from "@/lib/delivery-tracking";
import { trackView } from "@/lib/delivery-tracking";

const POLL_MS = 10_000;

export function useDeliveryTrack(tenantSlug: string | null, orderId: string, onSignedOut: () => void) {
  const [track, setTrack] = useState<Track | null>(null);
  const [missing, setMissing] = useState(false);
  const [reconnecting, setReconnecting] = useState(false);

  useEffect(() => {
    if (!tenantSlug) return;
    let stopped = false;
    let asking = false;
    let timer: ReturnType<typeof setTimeout> | undefined;

    const ask = async () => {
      clearTimeout(timer);
      // A hidden tab asks nothing; coming back to it asks at once.
      if (stopped || asking || document.visibilityState !== "visible") return;
      asking = true;
      try {
        const res = await customerFetch(tenantSlug, `/v1/omnideliv/orders/${encodeURIComponent(orderId)}/track`);
        if (stopped) return;
        // 400: the address holds something that is not an order number.
        if (res.status === 404 || res.status === 400) {
          stopped = true;
          setMissing(true);
          return;
        }
        if (!res.ok) throw new Error(`track ${res.status}`);
        const next: Track = await res.json();
        if (stopped) return;
        setTrack(next);
        setReconnecting(false);
        stopped = trackView(next).finished;
      } catch (e) {
        if (stopped) return;
        if (e instanceof SignedOut) {
          stopped = true;
          onSignedOut();
          return;
        }
        // The last answer stays on screen.
        setReconnecting(true);
      } finally {
        asking = false;
      }
      if (!stopped) timer = setTimeout(ask, POLL_MS);
    };

    const onVisible = () => void ask();
    document.addEventListener("visibilitychange", onVisible);
    void ask();
    return () => {
      stopped = true;
      clearTimeout(timer);
      document.removeEventListener("visibilitychange", onVisible);
    };
  }, [tenantSlug, orderId, onSignedOut]);

  return { track, missing, reconnecting };
}
