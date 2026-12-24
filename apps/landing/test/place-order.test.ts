import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import type { CartLine } from "@/lib/cart";
import { verifyCode } from "@/lib/customer-session";
import { placeOrder } from "@/lib/place-order";
import { fakeServer, freshTab, json, text, type Call } from "./fake-web";

beforeEach(async () => {
  freshTab();
  fakeServer(() => json({ data: { access_token: "a1", refresh_token: "r1" } }));
  await verifyCode("+971501234567", "123456", "acme");
});

const line = (item_id: string, name: string, qty = 1): CartLine =>
  ({ item_id, name, qty, unit_cents: 3200, option_ids: [], option_names: [] });

const order = (over: Partial<Parameters<typeof placeOrder>[0]> = {}) => ({
  store: { vendor_id: "v1", tenant_slug: "acme" },
  cart: [line("rice", "Rice bowl")],
  feeCents: 4900,
  shownTotalCents: 8100,
  point: { lat: 24.5, lng: 54.37 },
  note: "Flat 4",
  ...over,
});

const B = "/v1/omnideliv/baskets";
const CHECKOUT = "/v1/omnideliv/orders/checkout";

/** A server that prices every basket at `goods`; `over` may answer a call differently. */
function shop(goods = 3200, over: (c: Call) => Response | Error | undefined = () => undefined) {
  let opened = 0;
  return fakeServer((c) => {
    const other = over(c);
    if (other) return other;
    if (c.path === B) return json({ id: `b${++opened}`, status: "draft", goods_total_cents: 0 });
    if (c.path.startsWith(B)) {
      return json({ id: c.path.split("/")[4], status: "draft", goods_total_cents: goods });
    }
    if (c.path === CHECKOUT) return json({ order_id: "o1", grand_total_cents: goods + 4900, stops: 1 });
    return text("", 404);
  });
}

const paths = (calls: Call[]) => calls.map((c) => `${c.method} ${c.path}`);

test("an order is a basket, its lines and one checkout", async () => {
  const calls = shop();
  assert.deepEqual(await placeOrder(order()), { kind: "placed", orderId: "o1" });

  assert.deepEqual(paths(calls), [`POST ${B}`, `POST ${B}/b1/lines`, `POST ${CHECKOUT}`]);
  assert.deepEqual(calls[1].body, { vendor_id: "v1", item_id: "rice", qty: 1, modifiers: [] });
  assert.deepEqual(calls[2].body, {
    basket_id: "b1", delivery_lat: 24.5, delivery_lng: 54.37, delivery_note: "Flat 4",
    payment_method: "cod", tip_cents: 0, source: "web",
  });
  assert.equal(calls[2].token, "Bearer a1");
});

test("after an order the next one starts a new basket", async () => {
  const calls = shop();
  await placeOrder(order());
  calls.length = 0;
  await placeOrder(order());
  assert.equal(paths(calls)[0], `POST ${B}`);
});

test("a lost answer leads to the first order, not a second one", async () => {
  shop(3200, (c) => (c.path === CHECKOUT ? new TypeError("offline") : undefined));
  assert.deepEqual(await placeOrder(order()), {
    kind: "refused", message: "We could not reach the store. Your basket is safe; try again.",
  });

  // The order is already there, so the server has closed the basket.
  const calls = shop(3200, (c) => {
    if (c.method === "GET" && c.path === `${B}/b1`) {
      return json({ id: "b1", status: "confirmed", goods_total_cents: 3200 });
    }
    if (c.path === "/v1/omnideliv/orders") return json([{ order_id: "o9", basket_id: "b1" }]);
  });
  assert.deepEqual(await placeOrder(order()), { kind: "placed", orderId: "o9" });
  assert.deepEqual(paths(calls), [`GET ${B}/b1`, "GET /v1/omnideliv/orders"]);
});

test("changing the basket after a lost answer still leads to the first order", async () => {
  shop(3200, (c) => (c.path === CHECKOUT ? new TypeError("offline") : undefined));
  await placeOrder(order());

  const calls = shop(6400, (c) => {
    if (c.method === "GET" && c.path === `${B}/b1`) {
      return json({ id: "b1", status: "confirmed", goods_total_cents: 3200 });
    }
    if (c.path === "/v1/omnideliv/orders") return json([{ order_id: "o9", basket_id: "b1" }]);
  });
  const changed = order({ cart: [line("rice", "Rice bowl", 2)], shownTotalCents: 11300 });
  assert.deepEqual(await placeOrder(changed), { kind: "placed", orderId: "o9" });
  assert.equal(calls.filter((c) => c.method === "POST").length, 0);
});

