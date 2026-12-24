/** The public storefront is made on the server: anything only a browser can run fails the whole page. */
import assert from "node:assert/strict";
import { Writable } from "node:stream";
import { test } from "node:test";

import { MenuList, type MenuItem } from "@/components/menu-list";

// eslint-disable-next-line @typescript-eslint/no-require-imports -- no types, and only reachable this way
const { renderToPipeableStream } = require("next/dist/compiled/react-server-dom-webpack/server.node");

/** What the server sends for the menu; rejects with what Next would answer 500 for. */
function serve(items: MenuItem[]): Promise<string> {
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
    renderToPipeableStream(<MenuList items={items} />, clientFiles, { onError: reject }).pipe(sink);
  });
}

const dish = (over: Partial<MenuItem> = {}): MenuItem => ({
  item_id: "1", name: "Chicken Adobo", price_cents: 18_000, category: "Mains", ...over,
});

test("a menu without photos is served", async () => {
  assert.match(await serve([dish()]), /Chicken Adobo/);
});

test("a dish with a photo is served, with its name in the page for crawlers", async () => {
  const out = await serve([dish({ photo_url: "https://example.test/adobo.jpg" })]);
  assert.match(out, /Chicken Adobo/);
  assert.match(out, /https:\/\/example\.test\/adobo\.jpg/);
});
