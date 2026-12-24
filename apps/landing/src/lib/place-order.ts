/**
 * From the browser basket to an order. Nothing is ordered at a price the
 * customer has not seen, and a repeated tap finds the first order.
 */
import { API_BASE } from "@/lib/api-base";
import type { CartLine } from "@/lib/cart";
import { SignedOut, customerFetch } from "@/lib/customer-session";
import { addLineBody } from "@/lib/modifiers";
import { dropTab, readTab, writeTab } from "@/lib/tab-store";

export type PlaceResult =
  | { kind: "placed"; orderId: string }
  | { kind: "total_changed"; totalCents: number; feeCents: number }
  | { kind: "dish_gone"; name: string }
  | { kind: "no_courier" }
  | { kind: "signed_out" }
  | { kind: "refused"; message: string };

export interface OrderRequest {
  /** With `handle`, the public menu is read again before anything is sent. */
  store: { vendor_id: string; tenant_slug: string; handle?: string };
  cart: CartLine[];
  feeCents: number;
  shownTotalCents: number;
  point: { lat: number; lng: number };
  note: string;
  /** For tests; really waits otherwise. */
  wait?: (ms: number) => Promise<unknown>;
}

const UNREACHABLE = "We could not reach the store. Your basket is safe; try again.";
const UNSURE = "We are still checking your order. Wait a minute before you try again.";
const LOOKS = 3;
const BETWEEN_LOOKS_MS = 2000;
const FAILED = "Something went wrong. Your basket is safe; try again.";
const BUSY = "Too many requests just now. Wait a moment and try again.";
const CLOSED = "This store is not taking orders right now.";

const BASKETS = "/v1/omnideliv/baskets";

interface Basket {
  id: string;
  status: string;
  goods_total_cents: number;
}

/** Ends the attempt early with what to tell the page. */
class Stop {
  constructor(public result: PlaceResult) {}
}

const refused = (message: string): PlaceResult => ({ kind: "refused", message });
const failed = (status: number): PlaceResult => refused(status === 429 ? BUSY : FAILED);

export async function placeOrder(o: OrderRequest): Promise<PlaceResult> {
  try {
    return await attempt(o);
  } catch (e) {
    if (e instanceof Stop) return e.result;
    if (e instanceof SignedOut) return { kind: "signed_out" };
    return refused(UNREACHABLE);
  }
}

async function attempt(o: OrderRequest): Promise<PlaceResult> {
  const slug = o.store.tenant_slug;
  const key = `los.basket.${slug}.${o.store.vendor_id}`;
  const print = JSON.stringify(o.cart.map((l) => [l.item_id, l.qty, [...l.option_ids].sort()]).sort());

  // A basket can be taken before its order shows: that request may still be
  // running. The basket stays held, so a later try asks again.
  const wait = o.wait ?? ((ms: number) => new Promise((done) => setTimeout(done, ms)));
  const orderFor = async (basketId: string): Promise<PlaceResult> => {
    for (let look = 1; look <= LOOKS; look++) {
      if (look > 1) await wait(BETWEEN_LOOKS_MS);
      const res = await customerFetch(slug, "/v1/omnideliv/orders");
      const rows: { order_id: string; basket_id?: string }[] = res.ok ? await res.json() : [];
      const found = rows.find((r) => r.basket_id === basketId);
      if (found) {
        dropTab(key);
        return { kind: "placed", orderId: found.order_id };
      }
    }
    return refused(UNSURE);
  };

  // Asked before anything else, even if the basket was changed since: the last
  // try may have gone through, and then this would be a second order.
  let basket: Basket | null = null;
  const kept = readTab(key) as { id: string; print: string } | null;
  if (kept) {
    const res = await customerFetch(slug, `${BASKETS}/${kept.id}`);
    if (res.ok) {
      const found: Basket = await res.json();
      if (found.status !== "draft") return orderFor(found.id);
      if (kept.print === print) basket = found;
    } else if (res.status !== 404) {
      return failed(res.status);
    }
  }

  const feeCents = (await checkMenu(o)) ?? o.feeCents;

  for (let again = false; ; again = true) {
    basket ??= await fill(o);
    writeTab(key, { id: basket.id, print });

    const totalCents = basket.goods_total_cents + feeCents;
    if (totalCents !== o.shownTotalCents) return { kind: "total_changed", totalCents, feeCents };

    const res = await customerFetch(slug, "/v1/omnideliv/orders/checkout", {
      method: "POST",
      body: JSON.stringify({
        basket_id: basket.id,
        delivery_lat: o.point.lat,
        delivery_lng: o.point.lng,
        delivery_note: o.note,
        payment_method: "cod",
        tip_cents: 0,
        source: "web",
      }),
    });
    if (res.ok) {
      const { order_id } = await res.json();
      dropTab(key);
      return { kind: "placed", orderId: order_id };
    }

    const said = await res.text();
    if (res.status === 409 && said.includes("already been ordered")) return orderFor(basket.id);
    if ((res.status === 409 || res.status === 404) && !again) {
      dropTab(key);
      basket = null;
      continue;
    }
    if (res.status === 503) return { kind: "no_courier" };
    if (res.status === 400 && said.includes("no longer orderable")) return refused(CLOSED);
    // The service answers in plain words; a JSON body is the gateway's.
    if ([403, 422, 429].includes(res.status) && said && !said.startsWith("{")) return refused(said);
    return failed(res.status);
  }
}

/**
 * The server takes a sold-out dish into a basket, so the public menu is read
 * again first. Returns today's delivery fee, when the menu says it.
 */
async function checkMenu(o: OrderRequest): Promise<number | undefined> {
  if (!o.store.handle) return undefined;
  const res = await fetch(
    `${API_BASE}/v1/omnideliv/public/storefront/${encodeURIComponent(o.store.handle)}`,
    { cache: "no-store" },
  );
  if (!res.ok) return undefined;
  const menu: { open?: boolean; delivery_fee_cents?: number; items?: { item_id: string }[] } = await res.json();
  if (menu.open === false) throw new Stop(refused(CLOSED));
  const gone = o.cart.find((l) => !menu.items?.some((i) => i.item_id === l.item_id));
  if (menu.items && gone) throw new Stop({ kind: "dish_gone", name: gone.name });
  return menu.delivery_fee_cents;
}

/** A new server basket holding the browser's one. */
async function fill(o: OrderRequest): Promise<Basket> {
  const slug = o.store.tenant_slug;
  const opened = await customerFetch(slug, BASKETS, { method: "POST" });
  if (!opened.ok) throw new Stop(failed(opened.status));
  let basket: Basket = await opened.json();

  for (const l of o.cart) {
    const res = await customerFetch(slug, `${BASKETS}/${basket.id}/lines`, {
      method: "POST",
      body: JSON.stringify(addLineBody(o.store.vendor_id, l.item_id, l.qty, l.option_ids)),
    });
    if (!res.ok) {
      // The store, not the dish: keep the basket and pass on what was said.
      if (res.status === 422) throw new Stop(refused(await res.text()));
      const dishRefused = res.status >= 400 && res.status < 500 && ![409, 429].includes(res.status);
      throw new Stop(dishRefused ? { kind: "dish_gone", name: l.name } : failed(res.status));
    }
    basket = await res.json();
  }
  return basket;
}
