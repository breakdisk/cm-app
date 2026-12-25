import assert from "node:assert/strict";
import { test } from "node:test";

import { readableTime, trackResult } from "@/lib/track-result";

/** The shape the public route answers with, trimmed from a live one. */
const answer = {
  data: {
    tracking_number: "CM-CAR-S0000017H",
    status: "delivery_failed",
    status_label: "Delivery Failed",
    origin_city: "Dubai, Dubai",
    destination_city: "Sharjah",
    eta: null,
    events: [
      { status: "pending", description: "Order placed", location: null, occurred_at: "2026-12-02T06:34:27.454523486Z" },
      { status: "picked_up", description: "Package picked up by driver", location: "Dubai, Dubai", occurred_at: "2026-12-02T06:45:49.642709801Z" },
    ],
  },
};

test("the answer is read out of its data envelope, newest line first", () => {
  const view = trackResult(answer, "typed");
  assert.ok(view);
  assert.equal(view.trackingNumber, "CM-CAR-S0000017H");
  assert.equal(view.statusLabel, "Delivery Failed");
  assert.equal(view.origin, "Dubai, Dubai");
  assert.equal(view.destination, "Sharjah");
  assert.equal(view.eta, null);
  assert.deepEqual(view.lines.map((l) => l.description), ["Package picked up by driver", "Order placed"]);
  assert.equal(view.lines[0].place, "Dubai, Dubai");
  assert.equal(view.lines[1].place, null);
  assert.equal(view.lines[0].time, readableTime("2026-12-02T06:45:49.642709801Z"));
});

test("times read as dates, not as the wire sends them", () => {
  const shown = readableTime("2026-12-02T06:45:49.642709801Z");
  assert.ok(shown);
  assert.match(shown, /2026/);
  assert.doesNotMatch(shown, /T06|Z$/);
  assert.equal(readableTime("not a date"), null);
  assert.equal(readableTime(null), null);
});

test("missing fields are tolerated", () => {
  const view = trackResult({ data: { status: "at_the_hub", events: [{ status: "in_transit" }, null] } }, "CM-X");
  assert.ok(view);
  assert.equal(view.trackingNumber, "CM-X");
  assert.equal(view.statusLabel, "At The Hub");
  assert.equal(view.origin, null);
  assert.equal(view.destination, null);
  assert.deepEqual(view.lines, [{ status: "in_transit", description: "In Transit", time: null, place: null }]);
  assert.deepEqual(trackResult({ data: { status: "pending" } }, "CM-X")?.lines, []);
});

test("a body with no shipment in it is nothing to show", () => {
  for (const body of [null, undefined, "oops", {}, { data: null }, { data: {} }, { error: "x" }]) {
    assert.equal(trackResult(body, "CM-X"), null);
  }
});
