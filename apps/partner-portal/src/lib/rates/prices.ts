/** How a box price that is missing or 0 is read, in one place. */

/** Null = not offered. A sea price of 0 is not a price; the server refuses it. */
export function seaPrice(prices: Record<string, number>, sizeId: string): number | null {
  const v = prices[sizeId];
  return typeof v === "number" && v > 0 ? v : null;
}

/** Null = not set. 0 is a real PH delivery price (no charge). */
export function phPrice(prices: Record<string, number>, sizeId: string): number | null {
  const v = prices[sizeId];
  return typeof v === "number" && v >= 0 ? v : null;
}

/** The prices after a cell is typed in. An emptied cell removes the price. */
export function withPrice(prices: Record<string, number>, sizeId: string, raw: string): Record<string, number> {
  const next = { ...prices };
  const v = parseFloat(raw);
  if (Number.isFinite(v)) next[sizeId] = v;
  else delete next[sizeId];
  return next;
}
