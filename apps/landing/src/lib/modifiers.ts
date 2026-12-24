/**
 * Choice rules for a dish, mirroring `CatalogItem::resolve_modifiers` in
 * omnideliv. The server re-reads every price from the catalog, so what is
 * computed here is only a preview.
 */

export interface ModifierOption {
  id: string;
  name: string;
  /** Added to the base price when chosen. Signed: negative is a discount. */
  price_delta_cents: number;
}

export interface ModifierGroup {
  id: string;
  name: string;
  /** 0 means the group can be skipped. */
  min_select: number;
  max_select: number;
  options: ModifierOption[];
}

export interface SelectedModifier {
  option_id: string;
  option_name: string;
}

interface Choosable {
  price_cents: number;
  modifiers?: ModifierGroup[];
}

export function needsChoices(item: { modifiers?: ModifierGroup[] }): boolean {
  return (item.modifiers?.length ?? 0) > 0;
}

export function groupRule(g: ModifierGroup): string {
  if (g.min_select === 0) {
    return g.max_select === 1 ? "Optional · choose up to 1" : `Optional · up to ${g.max_select}`;
  }
  return g.min_select === g.max_select
    ? `Required · choose ${g.min_select}`
    : `Required · choose ${g.min_select} to ${g.max_select}`;
}

export function chosenIn(g: ModifierGroup, chosen: string[]): number {
  return g.options.filter((o) => chosen.includes(o.id)).length;
}

/** A choose-one group swaps; a fuller group ignores picks past its maximum. */
export function toggleOption(g: ModifierGroup, chosen: string[], id: string): string[] {
  if (chosen.includes(id)) return chosen.filter((x) => x !== id);
  if (g.max_select === 1) {
    return [...chosen.filter((x) => !g.options.some((o) => o.id === x)), id];
  }
  return chosenIn(g, chosen) >= g.max_select ? chosen : [...chosen, id];
}

export function unmetGroups(groups: ModifierGroup[], chosen: string[]): ModifierGroup[] {
  return groups.filter((g) => chosenIn(g, chosen) < g.min_select);
}

export function unitCents(item: Choosable, chosen: string[]): number {
  return (item.modifiers ?? [])
    .flatMap((g) => g.options)
    .filter((o) => chosen.includes(o.id))
    .reduce((sum, o) => sum + o.price_delta_cents, item.price_cents);
}

export function addLineBody(vendorId: string, itemId: string, qty: number, modifiers: string[]) {
  return { vendor_id: vendorId, item_id: itemId, qty, modifiers };
}

/**
 * A basket line that would swallow this add. The server merges on item and
 * vendor only and keeps the first line's choices and price, so a second,
 * different choice of one dish would silently become more of the first.
 */
export function clashingLine<
  L extends { item_id: string; vendor_id: string; modifiers: { option_id: string }[] },
>(lines: L[], vendorId: string, itemId: string, chosen: string[]): L | undefined {
  return lines.find(
    (l) =>
      l.item_id === itemId &&
      l.vendor_id === vendorId &&
      (l.modifiers.length !== chosen.length ||
        l.modifiers.some((m) => !chosen.includes(m.option_id))),
  );
}

/** An add-to-basket refusal, in words a diner can act on. */
export function addErrorText(status: number, body: string): string {
  const rule = /^"(.+)" (needs at least|allows at most) (\d+)/.exec(body);
  if (rule) {
    const [, group, kind, n] = rule;
    return kind === "needs at least"
      ? `Choose at least ${n} from ${group}.`
      : `Choose no more than ${n} from ${group}.`;
  }
  if (status === 400 && /not offered|more than once/.test(body)) {
    return "The menu has changed since you opened it. Reload the page and choose again.";
  }
  if (status === 429) return "Too many requests just now. Wait a moment and try again.";
  // 422: the store is not taking orders, said in the server's words.
  if (status === 403 || status === 422) return body;
  return "Could not add that. It may have just become unavailable. Try again, or ask a member of staff.";
}
