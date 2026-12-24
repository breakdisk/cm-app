/** The public storefront is made on the server: anything only a browser can run fails the whole page. */
import assert from "node:assert/strict";
import { Writable } from "node:stream";
import { test } from "node:test";
import type { ReactNode } from "react";

import StorefrontPage from "@/app/s/[slug]/page";
import { MenuList, type MenuItem } from "@/components/menu-list";

// eslint-disable-next-line @typescript-eslint/no-require-imports -- no types, and only reachable this way
const { renderToPipeableStream } = require("next/dist/compiled/react-server-dom-webpack/server.node");

/** What the server sends for the menu; rejects with what Next would answer 500 for. */
function serve(node: ReactNode): Promise<string> {
  const clientFiles = new Proxy({}, {
    get: (_, key) => ({ id: String(key), chunks: [], name: "*" }),
    getOwnPropertyDescriptor: () => ({ configurable: true, enumerable: true }),
  });
  return new Promise((resolve, reject) => {
    let out = "";
    const sink = new Writable({
      write(chunk, _encoding, done) { out += chunk; done(); },
      final(done) { resolve(out); done(); },
    });
    renderToPipeableStream(node, clientFiles, { onError: reject }).pipe(sink);
  });
}

const dish = (over: Partial<MenuItem> = {}): MenuItem => ({
  item_id: "1", name: "Chicken Adobo", price_cents: 18_000, category: "Mains", ...over,
});

const menu = (items: MenuItem[]) => <MenuList items={items} currency="AED" />;

/** The whole page, as the server makes it from one storefront answer. */
async function page(over: Record<string, unknown> = {}): Promise<string> {
  const answer = {
    vendor_id: "v1", tenant_id: "t1", name: "Kanto", tagline: null, address: "1 Street",
    vertical: "restaurant", slug: "kanto", open: true,
    items: [{ ...dish(), has_photo: false }],
    ...over,
  };
  globalThis.fetch = async () => new Response(JSON.stringify(answer));
  return serve(await StorefrontPage({ params: { slug: "kanto" } }));
}

test("an answer without a currency is priced in AED", async () => {
  const out = await page();
  assert.match(out, /AED 180\.00/);
  assert.doesNotMatch(out, /₱/);
});

test("a peso store keeps the peso sign", async () => {
  assert.match(await page({ currency: "PHP" }), /₱180\.00/);
});

test("a menu without photos is served", async () => {
  assert.match(await serve(menu([dish()])), /Chicken Adobo/);
});

test("a dish with a photo is served, with its name in the page for crawlers", async () => {
  const out = await serve(menu([dish({ photo_url: "https://example.test/adobo.jpg" })]));
  assert.match(out, /Chicken Adobo/);
  assert.match(out, /https:\/\/example\.test\/adobo\.jpg/);
});

// An event handler passed from the page into a client component fails only here.
test("an orderable storefront is served too", async () => {
  await page({ tenant_slug: "acme", ordering: { enabled: true, reason: null }, delivery_fee_cents: 4900 });
});