test("a changed basket that was never ordered is sent as a new one", async () => {
  shop(3200, (c) => (c.path === CHECKOUT ? text("no courier", 503) : undefined));
  assert.deepEqual(await placeOrder(order()), { kind: "no_courier" });

  const calls = shop(6400);
  const changed = order({ cart: [line("rice", "Rice bowl", 2)], shownTotalCents: 11300 });
  assert.deepEqual(await placeOrder(changed), { kind: "placed", orderId: "o1" });
  assert.deepEqual(paths(calls).slice(0, 2), [`GET ${B}/b1`, `POST ${B}`]);
});

test("'already ordered' from checkout shows that order", async () => {
  shop(3200, (c) => {
    if (c.path === CHECKOUT) return text("this basket has already been ordered", 409);
    if (c.path === "/v1/omnideliv/orders") return json([{ order_id: "o9", basket_id: "b1" }]);
  });
  assert.deepEqual(await placeOrder(order()), { kind: "placed", orderId: "o9" });
});

const STILL = "We are still checking your order. Wait a minute before you try again.";

/** Records the pauses instead of sleeping through them. */
const pauses: number[] = [];
const wait = async (ms: number) => void pauses.push(ms);

test("a taken basket with no order to show is looked for three times, then left held", async () => {
  pauses.length = 0;
  let calls = shop(3200, (c) => {
    if (c.path === CHECKOUT) return text("this basket has already been ordered", 409);
    if (c.path === "/v1/omnideliv/orders") return json([]);
  });
  assert.deepEqual(await placeOrder(order({ wait })), { kind: "refused", message: STILL });
  assert.equal(calls.filter((c) => c.path === "/v1/omnideliv/orders").length, 3);
  assert.deepEqual(pauses, [2000, 2000]);

  // The next tap asks about the same basket instead of ordering again.
  calls = shop(3200, (c) => {
    if (c.method === "GET" && c.path === `${B}/b1`) return json({ id: "b1", status: "confirmed", goods_total_cents: 3200 });
    if (c.path === "/v1/omnideliv/orders") return json([]);
  });
  assert.deepEqual(await placeOrder(order({ wait })), { kind: "refused", message: STILL });
  assert.equal(calls.filter((c) => c.method === "POST").length, 0);
});

test("an order that appears while being looked for is shown", async () => {
  let looked = 0;
  shop(3200, (c) => {
    if (c.path === CHECKOUT) return text("this basket has already been ordered", 409);
    if (c.path === "/v1/omnideliv/orders") {
      return json(++looked < 2 ? [] : [{ order_id: "o9", basket_id: "b1" }]);
    }
  });
  assert.deepEqual(await placeOrder(order({ wait })), { kind: "placed", orderId: "o9" });
  assert.equal(looked, 2);
});

test("a 429 without the service's words says to wait", async () => {
  for (const body of ["", '{"error":"Rate limit exceeded"}']) {
    shop(3200, (c) => (c.path === CHECKOUT ? text(body, 429) : undefined));
    assert.deepEqual(await placeOrder(order()), {
      kind: "refused", message: "Too many requests just now. Wait a moment and try again.",
    });
  }
});

test("a changed basket is replaced once", async () => {
  let asked = 0;
  const calls = shop(3200, (c) =>
    c.path === CHECKOUT && ++asked === 1
      ? text("your basket changed while checking out — review it and try again", 409)
      : undefined);
  assert.deepEqual(await placeOrder(order()), { kind: "placed", orderId: "o1" });
  assert.deepEqual(calls.filter((c) => c.path === B).length, 2);
});

test("a new price is shown before anything is ordered", async () => {
  const calls = shop(3500);
  assert.deepEqual(await placeOrder(order()), { kind: "total_changed", totalCents: 8400, feeCents: 4900 });
  assert.equal(calls.some((c) => c.path === CHECKOUT), false);

  calls.length = 0;
  assert.deepEqual(await placeOrder(order({ shownTotalCents: 8400 })), { kind: "placed", orderId: "o1" });
  assert.deepEqual(paths(calls), [`GET ${B}/b1`, `POST ${CHECKOUT}`]);
});

