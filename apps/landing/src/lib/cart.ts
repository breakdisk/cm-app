/**
 * The storefront basket, kept in the browser until the order is placed. Prices
 * here are a preview: the server prices everything again from its catalog.
 */
import type { MenuItem } from "@/components/menu-list";
import { clashingLine, unitCents, type SelectedModifier } from "@/lib/modifiers";
import { readTab, writeTab } from "@/lib/tab-store";

export interface CartLine {
  item_id: string;
  name: string;
  qty: number;
  unit_cents: number;
  option_ids: string[];
  option_names: string[];
}

/** The shape the choice rules read. One basket is one store, so no vendor is kept. */
export function asBasketLines(lines: CartLine[], vendorId: string) {
  return lines.map((l) => ({
    item_id: l.item_id,
    vendor_id: vendorId,
    modifiers: l.option_ids.map((id, i): SelectedModifier => ({ option_id: id, option_name: l.option_names[i] })),
  }));
}

/** The same dish with the same choices adds up; with different ones nothing changes. */
export function addToCart(lines: CartLine[], item: MenuItem, qty: number, optionIds: string[]): CartLine[] {
  if (clashingLine(asBasketLines(lines, ""), "", item.item_id, optionIds)) return lines;
  const held = lines.find((l) => l.item_id === item.item_id);
  if (held) return setQty(lines, item.item_id, held.qty + qty);

  const options = (item.modifiers ?? []).flatMap((g) => g.options).filter((o) => optionIds.includes(o.id));
  return [
    ...lines,
    {
      item_id: item.item_id,
      name: item.name,
      qty,
      unit_cents: unitCents(item, optionIds),
      option_ids: options.map((o) => o.id),
      option_names: options.map((o) => o.name),
    },
  ];
}

export function setQty(lines: CartLine[], item_id: string, qty: number): CartLine[] {
  return qty <= 0
    ? lines.filter((l) => l.item_id !== item_id)
    : lines.map((l) => (l.item_id === item_id ? { ...l, qty } : l));
}

export function cartCents(lines: CartLine[]): number {
  return lines.reduce((sum, l) => sum + l.unit_cents * l.qty, 0);
}

const key = (slug: string) => `los.cart.${slug}`;

const isLine = (l: CartLine) =>
  typeof l?.item_id === "string" &&
  typeof l.name === "string" &&
  l.qty > 0 &&
  typeof l.unit_cents === "number" &&
  Array.isArray(l.option_ids) &&
  Array.isArray(l.option_names);

export function loadCart(slug: string): CartLine[] {
  const held = readTab(key(slug));
  return Array.isArray(held) && held.every(isLine) ? held : [];
}

export function saveCart(slug: string, lines: CartLine[]): void {
  writeTab(key(slug), lines);
}
