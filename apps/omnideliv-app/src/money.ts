/**
 * The customer's money, as arithmetic.
 *
 * There is no balance here and there is not meant to be. The only real numbers
 * are what is owed at the door and what has already been handed over. A
 * customer stored-value wallet is a regulated product, not a screen.
 *
 * Not every order is cash on delivery any more — an order can be paid by card,
 * or split between the two — so "what is owed at the door" is
 * `cod_amount_cents` and never the grand total. That distinction is the whole
 * reason `cashDue` filters on an amount rather than only on a status.
 */
import * as SecureStore from "expo-secure-store";

import { API_BASE } from "./api/client";
import type { OrderListItem } from "./api/orders";

/** Statuses where the courier has not yet been paid at the door. */
const IN_FLIGHT = ["placed", "awaiting_courier", "collecting", "delivering"];

const KEY = "currency";
/** Used until the server says which currency it charges in, and if it cannot. */
const DEFAULT_CURRENCY = "AED";
/** How long a first start waits for that answer. */
const FIRST_ANSWER_MS = 3000;

let current = DEFAULT_CURRENCY;

export function currencySymbol(currency: string = current): string {
  return currency === "PHP" ? "₱" : currency;
}

export function money(cents: number, currency: string = current): string {
  // Grouped by hand: locale support differs between the engines this runs on.
  const amount = (cents / 100).toFixed(2).replace(/\B(?=(\d{3})+(?!\d))/g, ",");
  return `${currencySymbol(currency)}${currency === "PHP" ? "" : " "}${amount}`;
}

async function askCurrency(): Promise<void> {
  try {
    const res = await fetch(`${API_BASE}/v1/omnideliv/public/config`);
    const currency = res.ok ? (await res.json()).currency : null;
    if (typeof currency !== "string" || !currency) return;
    current = currency;
    await SecureStore.setItemAsync(KEY, currency);
  } catch {
    // Offline or an older server: what was kept still holds.
  }
}

/** Call once at start, before a price is drawn. */
export async function loadCurrency(): Promise<void> {
  const kept = await SecureStore.getItemAsync(KEY).catch(() => null);
  current = kept ?? DEFAULT_CURRENCY;
  const asked = askCurrency();
  // With something kept there is nothing to wait for.
  if (kept) return;
  let timer: ReturnType<typeof setTimeout> | undefined;
  await Promise.race([asked, new Promise((done) => (timer = setTimeout(done, FIRST_ANSWER_MS)))]);
  clearTimeout(timer);
}

export interface Rollup {
  cents: number;
  count: number;
}

/**
 * What has actually been spent this calendar month.
 *
 * Delivered only. Counting an in-flight order would tell someone they have
 * spent money they are still holding, and counting a cancelled one would be
 * simply false.
 */
export function monthToDate(orders: OrderListItem[]): Rollup {
  const now = new Date();
  return orders.reduce<Rollup>(
    (acc, o) => {
      if (o.status !== "delivered") return acc;
      const at = new Date(o.placed_at);
      if (at.getMonth() !== now.getMonth() || at.getFullYear() !== now.getFullYear()) return acc;
      // Not the grand total: a cash order with a refused store cost less.
      return { cents: acc.cents + o.prepaid_amount_cents + o.cod_amount_cents, count: acc.count + 1 };
    },
    { cents: 0, count: 0 },
  );
}

/**
 * The order whose cash is still owed, if any.
 *
 * The list arrives newest first, so the first match is the most recent — which
 * is the one someone is about to answer the door for.
 *
 * `cod_amount_cents > 0` is doing real work here, not defensive filtering: a
 * card-paid order is in flight exactly like a cash one, and without this the
 * panel would tell someone who has already paid to have the full amount ready
 * at the door.
 */
export function cashDue(orders: OrderListItem[]): OrderListItem | null {
  return (
    orders.find((o) => IN_FLIGHT.includes(o.status) && o.cod_amount_cents > 0) ?? null
  );
}

/**
 * `cashDue`, skipping orders that every restaurant refused.
 *
 * The order list carries no kitchen state, so `isRefused` asks per order (the
 * panel uses the tracking endpoint). Only orders `cashDue` would pick are asked
 * about, newest first, and the first one still live wins. A check that fails
 * keeps the order: showing cash owed that might not be is the safer mistake
 * than hiding cash that is.
 */
export async function findCashDue(
  orders: OrderListItem[],
  isRefused: (orderId: string) => Promise<boolean>,
): Promise<OrderListItem | null> {
  for (const o of orders) {
    if (!IN_FLIGHT.includes(o.status) || o.cod_amount_cents <= 0) continue;
    let refused = false;
    try {
      refused = await isRefused(o.order_id);
    } catch {
      refused = false;
    }
    if (!refused) return o;
  }
  return null;
}
