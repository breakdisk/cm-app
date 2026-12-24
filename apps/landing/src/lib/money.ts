/** Used where an older server does not say which currency it charges in. */
export const DEFAULT_CURRENCY = "AED";

/** Amounts arrive in the smallest unit. A fixed locale, so server and browser agree. */
export function money(cents: number, currency: string): string {
  const amount = (cents / 100).toLocaleString("en-US", {
    minimumFractionDigits: 2,
    maximumFractionDigits: 2,
  });
  return currency === "PHP" ? `₱${amount}` : `${currency || DEFAULT_CURRENCY} ${amount}`;
}
