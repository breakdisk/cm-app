import assert from "node:assert/strict";
import { test } from "node:test";

import { DEFAULT_CURRENCY, money } from "@/lib/money";

test("dirhams are written with their code", () => {
  assert.equal(money(3200, "AED"), "AED 32.00");
  assert.equal(money(123456, "AED"), "AED 1,234.56");
});

test("pesos are written with the peso sign", () => {
  assert.equal(money(3200, "PHP"), "₱32.00");
});

test("the fallback currency is AED", () => {
  assert.equal(DEFAULT_CURRENCY, "AED");
});
