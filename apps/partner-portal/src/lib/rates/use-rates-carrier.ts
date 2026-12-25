"use client";
/**
 * The partner whose rates a rates page shows.
 *
 * A partner login gets its own carrier. A company operator has none: it picks
 * one from the list, and the choice is kept in `?carrier=<id>`.
 */
import { useCallback, useEffect, useRef, useState } from "react";
import { carriersApi, carrierIdOf, type Carrier } from "@/lib/api/carriers";

export type RatesCarrierStatus = "loading" | "ready" | "not_linked" | "error";

interface Failure { code?: string; status?: number; message?: string }

const urlCarrier = () => new URLSearchParams(window.location.search).get("carrier") ?? "";

export function useRatesCarrier() {
  const [status, setStatus] = useState<RatesCarrierStatus>("loading");
  const [carrier, setCarrierState] = useState<Carrier | null>(null);
  /** Set for a company operator only. */
  const [choices, setChoices] = useState<Carrier[] | null>(null);
  const [selectedId, setSelectedId] = useState("");
  const [error, setError] = useState<string | null>(null);
  // Only the newest request may write: a slow answer for another partner is dropped.
  const latest = useRef(0);

  const fetchChosen = useCallback(async (id: string) => {
    const n = ++latest.current;
    setStatus("loading");
    setError(null);
    try {
      const c = await carriersApi.get(id);
      if (n !== latest.current) return;
      setCarrierState(c);
      setStatus("ready");
    } catch (e) {
      if (n !== latest.current) return;
      setError((e as Failure).message ?? "Could not load this partner.");
      setStatus("error");
    }
  }, []);

  const reload = useCallback(async () => {
    const n = ++latest.current;
    setStatus("loading");
    setError(null);
    try {
      const own = await carriersApi.me();
      if (n !== latest.current) return;
      setCarrierState(own);
      setStatus("ready");
      return;
    } catch (e) {
      if (n !== latest.current) return;
      if ((e as Failure).code !== "PARTNER_CONTEXT_REQUIRED") {
        setError((e as Failure).message ?? "Could not load your partner profile.");
        setStatus("error");
        return;
      }
    }
    try {
      const list = await carriersApi.list();
      if (n !== latest.current) return;
      setChoices(list);
      const id = urlCarrier();
      if (list.some((c) => carrierIdOf(c) === id)) {
        setSelectedId(id);
        await fetchChosen(id);
      } else {
        setStatus("ready");
      }
    } catch (e) {
      if (n !== latest.current) return;
      const code = (e as Failure).status;
      if (code === 403 || code === 404) {
        setStatus("not_linked");
      } else {
        setError("Could not load the partner list. Try again.");
        setStatus("error");
      }
    }
  }, [fetchChosen]);

  useEffect(() => { reload(); }, [reload]);

  const select = useCallback((id: string) => {
    setSelectedId(id);
    setCarrierState(null);
    const url = new URL(window.location.href);
    if (id) url.searchParams.set("carrier", id);
    else url.searchParams.delete("carrier");
    window.history.replaceState(null, "", url);
    if (id) {
      fetchChosen(id);
    } else {
      latest.current++;
      setError(null);
      setStatus("ready");
    }
  }, [fetchChosen]);

  /** After a save. Ignored if another partner has been chosen since. */
  const setCarrier = useCallback((next: Carrier) => {
    setCarrierState((now) => (now && carrierIdOf(now) === carrierIdOf(next) ? next : now));
  }, []);

  /** Keeps the operator's choice when going to the other rates page. */
  const withChoice = (path: string) => (choices && selectedId ? `${path}?carrier=${selectedId}` : path);

  return { status, carrier, choices, selectedId, error, select, reload, setCarrier, withChoice };
}

export type RatesCarrier = ReturnType<typeof useRatesCarrier>;
