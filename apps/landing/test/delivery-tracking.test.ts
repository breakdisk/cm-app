import assert from "node:assert/strict";
import { test } from "node:test";

import { etaText, trackView, type Track } from "@/lib/delivery-tracking";
import type { KitchenStatus } from "@/lib/table-tracking";

const track = (status: string, kitchen: KitchenStatus[] = ["waiting"]): Track => ({
  status,
  cod_amount_cents: 8100,
  eta: null,
  kitchen: kitchen.map((s) => ({
    vendor_name: "Kanto", status: s, accepted_at: null, ready_in_minutes: null,
    expected_ready_at: null, ready_at: null, goods_subtotal_cents: 3200,
  })),
});

/** done, now or next, in order. */
const states = (t: Track) => trackView(t).steps.map((s) => s.state).join(" ");

test("each status has its headline", () => {
  for (const [status, headline, finished] of [
    ["placed", "We are finding a courier", false],
    ["awaiting_courier", "We are finding a courier", false],
    ["collecting", "The courier is on the way to the store", false],
    ["delivering", "Your order is on the way", false],
    ["delivered", "Delivered", true],
    ["cancelled", "This order was cancelled", true],
    ["failed", "This order could not be delivered", true],
    ["something_new", "Your order", false],
  ] as const) {
    const view = trackView(track(status));
    assert.equal(view.headline, headline, status);
    assert.equal(view.finished, finished, status);
  }
});

test("the steps follow the kitchen and the courier", () => {
  assert.deepEqual(trackView(track("placed")).steps.map((s) => s.label), ["Ordered", "Preparing", "Picked up", "Delivered"]);
  assert.equal(states(track("placed", ["waiting"])), "done next next next");
  assert.equal(states(track("placed", ["preparing"])), "done now next next");
  assert.equal(states(track("collecting", ["ready"])), "done done now next");
  assert.equal(states(track("delivering", ["collected"])), "done done done now");
  assert.equal(states(track("delivered", ["collected"])), "done done done done");
  assert.equal(states(track("cancelled", ["preparing"])), "done next next next");
});

test("a store that cannot take it is said on the preparing step", () => {
  const all = trackView(track("placed", ["refused"]));
  assert.equal(all.steps[1].label, "The store couldn't take your order");
  const part = trackView(track("collecting", ["refused", "ready"]));
  assert.equal(part.steps[1].label, "Part of your order couldn't be made");
  assert.equal(part.steps[1].state, "done");
});

test("cash is due until it can no longer be", () => {
  assert.equal(trackView(track("delivering")).cashCents, 8100);
  assert.equal(trackView(track("delivered")).cashCents, 8100);
  assert.equal(trackView(track("cancelled")).cashCents, 0);
  assert.equal(trackView(track("failed")).cashCents, 0);
});

test("the wait is a range, only when there is one", () => {
  assert.equal(etaText({ ...track("delivering"), eta: { low_minutes: 15, high_minutes: 25 } }), "15 to 25 min");
  assert.equal(etaText({ ...track("delivering"), eta: { low_minutes: 4, high_minutes: 4 } }), "4 min");
  assert.equal(etaText(track("delivering")), null);
});
