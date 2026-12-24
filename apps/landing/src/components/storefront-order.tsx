"use client";
/** The public menu with a basket. Used only where a store takes orders from the web. */
import { useEffect, useRef, useState } from "react";
import { ShoppingBag } from "lucide-react";

import type { Delivery } from "@/components/address-step";
import { CheckoutSheet, type OrderStore } from "@/components/checkout-sheet";
import { ChoiceSheet } from "@/components/choice-sheet";
import { MenuList, type MenuItem } from "@/components/menu-list";
import { NOTICE, PRIMARY } from "@/components/order-styles";
import { addToCart, asBasketLines, cartCents, loadCart, saveCart, type CartLine } from "@/lib/cart";
import { clashingLine, needsChoices } from "@/lib/modifiers";
import { money } from "@/lib/money";

export function StorefrontOrder({
  items,
  currency,
  store,
  feeCents,
  maxKm,
}: {
  items: MenuItem[];
  currency: string;
  store: OrderStore;
  feeCents: number;
  maxKm: number | null;
}) {
  const [cart, setCart] = useState<CartLine[]>([]);
  const [choosing, setChoosing] = useState<MenuItem | null>(null);
  const [open, setOpen] = useState(false);
  const [delivery, setDelivery] = useState<Delivery>({ point: null, note: "" });
  const [notice, setNotice] = useState<string | null>(null);

  const update = (lines: CartLine[]) => {
    setCart(lines);
    saveCart(store.handle, lines);
  };

  // Read after the first render: the server has no basket to draw.
  const restored = useRef(false);
  useEffect(() => {
    if (restored.current) return;
    restored.current = true;
    const saved = loadCart(store.handle);
    const onMenu = saved.filter((l) => items.some((i) => i.item_id === l.item_id));
    const gone = saved.filter((l) => !onMenu.includes(l)).map((l) => l.name);
    if (gone.length > 0) {
      saveCart(store.handle, onMenu);
      setNotice(`No longer available and taken out of your basket: ${gone.join(", ")}.`);
    }
    setCart(onMenu);
  }, [items, store.handle]);

  const add = (item: MenuItem, qty: number, optionIds: string[]) => {
    setNotice(null);
    setChoosing(null);
    update(addToCart(cart, item, qty, optionIds));
  };

  const tapAdd = (item: MenuItem) => {
    if (needsChoices(item)) {
      setChoosing(item);
    } else if (clashingLine(asBasketLines(cart, store.vendor_id), store.vendor_id, item.item_id, [])) {
      setNotice(`${item.name} is already in your basket with choices. Remove it first.`);
    } else {
      add(item, 1, []);
    }
  };

  const count = cart.reduce((n, l) => n + l.qty, 0);

  return (
    <div className="space-y-4">
      <p className="text-sm text-white/60">
        Delivery {money(feeCents, currency)} per order. Pay in cash when it arrives.
      </p>
      {notice && (
        <p role="alert" className={NOTICE}>
          {notice}
        </p>
      )}

      <MenuList items={items} currency={currency} onAdd={tapAdd} />

      {count > 0 && (
        // Sticky, not fixed: it stays in reach without ever covering the footer.
        <div className="sticky bottom-0 -mx-4 border-t border-white/10 bg-[#050810]/95 p-4 backdrop-blur-xl">
          <button type="button" onClick={() => setOpen(true)} className={PRIMARY}>
            <ShoppingBag className="h-5 w-5" aria-hidden />
            View basket · {count} · {money(cartCents(cart), currency)}
          </button>
        </div>
      )}

      {choosing && (
        <ChoiceSheet
          key={choosing.item_id}
          item={choosing}
          currency={currency}
          vendorId={store.vendor_id}
          lines={asBasketLines(cart, store.vendor_id)}
          busy={false}
          error={null}
          onAdd={(qty, ids) => add(choosing, qty, ids)}
          onClose={() => setChoosing(null)}
        />
      )}

      {open && (
        <CheckoutSheet
          store={store}
          currency={currency}
          feeCents={feeCents}
          maxKm={maxKm}
          cart={cart}
          onCart={update}
          delivery={delivery}
          onDelivery={setDelivery}
          onClose={() => setOpen(false)}
        />
      )}
    </div>
  );
}
