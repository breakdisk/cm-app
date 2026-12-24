"use client";

import { useCallback, useEffect, useRef, useState } from "react";

/**
 * Loads on mount and whenever `key` changes. Old data stays on screen while the
 * next load runs, and only the latest load is applied.
 */
export function useLoad<T>(load: () => Promise<T>, key: string | number) {
  const [state, setState] = useState<{ data?: T; loading: boolean; failed: boolean }>({ loading: true, failed: false });
  const latest = useRef(0);
  const loadRef = useRef(load);
  loadRef.current = load;

  const reload = useCallback(async (): Promise<T | undefined> => {
    const mine = ++latest.current;
    setState((s) => ({ ...s, loading: true, failed: false }));
    try {
      const data = await loadRef.current();
      if (mine === latest.current) setState({ data, loading: false, failed: false });
      return data;
    } catch {
      if (mine === latest.current) setState((s) => ({ ...s, loading: false, failed: true }));
      return undefined;
    }
  }, []);

  useEffect(() => { void reload(); }, [reload, key]);

  return { ...state, reload };
}

/** Follows `value` once it has stayed the same for `ms`. */
export function useSettled<T>(value: T, ms: number): T {
  const [settled, setSettled] = useState(value);
  useEffect(() => {
    const timer = setTimeout(() => setSettled(value), ms);
    return () => clearTimeout(timer);
  }, [value, ms]);
  return settled;
}

/** Two people may work at once: reload when the screen is looked at again. */
export function useReloadOnReturn(reload: () => unknown) {
  const ref = useRef(reload);
  ref.current = reload;
  useEffect(() => {
    const onChange = () => { if (document.visibilityState === "visible") ref.current(); };
    document.addEventListener("visibilitychange", onChange);
    return () => document.removeEventListener("visibilitychange", onChange);
  }, []);
}
