/**
 * What an order's page needs about its store, noted at the moment of ordering:
 * a store that has since switched ordering off no longer says which company it
 * belongs to, and the customer must still be able to follow their order.
 */
import { readTab, writeTab } from "@/lib/tab-store";

export interface StoreMemo {
  tenant_slug: string;
  currency: string;
}

const key = (handle: string) => `los.store.${handle}`;

export function rememberStore(handle: string, memo: StoreMemo): void {
  writeTab(key(handle), memo);
}

export function recallStore(handle: string): StoreMemo | null {
  const memo = readTab(key(handle)) as StoreMemo | null;
  return memo?.tenant_slug ? memo : null;
}
