/** Amounts travel as integer cents with their currency; nothing assumes one. */

export function formatMoney(cents: number, currency: string, locale = "en"): string {
  const major = cents / 100; // display only
  try {
    return new Intl.NumberFormat(locale, {
      style: "currency",
      currency,
      minimumFractionDigits: 2,
      maximumFractionDigits: 2,
    }).format(major);
  } catch {
    return `${currency} ${major.toFixed(2)}`;
  }
}

/** Reads a typed decimal as an integer scaled by 10^places, digit by digit. */
function parseScaled(input: string, places: number, signed: boolean): number | null {
  const m = input.trim().match(/^(-)?(\d+)(?:\.(\d+))?$/);
  if (!m || (m[1] && !signed) || (m[3]?.length ?? 0) > places) return null;
  const value = Number(m[2] + (m[3] ?? "").padEnd(places, "0"));
  if (!Number.isSafeInteger(value)) return null;
  return m[1] ? -value : value;
}

export function parseAmountToCents(input: string, opts: { signed?: boolean } = {}): number | null {
  return parseScaled(input, 2, opts.signed ?? false);
}

export function parseKgToGrams(input: string): number | null {
  return parseScaled(input, 3, false);
}
