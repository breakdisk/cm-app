/** What a visitor gets before any script runs: the menu, with or without ordering. */
import assert from "node:assert/strict";
import { test } from "node:test";
import { renderToStaticMarkup } from "react-dom/server";

import StorefrontPage from "@/app/s/[slug]/page";
import { kmBetween } from "@/lib/distance";

const item = (item_id: string, name: string, price_cents: number) =>
  ({ item_id, name, price_cents, category: "Mains", has_photo: false, modifiers: [] });

async function page(over: Record<string, unknown> = {}): Promise<string> {
  const answer = {
    vendor_id: "v1", tenant_id: "t1", name: "Kanto", tagline: null, address: "1 Street",
    vertical: "restaurant", slug: "kanto", open: true, currency: "AED", tenant_slug: "acme",
    lat: 24.5, lng: 54.37, delivery_fee_cents: 4900, max_delivery_km: 10,
    ordering: { enabled: true, reason: null },
    items: [item("1", "Grilled Chicken", 3200), item("2", "Turon", 1600)],
    ...over,
  };
  globalThis.fetch = async () => new Response(JSON.stringify(answer));
  return renderToStaticMarkup(await StorefrontPage({ params: { slug: "kanto" } }));
}

test("an orderable store has the whole menu and an add button per dish", async () => {
  const out = await page();
  for (const said of ["Grilled Chicken", "AED 32.00", "Turon", "AED 16.00", 'aria-label="Add Grilled Chicken"', 'aria-label="Add Turon"']) {
    assert.ok(out.includes(said), said);
  }
  assert.match(out, /Delivery AED 49\.00/);
});

test("a store with ordering off reads as a menu only", async () => {
  for (const over of [
    { ordering: { enabled: false, reason: "off" }, tenant_slug: null },
    { ordering: undefined, tenant_slug: undefined },
  ]) {
    const out = await page(over);
    assert.match(out, /Grilled Chicken/);
    assert.doesNotMatch(out, /aria-label="Add|Not taking orders|Delivery AED/);
  }
});

test("a closed store says so and offers nothing to add", async () => {
  for (const over of [{ open: false }, { ordering: { enabled: false, reason: "closed" }, tenant_slug: null }]) {
    const out = await page(over);
    assert.match(out, /Not taking orders right now\./);
    assert.doesNotMatch(out, /aria-label="Add/);
  }
});

test("distance is measured the way the server measures it", () => {
  assert.equal(kmBetween({ lat: 24.5, lng: 54.37 }, { lat: 24.5, lng: 54.37 }), 0);
  // One degree of latitude.
  assert.ok(Math.abs(kmBetween({ lat: 24, lng: 54 }, { lat: 25, lng: 54 }) - 111.195) < 0.01);
});
