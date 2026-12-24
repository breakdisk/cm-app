import assert from "node:assert/strict";
import { beforeEach, test } from "node:test";

import { addToCart, cartCents, loadCart, saveCart, setQty } from "@/lib/cart";
import { freshTab } from "./fake-web";

const rice = { item_id: "rice", name: "Rice bowl", price_cents: 1500, category: null };
const soup = {
  item_id: "soup", name: "Soup", price_cents: 1000, category: null,
  modifiers: [{
    id: "size", name: "Size", min_select: 1, max_select: 1,
    options: [{ id: "s", name: "Small", price_delta_cents: 0 }, { id: "l", name: "Large", price_delta_cents: 300 }],
  }],
};

let tab: Map<string, string>;
beforeEach(() => { tab = freshTab(); });

test("adding a dish twice adds up", () => {
  const cart = addToCart(addToCart([], rice, 1, []), rice, 2, []);
  assert.equal(cart.length, 1);
  assert.equal(cart[0].qty, 3);
  assert.equal(cartCents(cart), 4500);
});

test("choices are priced and named", () => {
  const [line] = addToCart([], soup, 2, ["l"]);
  assert.deepEqual(line, { item_id: "soup", name: "Soup", qty: 2, unit_cents: 1300, option_ids: ["l"], option_names: ["Large"] });
});

test("the same dish with different choices is not merged in", () => {
  const cart = addToCart([], soup, 1, ["l"]);
  assert.equal(addToCart(cart, soup, 1, ["s"]), cart);
});

test("an amount of 0 removes the dish", () => {
  const cart = addToCart(addToCart([], rice, 1, []), soup, 1, ["s"]);
  assert.deepEqual(setQty(cart, "rice", 0).map((l) => l.item_id), ["soup"]);
  assert.equal(setQty(cart, "rice", 4)[0].qty, 4);
});

test("a basket is kept per store", () => {
  saveCart("kanto", addToCart([], rice, 1, []));
  assert.equal(loadCart("kanto")[0].item_id, "rice");
  assert.deepEqual(loadCart("other"), []);
});

test("a broken stored basket reads as empty", () => {
  saveCart("kanto", addToCart([], rice, 1, []));
  const [key] = [...tab.keys()];
  for (const broken of ["{not json", '{"a":1}', '[{"item_id":"x"}]', "null"]) {
    tab.set(key, broken);
    assert.deepEqual(loadCart("kanto"), [], broken);
  }
});
