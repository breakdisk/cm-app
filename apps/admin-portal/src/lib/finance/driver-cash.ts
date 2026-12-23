/** Driver cash and COD payouts. Amounts are integer cents. */

/** A typed amount in cents, or null unless it is above zero and within `heldCents`. */
export function parseCashAmount(input: string, heldCents: number): number | null {
  const m = input.trim().replace(/,/g, "").match(/^(\d+)(?:\.(\d{1,2}))?$/);
  if (!m) return null;
  const cents = Number(m[1]) * 100 + Number((m[2] ?? "").padEnd(2, "0"));
  return cents > 0 && cents <= heldCents ? cents : null;
}

export function money(cents: number, currency: string, locale: string): string {
  return new Intl.NumberFormat(locale, { style: "currency", currency }).format(cents / 100);
}

export type CashErrorKey = "forbidden" | "notFound" | "conflict" | "refused" | "unknown" | "noAnswer";

/** The message for a failed request; no status means no answer came back. */
export function cashErrorKey(status: number | undefined): CashErrorKey {
  switch (status) {
    case 403: return "forbidden";
    case 404: return "notFound";
    case 409: return "conflict";
    case 422: return "refused";
    case undefined: return "noAnswer";
    default: return "unknown";
  }
}
