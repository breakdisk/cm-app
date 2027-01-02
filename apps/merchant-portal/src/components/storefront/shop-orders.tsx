"use client";
/**
 * Shop orders that are not shipments yet. Nothing is shown while there are
 * none, which is the normal state.
 */
import { useCallback, useEffect, useState } from "react";

import { connectorsApi, type ShopOrder } from "@/lib/api/storefront";

const BUTTON =
  "rounded-lg border border-white/10 px-3 py-1.5 text-xs text-white/70 hover:bg-white/5 disabled:opacity-40";

export function ShopOrders() {
  const [orders, setOrders] = useState<ShopOrder[]>([]);
  const [busy, setBusy] = useState<string | null>(null);
  const [err, setErr] = useState<string | null>(null);

  const reload = useCallback(async () => {
    try {
      setOrders(await connectorsApi.openOrders());
      setErr(null);
    } catch (e) {
      // Said out loud: an order may be waiting behind it.
      setErr(e instanceof Error ? e.message : "Waiting shop orders could not be loaded.");
    }
  }, []);

  useEffect(() => {
    void reload();
  }, [reload]);

  async function settle(id: string, how: "retry" | "dismiss") {
    setBusy(id);
    try {
      await connectorsApi.settleOrder(id, how);
      await reload();
    } catch (e) {
      setErr(e instanceof Error ? e.message : "That did not work. Try again.");
    } finally {
      setBusy(null);
    }
  }

  if (orders.length === 0 && !err) return null;

  return (
    <section aria-label="Shop orders not booked yet" className="border-t border-white/5 p-4">
      <h3 className="text-sm font-semibold text-white">Orders not booked yet</h3>
      {err && (
        <p role="alert" className="mt-2 text-xs text-rose-300">
          {err}
        </p>
      )}
      <ul className="mt-2 divide-y divide-white/5">
        {orders.map((o) => (
          <li key={o.id} className="flex flex-col gap-2 py-3 sm:flex-row sm:items-center sm:justify-between">
            <div className="min-w-0">
              <p className="break-all font-mono text-sm text-white">{o.order_number}</p>
              <p className={`mt-0.5 text-xs ${o.status === "waiting" ? "text-white/45" : "text-amber-300"}`}>
                {o.status === "waiting" ? "We are trying again by ourselves. " : ""}
                {o.reason}
              </p>
            </div>
            {o.status === "needs_attention" && (
              <div className="flex shrink-0 gap-2">
                <button
                  type="button"
                  className={BUTTON}
                  disabled={busy === o.id}
                  onClick={() => void settle(o.id, "retry")}
                >
                  Try again
                </button>
                <button
                  type="button"
                  className={BUTTON}
                  disabled={busy === o.id}
                  title="For an order you booked by hand or do not want to ship"
                  onClick={() => void settle(o.id, "dismiss")}
                >
                  Remove
                </button>
              </div>
            )}
          </li>
        ))}
      </ul>
    </section>
  );
}
