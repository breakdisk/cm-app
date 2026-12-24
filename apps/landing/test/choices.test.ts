import { test } from "node:test";
import assert from "node:assert/strict";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { ChoiceSheet } from "@/components/choice-sheet";
import {
  addErrorText,
  addLineBody,
  clashingLine,
  groupRule,
  needsChoices,
  toggleOption,
  unitCents,
  unmetGroups,
  type ModifierGroup,
} from "@/lib/modifiers";

const size: ModifierGroup = {
  id: "g1", name: "Size", min_select: 1, max_select: 1,
  options: [
    { id: "s", name: "Small", price_delta_cents: -1000 },
    { id: "l", name: "Large", price_delta_cents: 2000 },
  ],
};
const addOns: ModifierGroup = {
  id: "g2", name: "Add-ons", min_select: 0, max_select: 2,
  options: [
    { id: "e", name: "Egg", price_delta_cents: 1500 },
    { id: "k", name: "Kimchi", price_delta_cents: 1000 },
    { id: "c", name: "Cheese", price_delta_cents: 500 },
  ],
};
const dish = { item_id: "rice", name: "Rice bowl", price_cents: 15000, category: null, modifiers: [size, addOns] };

const sheet = (error: string | null = null) =>
  renderToStaticMarkup(
    createElement(ChoiceSheet, { item: dish, currency: "PHP", lines: [], vendorId: "v", busy: false, error, onAdd() {}, onClose() {} }),
  );

test("only a dish with groups needs the sheet", () => {
  assert.equal(needsChoices(dish), true);
  assert.equal(needsChoices({ ...dish, modifiers: [] }), false);
  assert.equal(needsChoices({ ...dish, modifiers: undefined }), false);
});

test("a required group blocks Add until satisfied", () => {
  assert.deepEqual(unmetGroups(dish.modifiers, []).map((g) => g.name), ["Size"]);
  assert.deepEqual(unmetGroups(dish.modifiers, ["l"]), []);
  assert.match(sheet(), /<button[^>]*disabled=""[^>]*>Add · /);
  assert.match(sheet(), /Still to choose: Size/);
});

test("max is enforced; choose-one swaps", () => {
  assert.deepEqual(toggleOption(size, ["s"], "l"), ["l"]);
  assert.deepEqual(toggleOption(addOns, ["l", "e", "k"], "c"), ["l", "e", "k"]);
  assert.deepEqual(toggleOption(addOns, ["l", "e"], "e"), ["l"]);
});

test("rules read in words", () => {
  assert.equal(groupRule(size), "Required · choose 1");
  assert.equal(groupRule(addOns), "Optional · up to 2");
  assert.equal(groupRule({ ...addOns, min_select: 1 }), "Required · choose 1 to 2");
});

test("price is base plus signed deltas", () => {
  assert.equal(unitCents(dish, []), 15000);
  assert.equal(unitCents(dish, ["l", "e"]), 18500);
  assert.equal(unitCents(dish, ["s"]), 14000);
});

test("request body carries option ids and quantity", () => {
  assert.deepEqual(addLineBody("v", "rice", 2, ["l", "e"]), {
    vendor_id: "v", item_id: "rice", qty: 2, modifiers: ["l", "e"],
  });
});

// The server merges lines on item and vendor alone, keeping the first choices.
test("the same dish with other choices is a clash", () => {
  const line = { item_id: "rice", vendor_id: "v", modifiers: [{ option_id: "l" }, { option_id: "e" }] };
  assert.equal(clashingLine([line], "v", "rice", ["e", "l"]), undefined);
  assert.equal(clashingLine([line], "v", "rice", ["s"]), line);
  assert.equal(clashingLine([line], "other", "rice", ["s"]), undefined);
});

test("server refusals read in plain words", () => {
  assert.equal(addErrorText(400, '"Size" needs at least 1 selection(s), got 0'), "Choose at least 1 from Size.");
  assert.equal(addErrorText(400, '"Add-ons" allows at most 2 selection(s), got 3'), "Choose no more than 2 from Add-ons.");
  assert.match(addErrorText(400, "option 9f0 is not offered on this item"), /menu has changed/);
  assert.match(addErrorText(429, '{"error":"Rate limit exceeded"}'), /Wait a moment/);
  assert.equal(addErrorText(403, "That item is not sold at this venue."), "That item is not sold at this venue.");
  assert.match(addErrorText(500, "could not add the item"), /Could not add that/);
  assert.equal(addErrorText(422, "This store is not taking orders right now."), "This store is not taking orders right now.");
});

test("a refusal is shown inside the sheet, which has a labelled close button", () => {
  assert.match(sheet("Could not add that."), /role="alert"[^>]*>Could not add that\./);
  assert.match(sheet(), /aria-label="Close"/);
});