test("a changed basket in the browser gets a new one on the server", async () => {
  shop(3500);
  await placeOrder(order());
  const calls = shop(6400);
  await placeOrder(order({ cart: [line("rice", "Rice bowl", 2)], shownTotalCents: 11300 }));
  assert.deepEqual(paths(calls).slice(0, 2), [`GET ${B}/b1`, `POST ${B}`]);
});

test("a dish the server refuses is named", async () => {
  const calls = shop(3200, (c) =>
    c.path.endsWith("/lines") && (c.body as { item_id: string }).item_id === "soup"
      ? text("not offered", 400)
      : undefined);
  const out = await placeOrder(order({ cart: [line("rice", "Rice bowl"), line("soup", "Soup")] }));
  assert.deepEqual(out, { kind: "dish_gone", name: "Soup" });
  assert.equal(calls.some((c) => c.path === CHECKOUT), false);
});

// The server takes a sold-out dish into a basket, so the menu is read again first.
const STORE = { vendor_id: "v1", tenant_slug: "acme", handle: "kanto" };
const MENU = "/v1/omnideliv/public/storefront/kanto";

test("a dish that has left the menu is named before anything is sent", async () => {
  const calls = shop(3200, (c) =>
    c.path === MENU ? json({ open: true, delivery_fee_cents: 4900, items: [{ item_id: "rice" }] }) : undefined);
  const out = await placeOrder(order({ store: STORE, cart: [line("rice", "Rice bowl"), line("soup", "Soup")] }));
  assert.deepEqual(out, { kind: "dish_gone", name: "Soup" });
  assert.deepEqual(paths(calls), [`GET ${MENU}`]);
  assert.equal(calls[0].token, null);
});

test("a new delivery fee is shown before anything is ordered", async () => {
  const calls = shop(3200, (c) =>
    c.path === MENU ? json({ open: true, delivery_fee_cents: 5900, items: [{ item_id: "rice" }] }) : undefined);
  assert.deepEqual(await placeOrder(order({ store: STORE })), { kind: "total_changed", totalCents: 9100, feeCents: 5900 });
  assert.equal(calls.some((c) => c.path === CHECKOUT), false);
});

test("a store that has closed is said so", async () => {
  shop(3200, (c) => (c.path === MENU ? json({ open: false, items: [{ item_id: "rice" }] }) : undefined));
  assert.deepEqual(await placeOrder(order({ store: STORE })), {
    kind: "refused", message: "This store is not taking orders right now.",
  });
});

test("no courier keeps the basket for the next try", async () => {
  shop(3200, (c) => (c.path === CHECKOUT ? text("no courier available", 503) : undefined));
  assert.deepEqual(await placeOrder(order()), { kind: "no_courier" });
  const calls = shop();
  assert.deepEqual(await placeOrder(order()), { kind: "placed", orderId: "o1" });
  assert.deepEqual(paths(calls), [`GET ${B}/b1`, `POST ${CHECKOUT}`]);
});

test("the server's refusals are shown in its words", async () => {
  for (const [status, message] of [
    [403, "This store is not taking orders online yet."],
    [422, "That address is too far from the store. It delivers within 10 km."],
    [429, "You already have 2 orders on the way. You can order again once one arrives."],
  ] as const) {
    freshTab();
    fakeServer(() => json({ data: { access_token: "a1", refresh_token: "r1" } }));
    await verifyCode("+971501234567", "123456", "acme");
    shop(3200, (c) => (c.path === CHECKOUT ? text(message, status) : undefined));
    assert.deepEqual(await placeOrder(order()), { kind: "refused", message });
  }
});

test("a gateway's own refusal is not shown raw", async () => {
  shop(3200, (c) => (c.path === B ? json({ error: "Rate limit exceeded" }, 429) : undefined));
  assert.deepEqual(await placeOrder(order()), {
    kind: "refused", message: "Too many requests just now. Wait a moment and try again.",
  });
});

test("a sign-in that cannot be renewed is reported", async () => {
  shop(3200, () => text("", 401));
  assert.deepEqual(await placeOrder(order()), { kind: "signed_out" });
});

test("a store that stops taking orders says so and keeps the basket", async () => {
  const said = "This store is not taking orders right now.";
  shop(3200, (c) => (c.path === `${B}/b1/lines` ? text(said, 422) : undefined));
  assert.deepEqual(await placeOrder(order()), { kind: "refused", message: said });
});
