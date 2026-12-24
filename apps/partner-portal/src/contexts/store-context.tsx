"use client";
/**
 * The signed-in store, fetched once for the store screens, and what this
 * session may do. The counterpart of CarrierContext, which is for carriers only.
 */
import { createContext, useCallback, useContext, useEffect, useState, type ReactNode } from "react";
import { storePartnersApi, type StoreProfile } from "@/lib/api/store-partners";

export interface StoreContextValue {
  /** Null while loading or after a failure. */
  store: StoreProfile | null;
  loading: boolean;
  failed: boolean;
  reload: () => Promise<void>;
  /** From the token: chooses what to show. The services enforce it. */
  permissions: string[];
}

const StoreContext = createContext<StoreContextValue | null>(null);

export function StoreProvider({ permissions, children }: { permissions: string[]; children: ReactNode }) {
  const [store,   setStore]   = useState<StoreProfile | null>(null);
  const [loading, setLoading] = useState(true);
  const [failed,  setFailed]  = useState(false);

  const load = useCallback(async () => {
    setLoading(true);
    setFailed(false);
    try {
      setStore(await storePartnersApi.me());
    } catch {
      setFailed(true);
    } finally {
      setLoading(false);
    }
  }, []);

  useEffect(() => { load(); }, [load]);

  return (
    <StoreContext.Provider value={{ store, loading, failed, reload: load, permissions }}>{children}</StoreContext.Provider>
  );
}

export function useStore(): StoreContextValue {
  const ctx = useContext(StoreContext);
  if (!ctx) throw new Error("useStore must be used within a StoreProvider");
  return ctx;
}
